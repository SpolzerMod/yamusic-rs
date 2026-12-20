//! Сервер удалённого управления: TLS-порт, спаривание, команды и состояние.
//!
//! Один поток на соединение (как остальные сервисы приложения): блокирующий сокет с коротким
//! таймаутом, в паузах между кадрами уходит состояние. `tokio` не нужен.

use std::collections::BTreeMap;
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{Connection, ServerConfig, ServerConnection};

use super::addr;
use super::allow;
use super::proto::{EqState, Msg, WireCmd, WireState, PROTO_VER};
use super::store::{self, Peer, Peers, Store};
use super::tls::Link;

mod web;

/// Больше восьми пультов одновременно не бывает, а лишние соединения — это DoS.
pub const MAX_CONNECTIONS: usize = 8;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Как часто просыпаемся, чтобы отправить состояние.
const READ_TICK: Duration = Duration::from_millis(250);
const STATE_EVERY: Duration = Duration::from_millis(500);
const MAX_PIN_TRIES: u8 = 5;
const LOCKOUT: Duration = Duration::from_secs(300);

/// Результат команды плеера.
#[derive(Clone, Debug)]
pub struct CmdOutcome {
    pub ok: bool,
    pub err: Option<String>,
    pub liked: Option<bool>,
}

impl CmdOutcome {
    pub fn ok() -> Self {
        CmdOutcome { ok: true, err: None, liked: None }
    }

    pub fn fail(reason: impl Into<String>) -> Self {
        CmdOutcome { ok: false, err: Some(reason.into()), liked: None }
    }

    pub fn liked(liked: bool) -> Self {
        CmdOutcome { ok: true, err: None, liked: Some(liked) }
    }
}

/// Запрос к API, который сервер выполняет от имени пульта.
pub struct ProxyReq {
    pub method: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

pub struct ProxyResp {
    pub status: u16,
    pub body: Vec<u8>,
}

/// То, что сервер умеет делать с плеером и API. Реализуется в приложении; тесты дают заглушку.
pub trait Handler: Send + Sync {
    fn on_cmd(&self, cmd: WireCmd, trackid: Option<String>) -> CmdOutcome;
    fn on_req(&self, req: ProxyReq) -> Result<ProxyResp, String>;
    fn state(&self) -> WireState;
    /// Эквалайзер с пульта меняет звук сервера.
    fn on_eq(&self, _state: EqState) {}

    /// Первые 8 байт sha256(uid), base64 — только если сервер авторизован.
    fn account_hash(&self) -> Option<String> {
        None
    }
}

/// Настройки запуска.
pub struct ServerCfg {
    pub name: String,
    /// Ноль — свободный порт.
    pub port: u16,
    pub pin_ttl_secs: u64,
    /// Веб-пульт в браузере.
    pub web: bool,
    pub web_port: u16,
    /// TLS для веба. `false` — открытый HTTP только для доверенной сети.
    pub web_tls: bool,
}

#[derive(Default)]
struct Pairing {
    pin: Option<String>,
    expires: Option<Instant>,
    attempts: u8,
    locked_until: Option<Instant>,
}

impl Pairing {
    fn open(&mut self, ttl: Duration) -> String {
        let pin = new_pin();
        self.pin = Some(pin.clone());
        self.expires = Some(Instant::now() + ttl);
        self.attempts = 0;
        self.locked_until = None;
        pin
    }

    fn close(&mut self) {
        self.pin = None;
        self.expires = None;
    }

    /// (открыто, сколько секунд осталось)
    fn state(&mut self) -> (bool, u64) {
        if self.locked_until.is_some_and(|until| until > Instant::now()) {
            return (false, 0);
        }
        match (self.pin.as_ref(), self.expires) {
            (Some(_), Some(until)) if until > Instant::now() => {
                (true, until.duration_since(Instant::now()).as_secs().max(1))
            }
            _ => {
                self.close();
                (false, 0)
            }
        }
    }
}

fn new_pin() -> String {
    let mut buf = [0u8; 2];
    if getrandom::fill(&mut buf).is_err() {
        return "0000".into();
    }
    format!("{:04}", u16::from_le_bytes(buf) % 10_000)
}

struct Inner {
    name: String,
    id: String,
    addr: SocketAddr,
    stop: AtomicBool,
    active: AtomicUsize,
    /// Сколько пультов уже прошли спаривание или вход по токену.
    online: AtomicUsize,
    pairing: Mutex<Pairing>,
    peers: Mutex<Peers>,
    store: Store,
    handler: Arc<dyn Handler>,
    pin_ttl: Duration,
    tls: Arc<ServerConfig>,
    web_port: Option<u16>,
    web_tls: bool,
}

/// Управление запущенным сервером.
pub struct ServerHandle {
    inner: Arc<Inner>,
}

impl ServerHandle {
    pub fn addr(&self) -> SocketAddr {
        self.inner.addr
    }

    pub fn port(&self) -> u16 {
        self.inner.addr.port()
    }

    /// Порт веб-пульта, если он включён.
    pub fn web_port(&self) -> Option<u16> {
        self.inner.web_port
    }

    pub fn id(&self) -> &str {
        &self.inner.id
    }

    pub fn fingerprint(&self) -> String {
        self.inner.store.fingerprint()
    }

    /// Открывает окно спаривания и возвращает PIN, который нужно показать пользователю.
    pub fn open_pairing(&self) -> String {
        self.inner.pairing.lock().unwrap_or_else(|e| e.into_inner()).open(self.inner.pin_ttl)
    }

    pub fn pairing_state(&self) -> (bool, u64) {
        self.inner.pairing.lock().unwrap_or_else(|e| e.into_inner()).state()
    }

    /// Сколько пультов сейчас подключено.
    pub fn online(&self) -> usize {
        self.inner.online.load(Ordering::Relaxed)
    }

    pub fn peers(&self) -> Vec<Peer> {
        self.inner.peers.lock().unwrap_or_else(|e| e.into_inner()).peers.clone()
    }

    /// Забыть устройство: его токен перестаёт работать.
    pub fn revoke(&self, id: &str) -> bool {
        let removed = self.inner.peers.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
        if removed {
            let peers = self.inner.peers.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let _ = self.inner.store.save_peers(&peers);
        }
        removed
    }

    pub fn stop(&self) {
        self.inner.stop.store(true, Ordering::Relaxed);
    }
}

/// Запускает сервер в каталоге данных приложения.
pub fn start(cfg: ServerCfg, handler: Arc<dyn Handler>) -> io::Result<ServerHandle> {
    start_in(&crate::config::dir().join("remote"), cfg, handler)
}

/// То же, но с явным каталогом: нужно тестам.
pub fn start_in(dir: &std::path::Path, cfg: ServerCfg, handler: Arc<dyn Handler>) -> io::Result<ServerHandle> {
    let store = Store::open(dir)?;
    let tls = tls_config(&store)?;
    let listener = bind(cfg.port)?;
    listener.set_nonblocking(true)?;
    let addr = listener.local_addr()?;
    let web = if cfg.web {
        let listener = bind(cfg.web_port)?;
        listener.set_nonblocking(true)?;
        Some(listener)
    } else {
        None
    };
    let web_port = web.as_ref().map(|l| l.local_addr().map(|a| a.port())).transpose()?;
    let inner = Arc::new(Inner {
        name: cfg.name,
        id: store.id().to_string(),
        addr,
        stop: AtomicBool::new(false),
        active: AtomicUsize::new(0),
        online: AtomicUsize::new(0),
        pairing: Mutex::new(Pairing::default()),
        peers: Mutex::new(store.peers()),
        store,
        handler,
        pin_ttl: Duration::from_secs(cfg.pin_ttl_secs.max(5)),
        tls,
        web_port,
        web_tls: cfg.web_tls,
    });
    let accept = inner.clone();
    thread::Builder::new().name("remote-server".into()).spawn(move || accept_loop(accept, listener))?;
    if let Some(listener) = web {
        let accept = inner.clone();
        thread::Builder::new().name("remote-web".into()).spawn(move || web_loop(accept, listener))?;
    }
    crate::config::log(format!("remote: сервер слушает {}", addr));
    Ok(ServerHandle { inner })
}

/// Занимает порт; если он занят, пробует следующие десять — как в настройках и описано.
fn bind(port: u16) -> io::Result<TcpListener> {
    if port == 0 {
        return TcpListener::bind(("0.0.0.0", 0));
    }
    let mut last = None;
    for candidate in port..port.saturating_add(10) {
        match TcpListener::bind(("0.0.0.0", candidate)) {
            Ok(listener) => return Ok(listener),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("нет свободного порта")))
}

fn tls_config(store: &Store) -> io::Result<Arc<ServerConfig>> {
    let cert = CertificateDer::from(store.cert().to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(store.key().to_vec()));
    let cfg = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("TLS: {e}")))?;
    Ok(Arc::new(cfg))
}

fn web_loop(inner: Arc<Inner>, listener: TcpListener) {
    while !inner.stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((sock, peer)) => {
                // На Windows принятый сокет наследует nonblocking от слушателя, а у нас
                // таймауты через SO_RCVTIMEO и чтение должно блокироваться.
                let _ = sock.set_nonblocking(false);
                if !addr::is_local(peer.ip()) {
                    crate::config::log(format!("remote: веб-отказ {peer}: адрес не локальный"));
                    continue;
                }
                if inner.active.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                    continue;
                }
                let inner = inner.clone();
                let _ = thread::Builder::new().name("remote-web-conn".into()).spawn(move || web::serve(inner, sock, peer));
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                crate::config::log(format!("remote: веб-accept: {e}"));
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

fn accept_loop(inner: Arc<Inner>, listener: TcpListener) {
    while !inner.stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((sock, peer)) => {
                // На Windows принятый сокет наследует nonblocking от слушателя, а у нас
                // таймауты через SO_RCVTIMEO и чтение должно блокироваться.
                let _ = sock.set_nonblocking(false);
                if !addr::is_local(peer.ip()) {
                    crate::config::log(format!("remote: отказ {peer}: адрес не локальный"));
                    continue;
                }
                if inner.active.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                    crate::config::log(format!("remote: отказ {peer}: больше {MAX_CONNECTIONS} соединений"));
                    continue;
                }
                let inner = inner.clone();
                let _ = thread::Builder::new().name("remote-conn".into()).spawn(move || serve(inner, sock, peer));
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                crate::config::log(format!("remote: accept: {e}"));
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

struct ActiveGuard<'a>(&'a AtomicUsize);

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn serve(inner: Arc<Inner>, sock: TcpStream, peer: SocketAddr) {
    inner.active.fetch_add(1, Ordering::Relaxed);
    let _guard = ActiveGuard(&inner.active);
    let _ = sock.set_nodelay(true);
    let conn = match ServerConnection::new(inner.tls.clone()) {
        Ok(conn) => conn,
        Err(e) => {
            crate::config::log(format!("remote: TLS: {e}"));
            return;
        }
    };
    let mut link = Link::new(Connection::Server(conn), sock);
    if let Err(e) = link.handshake(HANDSHAKE_TIMEOUT) {
        crate::config::log(format!("remote: хендшейк {peer}: {e}"));
        return;
    }
    if let Err(e) = session(&inner, &mut link) {
        crate::config::log(format!("remote: сессия {peer}: {e}"));
    }
}

/// Учитывает подключённый пульт, пока сессия жива.
struct Online<'a> {
    counter: &'a AtomicUsize,
    active: bool,
}

impl Drop for Online<'_> {
    fn drop(&mut self) {
        if self.active {
            self.counter.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

fn session(inner: &Arc<Inner>, link: &mut Link) -> io::Result<()> {
    let mut online = Online { counter: &inner.online, active: false };
    let hello = match link.recv(HELLO_TIMEOUT)? {
        Some(Msg::Hello { ver, id, name, os, token }) => (ver, id, name, os, token),
        Some(other) => {
            let _ = link.send(&Msg::Err { id: None, msg: format!("ожидался hello, пришло {other:?}") });
            return Ok(());
        }
        None => return Ok(()),
    };
    let (ver, client_id, client_name, client_os, token) = hello;
    if ver != PROTO_VER {
        let _ = link.send(&Msg::Err { id: None, msg: format!("версия протокола {ver}, нужна {PROTO_VER}") });
        return Ok(());
    }
    let acc = inner.handler.account_hash();
    link.send(&Msg::HelloOk { ver: PROTO_VER, server_name: inner.name.clone(), id: inner.id.clone(), acc })?;

    let mut authorized = false;
    if let Some(token) = token.as_deref() {
        let known = {
            let mut peers = inner.peers.lock().unwrap_or_else(|e| e.into_inner());
            match peers.by_token(token) {
                Some(peer) => {
                    let id = peer.id.clone();
                    peers.touch(&id);
                    Some(id)
                }
                None => None,
            }
        };
        if known.is_some() {
            authorized = true;
            online.active = true;
            inner.online.fetch_add(1, Ordering::Relaxed);
            inner.save_peers();
            link.send(&Msg::AuthOk { server_name: inner.name.clone() })?;
            crate::config::log(format!("remote: подключён {client_name} ({client_os})"));
        }
    }
    if !authorized {
        let (open, ttl) = inner.pairing.lock().unwrap_or_else(|e| e.into_inner()).state();
        link.send(&Msg::Pair { open, ttl_secs: ttl })?;
    }

    let opened = Instant::now();
    let mut last_state = Instant::now() - STATE_EVERY;
    loop {
        if inner.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        // Неавторизованное соединение не держим дольше минуты: иначе восемь сокетов без
        // спаривания занимают все места.
        if !authorized && opened.elapsed() > Duration::from_secs(60) {
            return Ok(());
        }
        match link.recv(READ_TICK) {
            Ok(Some(msg)) => {
                if !authorized {
                    match msg {
                        Msg::PairReq { pin, name, os } => {
                            authorized = pair(inner, link, &pin, &name, &os, &client_id, &client_name, &client_os)?;
                            if authorized && !online.active {
                                online.active = true;
                                inner.online.fetch_add(1, Ordering::Relaxed);
                                last_state = Instant::now() - STATE_EVERY;
                            }
                        }
                        Msg::Ping => link.send(&Msg::Pong)?,
                        other => {
                            let _ = link.send(&Msg::Err { id: None, msg: format!("сначала спаривание: {other:?}") });
                        }
                    }
                } else {
                    handle(inner, link, msg, &client_name)?;
                }
            }
            Ok(None) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        }
        if authorized && last_state.elapsed() >= STATE_EVERY {
            link.send(&Msg::State { state: inner.handler.state() })?;
            last_state = Instant::now();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn pair(
    inner: &Arc<Inner>,
    link: &mut Link,
    pin: &str,
    name: &str,
    os: &str,
    client_id: &str,
    _client_name: &str,
    _client_os: &str,
) -> io::Result<bool> {
    match inner.try_pair(pin, name, os, client_id) {
        Ok(token) => {
            link.send(&Msg::PairOk { token, server_name: inner.name.clone() })?;
            Ok(true)
        }
        Err(refusal) => {
            link.send(&Msg::PairFail { reason: refusal.reason.into(), retry_in_secs: refusal.retry })?;
            Ok(false)
        }
    }
}

/// Отказ в спаривании: причина для клиента и сколько ждать.
pub(super) struct PairRefusal {
    pub reason: &'static str,
    pub retry: u64,
}

/// Сравнение PIN без раннего выхода: длина и байты.
fn pin_matches(expected: &str, given: &str) -> bool {
    if expected.len() != given.len() || expected.is_empty() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in expected.bytes().zip(given.bytes()) {
        diff |= a ^ b;
    }
    std::hint::black_box(diff) == 0
}

fn handle(inner: &Arc<Inner>, link: &mut Link, msg: Msg, client_name: &str) -> io::Result<()> {
    match msg {
        Msg::Ping => link.send(&Msg::Pong),
        Msg::Cmd { id, cmd, trackid } => {
            if let (WireCmd::Seek(_), Some(trackid)) = (&cmd, trackid.as_deref()) {
                let current = inner.handler.state().trackid;
                if !trackid.is_empty() && !current.is_empty() && trackid != current {
                    return link.send(&Msg::Ack {
                        id,
                        ok: false,
                        err: Some("stale_track".into()),
                        liked: None,
                    });
                }
            }
            let outcome = inner.handler.on_cmd(cmd, trackid);
            link.send(&Msg::Ack { id, ok: outcome.ok, err: outcome.err, liked: outcome.liked })
        }
        Msg::Req { id, method, url, headers, body } => {
            if let Err(reason) = allow::check(&method, &url) {
                crate::config::log(format!("remote: запрос {method} {url} отклонён: {reason}"));
                return link.send(&Msg::Err { id: Some(id), msg: reason });
            }
            let body = match body {
                Some(text) => base64::engine::general_purpose::STANDARD.decode(text).unwrap_or_default(),
                None => Vec::new(),
            };
            match inner.handler.on_req(ProxyReq { method, url, headers, body }) {
                Ok(resp) => link.send(&Msg::Resp {
                    id,
                    status: resp.status,
                    body: base64::engine::general_purpose::STANDARD.encode(resp.body),
                }),
                Err(e) => link.send(&Msg::Err { id: Some(id), msg: e }),
            }
        }
        Msg::Eq { state } => {
            inner.handler.on_eq(state);
            Ok(())
        }
        Msg::AuthOk { .. } | Msg::HelloOk { .. } | Msg::Pair { .. } | Msg::PairOk { .. } | Msg::PairFail { .. } => {
            link.send(&Msg::Err { id: None, msg: "неожиданное сообщение".into() })
        }
        Msg::State { .. } | Msg::Ack { .. } | Msg::Resp { .. } | Msg::Pong => {
            link.send(&Msg::Err { id: None, msg: "неожиданное сообщение".into() })
        }
        Msg::Err { msg, .. } => {
            crate::config::log(format!("remote: {client_name}: {msg}"));
            Ok(())
        }
        Msg::Hello { .. } | Msg::PairReq { .. } => link.send(&Msg::Err { id: None, msg: "уже подключено".into() }),
    }
}

impl Inner {
    /// Проверяет PIN и выдаёт токен. Общая часть для TCP и веб-пульта.
    fn try_pair(&self, pin: &str, name: &str, os: &str, client_id: &str) -> Result<String, PairRefusal> {
        let (open, ttl) = self.pairing.lock().unwrap_or_else(|e| e.into_inner()).state();
        if !open {
            return Err(PairRefusal { reason: "pairing_closed", retry: 0 });
        }
        let expected = self.pairing.lock().unwrap_or_else(|e| e.into_inner()).pin.clone().unwrap_or_default();
        if !pin_matches(&expected, pin) {
            let mut pairing = self.pairing.lock().unwrap_or_else(|e| e.into_inner());
            pairing.attempts += 1;
            let locked = pairing.attempts >= MAX_PIN_TRIES;
            if locked {
                pairing.close();
                pairing.locked_until = Some(Instant::now() + LOCKOUT);
            }
            drop(pairing);
            crate::config::log(format!("remote: неверный PIN от {name}"));
            return Err(PairRefusal {
                reason: if locked { "locked" } else { "bad_pin" },
                retry: if locked { LOCKOUT.as_secs() } else { ttl },
            });
        }

        let token = store::random_token().map_err(|e| {
            crate::config::log(format!("remote: токен: {e}"));
            PairRefusal { reason: "server_error", retry: 0 }
        })?;
        let mut peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        // Повторное спаривание того же устройства заменяет старый токен.
        let id = if client_id.is_empty() {
            store::random_id().map_err(|_| PairRefusal { reason: "server_error", retry: 0 })?
        } else {
            client_id.to_string()
        };
        peers.remove(&id);
        peers.peers.push(Peer {
            id,
            name: name.to_string(),
            os: os.to_string(),
            token_sha256: store::sha256_hex(token.as_bytes()),
            paired_at: store::now(),
            last_seen: store::now(),
        });
        let snapshot = peers.clone();
        drop(peers);
        if let Err(e) = self.store.save_peers(&snapshot) {
            crate::config::log(format!("remote: peers.json: {e}"));
            return Err(PairRefusal { reason: "server_error", retry: 0 });
        }
        self.pairing.lock().unwrap_or_else(|e| e.into_inner()).close();
        crate::config::log(format!("remote: сопряжено устройство {name} ({os})"));
        Ok(token)
    }

    fn save_peers(&self) {
        let peers = self.peers.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Err(e) = self.store.save_peers(&peers) {
            crate::config::log(format!("remote: peers.json: {e}"));
        }
    }
}
