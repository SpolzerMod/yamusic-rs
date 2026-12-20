//! Удалённое управление в интерфейсе: подключение, окно PIN, метка режима.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use yamusic_core::api::Api;
use yamusic_core::config::{log, Config};
use yamusic_core::data::net_store::Net;
use yamusic_core::player::Cmd;
use yamusic_core::remote::client::{Client, Target};
use yamusic_core::remote::handler::PlayerHandler;
use yamusic_core::remote::mdns;
use yamusic_core::remote::server::{self, ServerCfg, ServerHandle};
use yamusic_core::remote::session::Session;
use yamusic_core::remote::store::{self, KnownServer, Store};

use super::shell::notifier;
use super::{with_ctx, App, Ctx, RemotePeer, RemoteServer};

fn remote_dir() -> std::path::PathBuf {
    yamusic_core::config::dir().join("remote")
}

fn os_name() -> &'static str {
    std::env::consts::OS
}

fn hostname() -> String {
    crate::platform::sys::hostname().unwrap_or_else(|| "yamusic-rs".into())
}

/// `"<id>@host:port"` → id и адрес.
fn split_last(last: &str) -> Option<(String, String)> {
    let (id, addr) = last.split_once('@')?;
    (!id.is_empty() && addr.contains(':')).then(|| (id.to_string(), addr.to_string()))
}

/// Адрес последнего сервера без id — для поля ввода.
pub(super) fn last_addr(cfg: &Config) -> String {
    split_last(&cfg.remote.last_server).map(|(_, a)| a).unwrap_or_default()
}

/// Задаёт начальные значения свойств интерфейса.
pub(super) fn setup(app: &App, cfg: &Config) {
    app.set_remote_enabled(cfg.remote.enabled);
    app.set_remote_discoverable(cfg.remote.discoverable);
    app.set_remote_web(cfg.remote.web);
    app.set_remote_web_tls(cfg.remote.web_tls);
    app.set_remote_web_port(cfg.remote.web_port as i32);
    app.set_remote_last(cfg.remote.mode == "last");
    app.set_remote_addr(last_addr(cfg).into());
}

pub(super) fn bind(app: &App) {
    app.on_remote_pair_start(|| with_ctx(|c| c.remote_pair_open()));
    app.on_remote_revoke(|id| with_ctx(|c| c.remote_revoke(id.as_str())));
    app.on_remote_connect(|addr, pin| with_ctx(|c| c.remote_connect(addr.as_str(), pin.as_str())));
    app.on_remote_disconnect(|| with_ctx(|c| c.remote_detach()));
    app.on_remote_scan(|| with_ctx(|c| c.remote_scan()));
    app.set_remote_scanning(false);
}

/// Подключение к последнему серверу при запуске. Не дольше трёх секунд.
pub(super) fn connect_on_start(cfg: &Config) -> Option<(Arc<Session>, String)> {
    if !cfg.remote.connect_on_start() {
        return None;
    }
    let (id, addr) = split_last(&cfg.remote.last_server)?;
    let store = Store::open(&remote_dir()).ok()?;
    let known = store.known();
    let saved = known.by_id(&id);
    let target = Target {
        addr: saved.map(|s| s.addr.clone()).unwrap_or(addr),
        name: hostname(),
        os: os_name().into(),
        client_id: store.client_id().to_string(),
        fingerprint: saved.map(|s| s.fingerprint.clone()),
        token: saved.map(|s| s.token.clone()),
        pin: None,
    };
    let addr = target.addr.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(Client::connect(&target));
    });
    match rx.recv_timeout(Duration::from_secs(3)) {
        Ok(Ok(paired)) => {
            let id = paired.server_id.clone();
            let session = match Session::start(paired) {
                Ok(s) => s,
                Err(e) => {
                    log(format!("remote: сессия: {e}"));
                    return None;
                }
            };
            if let Ok(store) = Store::open(&remote_dir()) {
                let mut known = store.known();
                if let Some(server) = known.servers.iter_mut().find(|s| s.id == id) {
                    server.last_seen = store::now();
                    let _ = store.save_known(&known);
                }
            }
            Some((session, addr))
        }
        Ok(Err(e)) => {
            log(format!("remote: последний сервер: {e}"));
            None
        }
        Err(_) => {
            log("remote: последний сервер не ответил за 3 с");
            None
        }
    }
}

impl Ctx {
    /// Переключить интерфейс на сервер: команды и данные идут через него.
    pub(super) fn remote_attach(self: &Rc<Self>, session: Arc<Session>, addr: String) {
        if let Some(old) = self.st.borrow_mut().remote.take() {
            old.shutdown();
        }
        self.remote_stop_server();
        let api = Api::remote(session.clone());
        self.player.attach_remote(session.clone(), api.clone());
        let snapshot = session.snapshot();
        let net = Net::new(api, snapshot.uid.clone(), notifier());
        net.get("collection");
        {
            let mut st = self.st.borrow_mut();
            st.remote = Some(session.clone());
            st.uid = snapshot.uid.clone();
            st.net = Some(net);
            st.cfg.remote.last_server = format!("{}@{}", session.server_id(), addr);
            st.cfg.remote.mode = "last".into();
            st.cfg.save();
        }
        let generation = self.st.borrow().remote_gen.fetch_add(1, Ordering::SeqCst) + 1;
        watch(generation, session.clone(), addr.clone(), self.st.borrow().remote_gen.clone());
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_remote_on(true);
        app.set_remote_server(session.server_name().into());
        app.set_remote_last(true);
        app.set_remote_connect_open(false);
        app.set_remote_error(SharedString::new());
        app.set_logged_out(false);
        self.toast(format!("Пульт: {}", session.server_name()));
        if !snapshot.uid.is_empty() {
            self.on_ready(&snapshot.uid);
        } else {
            // Сервер мог ещё не успеть прислать состояние: ждём uid в фоне.
            std::thread::spawn(move || {
                for _ in 0..50 {
                    let s = session.snapshot();
                    if !s.uid.is_empty() {
                        let uid = s.uid;
                        let _ = slint::invoke_from_event_loop(move || with_ctx(|c| c.on_ready(&uid)));
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
                let _ = slint::invoke_from_event_loop(|| {
                    with_ctx(|c| c.toast("Сервер не авторизован в Яндексе"));
                });
            });
        }
    }

    /// Вернуться к локальному воспроизведению.
    pub(super) fn remote_detach(self: &Rc<Self>) {
        self.st.borrow().remote_gen.fetch_add(1, Ordering::SeqCst);
        let (old, token, addr) = {
            let mut st = self.st.borrow_mut();
            let old = st.remote.take();
            st.net = None;
            st.uid.clear();
            (old, st.cfg.token.clone(), split_last(&st.cfg.remote.last_server).map(|(_, a)| a).unwrap_or_default())
        };
        if let Some(old) = old {
            old.shutdown();
        }
        self.player.detach_remote();
        self.remote_stop_server();
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_remote_on(false);
        app.set_remote_server(SharedString::new());
        app.set_remote_addr(addr.into());
        match token {
            Some(token) => {
                // Свой движок всё это время был в стороне: возвращаем его к аккаунту.
                self.player.send(Cmd::Login(token));
                self.toast("Локальный режим");
            }
            None => {
                app.set_logged_out(true);
                self.login_start();
            }
        }
    }

    /// Запустить сервер управления на локальном плеере.
    pub(super) fn remote_start_server(self: &Rc<Self>, api: Api) {
        if self.player.is_remote() || !self.st.borrow().cfg.remote.enabled {
            return;
        }
        if let Some(handler) = self.st.borrow().handler.clone() {
            handler.set_api(api);
            return;
        }
        let name = format!("{} · {}", hostname(), env!("APP_NAME"));
        let handler = Arc::new(PlayerHandler::new(self.player.clone(), Some(api), name.clone()));
        let cfg = self.st.borrow().cfg.remote.clone();
        match server::start(ServerCfg { name: name.clone(), port: cfg.port, pin_ttl_secs: cfg.pin_ttl_secs, web: cfg.web, web_port: cfg.web_port, web_tls: cfg.web_tls }, handler.clone()) {
            Ok(handle) => {
                log(format!("remote: сервер управления слушает порт {}", handle.port()));
                let handle: Arc<ServerHandle> = Arc::new(handle);
                let advert = cfg
                    .discoverable
                    .then(|| mdns::Advert::start(&name, handle.id(), os_name(), handle.port(), false))
                    .flatten();
                let mut st = self.st.borrow_mut();
                st.server = Some(handle);
                st.handler = Some(handler);
                st.advert = advert;
                {
                    let ui = self.ui();
                    ui.global::<App>().set_remote_enabled(true);
                }
            }
            Err(e) => {
                log(format!("remote: сервер не запустился: {e}"));
                self.toast(format!("Сервер управления: {e}"));
            }
        }
    }

    pub(super) fn remote_stop_server(self: &Rc<Self>) {
        let (server, handler, advert) = {
            let mut st = self.st.borrow_mut();
            (st.server.take(), st.handler.take(), st.advert.take())
        };
        if let Some(advert) = advert {
            advert.stop();
        }
        if let Some(server) = server {
            server.stop();
        }
        drop(handler);
    }

    /// Веб-пульт: включается и выключается перезапуском сервера.
    pub(super) fn remote_set_web(self: &Rc<Self>, on: bool) {
        {
            let mut st = self.st.borrow_mut();
            st.cfg.remote.web = on;
            st.cfg.save();
        }
        if self.st.borrow().server.is_some() {
            let api = self.st.borrow().net.as_ref().map(|n| n.api.clone());
            self.remote_stop_server();
            if let Some(api) = api {
                self.remote_start_server(api);
            }
        }
    }

    /// TLS веб-пульта: переключение перезапускает сервер.
    pub(super) fn remote_set_web_tls(self: &Rc<Self>, on: bool) {
        {
            let mut st = self.st.borrow_mut();
            st.cfg.remote.web_tls = on;
            st.cfg.save();
        }
        if self.st.borrow().server.is_some() {
            let api = self.st.borrow().net.as_ref().map(|n| n.api.clone());
            self.remote_stop_server();
            if let Some(api) = api {
                self.remote_start_server(api);
            }
        }
    }

    /// Показывать ли сервер в сети (mDNS).
    pub(super) fn remote_set_discoverable(self: &Rc<Self>, on: bool) {
        {
            let mut st = self.st.borrow_mut();
            st.cfg.remote.discoverable = on;
            st.cfg.save();
        }
        let server = self.st.borrow().server.clone();
        let mut st = self.st.borrow_mut();
        if on {
            if st.advert.is_none() {
                if let Some(server) = &server {
                    let name = format!("{} · {}", hostname(), env!("APP_NAME"));
                    st.advert = mdns::Advert::start(&name, server.id(), os_name(), server.port(), false);
                }
            }
        } else if let Some(advert) = st.advert.take() {
            advert.stop();
        }
    }

    /// Открыть окно спаривания и показать PIN.
    pub(super) fn remote_pair_open(self: &Rc<Self>) {
        let Some(server) = self.st.borrow().server.clone() else {
            self.toast("Сначала включите сервер управления");
            return;
        };
        let pin = server.open_pairing();
        let left = server.pairing_state().1;
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_remote_pair_open(true);
        app.set_remote_pin(pin.into());
        app.set_remote_pin_left(left as i32);
        app.set_remote_online(server.online() as i32);
        app.set_remote_error(SharedString::new());
        if let Some(advert) = self.st.borrow_mut().advert.as_mut() {
            advert.set_pin(true);
        }
        self.remote_refresh_peers();
        if self.st.borrow().remote_timer.is_none() {
            let timer = slint::Timer::default();
            timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), || with_ctx(|c| c.remote_tick()));
            self.st.borrow_mut().remote_timer = Some(timer);
        }
    }

    fn remote_tick(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        if !app.get_remote_pair_open() {
            if let Some(timer) = self.st.borrow_mut().remote_timer.take() {
                timer.stop();
            }
            return;
        }
        let Some(server) = self.st.borrow().server.clone() else { return };
        let (open, left) = server.pairing_state();
        app.set_remote_pin_left(left as i32);
        app.set_remote_online(server.online() as i32);
        if !open {
            if !app.get_remote_pin().is_empty() {
                app.set_remote_pin(SharedString::new());
            }
            if let Some(advert) = self.st.borrow_mut().advert.as_mut() {
                advert.set_pin(false);
            }
        }
        self.remote_refresh_peers();
    }

    fn remote_refresh_peers(self: &Rc<Self>) {
        let Some(server) = self.st.borrow().server.clone() else { return };
        let peers: Vec<RemotePeer> = server
            .peers()
            .into_iter()
            .map(|p| RemotePeer { id: p.id.into(), name: p.name.into(), os: p.os.into() })
            .collect();
        {
            let ui = self.ui();
            ui.global::<App>().set_remote_peers(ModelRc::from(Rc::new(VecModel::from(peers))));
        }
    }

    pub(super) fn remote_revoke(self: &Rc<Self>, id: &str) {
        if let Some(server) = self.st.borrow().server.clone() {
            server.revoke(id);
        }
        self.remote_refresh_peers();
    }

    /// Подключиться к серверу по адресу и PIN (кнопка «Подключиться»).
    pub(super) fn remote_connect(self: &Rc<Self>, addr: &str, pin: &str) {
        let addr = addr.trim().to_string();
        let pin = pin.trim().to_string();
        let ui = self.ui();
        let app = ui.global::<App>();
        if addr.is_empty() || !addr.contains(':') {
            app.set_remote_error("Адрес вида 192.168.1.20:47832".into());
            return;
        }
        app.set_remote_error("Подключаемся…".into());
        let weak = self.ui.clone();
        let name = hostname();
        let os = os_name().to_string();
        std::thread::spawn(move || {
            let result = (|| -> Result<(Arc<Session>, String), String> {
                let store = Store::open(&remote_dir()).map_err(|e| format!("каталог remote: {e}"))?;
                let target = Target {
                    addr: addr.clone(),
                    name,
                    os,
                    client_id: store.client_id().to_string(),
                    fingerprint: None,
                    token: None,
                    pin: (!pin.is_empty()).then_some(pin),
                };
                let paired = Client::connect(&target)?;
                let known_server = KnownServer {
                    id: paired.server_id.clone(),
                    name: paired.server_name.clone(),
                    addr: addr.clone(),
                    fingerprint: paired.fingerprint.clone(),
                    token: paired.token.clone(),
                    last_seen: store::now(),
                };
                let session = Session::start(paired).map_err(|e| format!("сессия: {e}"))?;
                let mut known = store.known();
                known.upsert(known_server);
                if let Err(e) = store.save_known(&known) {
                    log(format!("remote: known_servers: {e}"));
                }
                Ok((session, addr.clone()))
            })();
            let _ = slint::invoke_from_event_loop(move || {
                with_ctx(|c| match result {
                    Ok((session, addr)) => c.remote_attach(session, addr),
                    Err(e) => {
                        if let Some(ui) = weak.upgrade() {
                            ui.global::<App>().set_remote_error(e.into());
                        }
                    }
                })
            });
        });
    }

    /// Ищет серверы в сети и сортирует: последний, тот же аккаунт, потом по времени.
    pub(super) fn remote_scan(self: &Rc<Self>) {
        let ui = self.ui();
        let app = ui.global::<App>();
        app.set_remote_scanning(true);
        app.set_remote_found(ModelRc::from(Rc::new(VecModel::<RemoteServer>::default())));
        let own_acc = {
            let uid = self.st.borrow().uid.clone();
            (!uid.is_empty()).then(|| store::acc_hash(&uid))
        };
        let own_id = self.st.borrow().server.as_ref().map(|s| s.id().to_string());
        let last = last_addr(&self.st.borrow().cfg);
        let known: HashMap<String, u64> = Store::open(&remote_dir())
            .map(|s| s.known().servers.into_iter().map(|s| (s.addr, s.last_seen)).collect())
            .unwrap_or_default();
        std::thread::spawn(move || {
            let mut found = mdns::discover(Duration::from_secs(2));
            // Свой же сервер в списке не нужен.
            found.retain(|f| Some(&f.id) != own_id.as_ref());
            // Хеш аккаунта есть только в ответе hello внутри TLS: спрашиваем каждый сервер.
            let (tx, rx) = std::sync::mpsc::channel();
            for item in &found {
                let addr = item.addr.clone();
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let acc = yamusic_core::remote::client::hello(&addr).ok().and_then(|h| h.acc);
                    let _ = tx.send((addr, acc));
                });
            }
            drop(tx);
            let deadline = std::time::Instant::now() + Duration::from_millis(1500);
            let mut accs: HashMap<String, String> = HashMap::new();
            while std::time::Instant::now() < deadline {
                if let Ok((addr, Some(acc))) = rx.recv_timeout(Duration::from_millis(100)) {
                    accs.insert(addr, acc);
                }
            }
            let mut list: Vec<RemoteServer> = found
                .into_iter()
                .map(|f| RemoteServer {
                    id: f.id.into(),
                    name: f.name.into(),
                    addr: f.addr.clone().into(),
                    os: f.os.into(),
                    pin: f.pin,
                    same_account: own_acc.is_some() && own_acc.as_deref() == accs.get(&f.addr).map(String::as_str),
                    last: f.addr == last,
                })
                .collect();
            list.sort_by_key(|s| {
                (!s.last, !s.same_account, std::cmp::Reverse(*known.get(s.addr.as_str()).unwrap_or(&0)), s.name.clone())
            });
            let _ = slint::invoke_from_event_loop(move || {
                with_ctx(|c| {
                    let ui = c.ui();
                    let app = ui.global::<App>();
                    app.set_remote_scanning(false);
                    app.set_remote_found(ModelRc::from(Rc::new(VecModel::from(list))));
                })
            });
        });
    }
}

/// Сторож соединения: если сервер пропал, пробует переподключиться с backoff.
fn watch(generation: u64, session: Arc<Session>, addr: String, current: Arc<AtomicU64>) {
    while session.alive() {
        std::thread::sleep(Duration::from_secs(1));
        if current.load(Ordering::SeqCst) != generation {
            return;
        }
    }
    if current.load(Ordering::SeqCst) != generation {
        return;
    }
    let _ = slint::invoke_from_event_loop(|| with_ctx(|c| c.toast("Сервер недоступен, переподключаемся")));
    let mut backoff = 1u64;
    loop {
        if current.load(Ordering::SeqCst) != generation {
            return;
        }
        match reconnect(&addr) {
            Ok((session, addr)) => {
                let cur = current.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    with_ctx(|c| {
                        if cur.load(Ordering::SeqCst) != generation {
                            session.shutdown();
                            return;
                        }
                        c.remote_attach(session, addr);
                    })
                });
                return;
            }
            Err(e) => log(format!("remote: переподключение: {e}")),
        }
        std::thread::sleep(Duration::from_secs(backoff));
        backoff = (backoff * 2).min(10);
    }
}

fn reconnect(addr: &str) -> Result<(Arc<Session>, String), String> {
    let store = Store::open(&remote_dir()).map_err(|e| format!("каталог remote: {e}"))?;
    let known = store.known();
    let saved = known
        .servers
        .iter()
        .find(|s| s.addr == addr)
        .cloned()
        .ok_or_else(|| "сервер больше не известен".to_string())?;
    let target = Target {
        addr: saved.addr.clone(),
        name: hostname(),
        os: os_name().into(),
        client_id: store.client_id().to_string(),
        fingerprint: Some(saved.fingerprint.clone()),
        token: Some(saved.token.clone()),
        pin: None,
    };
    let paired = Client::connect(&target)?;
    let session = Session::start(paired).map_err(|e| format!("сессия: {e}"))?;
    let mut known = known;
    if let Some(server) = known.servers.iter_mut().find(|s| s.addr == addr) {
        server.last_seen = store::now();
        let _ = store.save_known(&known);
    }
    Ok((session, addr.to_string()))
}
