//! Живая сессия с сервером: команды, состояние, прокси запросов.
//!
//! Один поток владеет TLS-соединением: отправляет команды из канала и принимает `state`,
//! `ack` и `resp`. Зеркало `Shared` обновляется здесь же, поэтому UI читает его без сети.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;

use crate::player::{Shared, Status};

use super::client::{Client, Paired};
use super::proto::{EqState, Msg, WireCmd, WireState};

/// Как часто просыпается поток: команда уходит не позже чем через этот интервал.
const TICK: Duration = Duration::from_millis(50);
/// Сколько ждём ответ на запрос API и подтверждение команды.
const ANSWER: Duration = Duration::from_secs(60);

enum Pending {
    Resp(mpsc::SyncSender<Result<(u16, Vec<u8>), String>>),
    /// Колбэк лайка/дизлайка: получает итоговое состояние.
    Ack(Instant, Box<dyn FnOnce(bool) + Send>),
}

/// Подключение к серверу, готовое к работе.
pub struct Session {
    server_name: String,
    server_id: String,
    fingerprint: String,
    token: String,
    shared: Arc<Mutex<Shared>>,
    out: Mutex<Sender<Msg>>,
    pending: Mutex<HashMap<u64, Pending>>,
    next_id: AtomicU64,
    alive: AtomicBool,
    last_state: Mutex<Option<Instant>>,
    queue_seq: AtomicU64,
    queue_hash: AtomicU64,
}

impl Session {
    /// Запускает поток соединения. Соединение уже прошло спаривание.
    pub fn start(paired: Paired) -> io::Result<Arc<Session>> {
        let Paired { client, server_name, server_id, token, fingerprint, .. } = paired;
        let (out, rx) = mpsc::channel();
        let session = Arc::new(Session {
            server_name,
            server_id,
            fingerprint,
            token,
            shared: Arc::new(Mutex::new(Shared::default())),
            out: Mutex::new(out),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            alive: AtomicBool::new(true),
            last_state: Mutex::new(None),
            queue_seq: AtomicU64::new(0),
            queue_hash: AtomicU64::new(0),
        });
        let weak = Arc::downgrade(&session);
        thread::Builder::new().name("remote-io".into()).spawn(move || io_loop(client, rx, weak))?;
        Ok(session)
    }

    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    /// Закрыть соединение: поток выйдет в ближайшие миллисекунды.
    pub fn shutdown(&self) {
        self.alive.store(false, Ordering::Relaxed);
    }

    pub(crate) fn shared(&self) -> Arc<Mutex<Shared>> {
        self.shared.clone()
    }

    /// Снимок состояния с интерполяцией позиции между пушами.
    pub fn snapshot(&self) -> Shared {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if s.playing && !s.loading {
            if let Some(at) = *self.last_state.lock().unwrap_or_else(|e| e.into_inner()) {
                let add = at.elapsed().as_secs_f32();
                if add < 2.0 {
                    s.position = (s.position + add).min(s.duration);
                }
            }
        }
        s
    }

    /// Команда без ожидания подтверждения (как локальный `Player::send`).
    pub fn send_cmd(&self, cmd: WireCmd) -> Result<(), String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.send(Msg::Cmd { id, cmd, trackid: None })
    }

    /// Перемотка с id трека: сервер не применит её к новому треку.
    pub fn send_seek(&self, seconds: f32, trackid: Option<String>) -> Result<(), String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.send(Msg::Cmd { id, cmd: WireCmd::Seek(seconds), trackid })
    }

    pub fn send_eq(&self, state: EqState) -> Result<(), String> {
        self.send(Msg::Eq { state })
    }

    /// Команда с колбэком: он получит итоговое состояние лайка.
    pub fn send_with_ack(&self, cmd: WireCmd, on_ack: Box<dyn FnOnce(bool) + Send>) -> Result<(), String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, Pending::Ack(Instant::now(), on_ack));
        self.send(Msg::Cmd { id, cmd, trackid: None })
    }

    /// Запрос к API через сервер: (статус, тело).
    pub fn request(
        &self,
        method: &str,
        url: &str,
        headers: BTreeMap<String, String>,
        body: Option<Vec<u8>>,
    ) -> Result<(u16, Vec<u8>), String> {
        let (tx, rx) = mpsc::sync_channel(1);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, Pending::Resp(tx));
        let body = body.map(|b| base64::engine::general_purpose::STANDARD.encode(b));
        if let Err(e) = self.send(Msg::Req { id, method: method.to_string(), url: url.to_string(), headers, body }) {
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            return Err(e);
        }
        match rx.recv_timeout(ANSWER) {
            Ok(res) => res,
            Err(_) => {
                self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                Err("сервер не ответил на запрос".into())
            }
        }
    }

    fn send(&self, msg: Msg) -> Result<(), String> {
        if !self.alive() {
            return Err("сервер недоступен".into());
        }
        self.out
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(msg)
            .map_err(|_| "сервер недоступен".to_string())
    }

    fn on_msg(&self, msg: Msg) {
        match msg {
            Msg::State { state } => self.apply(state),
            Msg::Ack { id, ok, err, liked } => {
                if let Some(Pending::Ack(_, callback)) = self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
                    callback(liked.unwrap_or(false));
                }
                if !ok {
                    crate::config::log(format!("remote: команда {id}: {}", err.unwrap_or_default()));
                }
            }
            Msg::Resp { id, status, body } => {
                if let Some(Pending::Resp(tx)) = self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
                    let body = base64::engine::general_purpose::STANDARD.decode(body).unwrap_or_default();
                    let _ = tx.send(Ok((status, body)));
                }
            }
            Msg::Err { id, msg } => {
                crate::config::log(format!("remote: {msg}"));
                if let Some(id) = id {
                    match self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
                        Some(Pending::Resp(tx)) => {
                            let _ = tx.send(Err(msg));
                        }
                        Some(Pending::Ack(_, callback)) => callback(false),
                        None => {}
                    }
                }
            }
            Msg::Ping => {
                let _ = self.send(Msg::Pong);
            }
            _ => {}
        }
    }

    fn apply(&self, wire: WireState) {
        let now = Instant::now();
        // Очередь шлётся, только если изменилась: считаем дешёвый хеш по id.
        let hash = wire.upcoming.iter().fold(1469598103934665603u64, |h, t| {
            (h ^ t.id.bytes().fold(0u64, |a, b| a.wrapping_mul(131).wrapping_add(b as u64))).wrapping_mul(1099511628211)
        });
        let queue_changed = self.queue_hash.swap(hash, Ordering::Relaxed) != hash;
        if queue_changed {
            self.queue_seq.fetch_add(1, Ordering::Relaxed);
        }
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        s.status = wire.status;
        s.uid = wire.uid;
        s.login = wire.login;
        s.has_plus = wire.has_plus;
        s.track = wire.track;
        s.source = wire.source;
        if queue_changed {
            s.upcoming = wire.upcoming;
        }
        s.position = wire.position;
        s.duration = wire.duration;
        s.volume = wire.volume;
        s.repeat = wire.repeat;
        s.shuffle = wire.shuffle;
        s.playing = wire.playing;
        s.loading = wire.loading;
        s.disliked = wire.disliked;
        s.resumed = wire.resumed;
        s.format = wire.format;
        s.error = wire.error.map(|m| (m, Instant::now()));
        drop(s);
        *self.last_state.lock().unwrap_or_else(|e| e.into_inner()) = Some(now);
    }

    fn fail(&self, reason: String) {
        if !self.alive.swap(false, Ordering::Relaxed) {
            return;
        }
        crate::config::log(format!("remote: соединение потеряно: {reason}"));
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        s.status = Status::Failed("сервер недоступен".into());
        s.playing = false;
        s.error = Some((format!("сервер недоступен: {reason}"), Instant::now()));
    }
}

fn io_loop(mut client: Client, rx: Receiver<Msg>, session: Weak<Session>) {
    loop {
        let Some(s) = session.upgrade() else { return };
        if !s.alive() {
            return;
        }
        loop {
            match rx.try_recv() {
                Ok(msg) => {
                    if let Err(e) = client.send(&msg) {
                        s.fail(e);
                        return;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        match client.recv(TICK) {
            Ok(Some(msg)) => s.on_msg(msg),
            Ok(None) => {}
            Err(e) => {
                s.fail(e);
                return;
            }
        }
        cleanup(&s);
    }
}

/// Колбэки, на которые не пришло подтверждение, не держим вечно.
fn cleanup(session: &Session) {
    let mut pending = session.pending.lock().unwrap_or_else(|e| e.into_inner());
    let stale: Vec<u64> = pending
        .iter()
        .filter_map(|(id, p)| match p {
            Pending::Ack(at, _) if at.elapsed() > Duration::from_secs(30) => Some(*id),
            _ => None,
        })
        .collect();
    for id in stale {
        if let Some(Pending::Ack(_, callback)) = pending.remove(&id) {
            callback(false);
        }
    }
}
