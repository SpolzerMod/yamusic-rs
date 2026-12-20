//! Удалённое управление на Android: сервер управления и пульт.
//!
//! Пульт включается при запуске по `remote.mode = last`: интерфейс и данные идут через сервер,
//! своего аудио-движка нет. Сервер поднимается после входа в аккаунт, если включён в настройках.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use yamusic_core::api::Api;
use yamusic_core::config::{self, log, Config};
use yamusic_core::player::Player;
use yamusic_core::remote::client::{Client, Target};
use yamusic_core::remote::handler::PlayerHandler;
use yamusic_core::remote::mdns;
use yamusic_core::remote::server::{self, ServerCfg, ServerHandle};
use yamusic_core::remote::session::Session;
use yamusic_core::remote::store::{self, KnownServer, Store};

use crate::{now, sys, toast, App, Prof, RemoteServer, UI};

struct State {
    server: Option<Arc<ServerHandle>>,
    handler: Option<Arc<PlayerHandler>>,
    advert: Option<mdns::Advert>,
    timer: Option<slint::Timer>,
    player: Option<Player>,
    api: Option<Arc<Api>>,
}

impl State {
    const fn new() -> Self {
        State { server: None, handler: None, advert: None, timer: None, player: None, api: None }
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::new());
}

fn remote_dir() -> PathBuf {
    config::dir().join("remote")
}

fn hostname() -> String {
    sys::hostname().unwrap_or_else(|| "Android".into())
}

fn server_name() -> String {
    format!("{} · Яндекс Музыка RS", hostname())
}

fn with_prof(f: impl FnOnce(&Prof)) {
    if let Some(ui) = UI.get().and_then(|w| w.upgrade()) {
        f(&ui.global::<Prof>());
    }
}

/// Начальные значения настроек и колбэки экрана настроек.
pub fn bind(ui: &App) {
    let cfg = Config::load();
    let p = ui.global::<Prof>();
    p.set_remote_enabled(cfg.remote.enabled);
    p.set_remote_discoverable(cfg.remote.discoverable);
    p.set_remote_addr(last_addr(&cfg).into());
    p.set_remote_scanning(false);
    p.set_remote_found(ModelRc::from(Rc::new(VecModel::<RemoteServer>::default())));
    p.set_remote_selected(SharedString::new());

    let weak = ui.as_weak();
    p.on_remote_changed(move || {
        let Some(ui) = weak.upgrade() else { return };
        let p = ui.global::<Prof>();
        let enabled = p.get_remote_enabled();
        let discoverable = p.get_remote_discoverable();
        {
            let mut c = Config::load();
            c.remote.enabled = enabled;
            c.remote.discoverable = discoverable;
            c.save();
        }
        if enabled {
            let (player, api) = STATE.with(|s| {
                let s = s.borrow();
                (s.player.clone(), s.api.clone())
            });
            if let (Some(player), Some(api)) = (player, api) {
                start_server(&player, &api);
            }
        } else {
            stop_server();
        }
        set_advert(discoverable);
    });

    let weak = ui.as_weak();
    p.on_remote_pair(move || {
        let Some(ui) = weak.upgrade() else { return };
        pair_open(&ui);
    });

    let weak = ui.as_weak();
    p.on_remote_connect(move |addr, pin| {
        let Some(ui) = weak.upgrade() else { return };
        connect(&ui, addr.as_str(), pin.as_str());
    });

    p.on_remote_disconnect(|| disconnect());

    p.on_remote_scan(|| scan());
}

/// Вызывается после входа в аккаунт (локальный режим): можно поднимать сервер.
pub fn on_logged_in(ui: &App, api: Arc<Api>, player: &Player) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.player = Some(player.clone());
        s.api = Some(api.clone());
    });
    let cfg = Config::load();
    ui.global::<Prof>().set_remote_enabled(cfg.remote.enabled);
    if cfg.remote.enabled {
        start_server(player, &api);
    }
}

fn start_server(player: &Player, api: &Arc<Api>) {
    if STATE.with(|s| s.borrow().server.is_some()) {
        if let Some(handler) = STATE.with(|s| s.borrow().handler.clone()) {
            handler.set_api((**api).clone());
        }
        return;
    }
    let name = server_name();
    let handler = Arc::new(PlayerHandler::new(player.clone(), Some((**api).clone()), name.clone()));
    let cfg = Config::load().remote;
    match server::start(
        ServerCfg {
            name: name.clone(),
            port: cfg.port,
            pin_ttl_secs: cfg.pin_ttl_secs,
            web: cfg.web,
            web_port: cfg.web_port,
            web_tls: cfg.web_tls,
        },
        handler.clone(),
    ) {
        Ok(handle) => {
            log(format!("remote: сервер управления слушает порт {}", handle.port()));
            let handle = Arc::new(handle);
            let advert = cfg
                .discoverable
                .then(|| mdns::Advert::start(&name, handle.id(), "android", handle.port(), false))
                .flatten();
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                s.server = Some(handle);
                s.handler = Some(handler);
                s.advert = advert;
            });
            with_prof(|p| p.set_remote_enabled(true));
        }
        Err(e) => {
            log(format!("remote: сервер не запустился: {e}"));
            toast(format!("Сервер управления: {e}"));
        }
    }
}

fn stop_server() {
    let (server, handler, advert) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        (s.server.take(), s.handler.take(), s.advert.take())
    });
    if let Some(advert) = advert {
        advert.stop();
    }
    if let Some(server) = server {
        server.stop();
    }
    drop(handler);
    with_prof(|p| {
        p.set_remote_pin(SharedString::new());
        p.set_remote_pin_left(0);
    });
}

fn set_advert(on: bool) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if on {
            if s.advert.is_none() {
                if let Some(server) = &s.server {
                    let name = server_name();
                    s.advert = mdns::Advert::start(&name, server.id(), "android", server.port(), false);
                }
            }
        } else if let Some(advert) = s.advert.take() {
            advert.stop();
        }
    });
}

fn pair_open(ui: &App) {
    let Some(server) = STATE.with(|s| s.borrow().server.clone()) else {
        toast("Сначала включите сервер управления");
        return;
    };
    let pin = server.open_pairing();
    let left = server.pairing_state().1;
    let p = ui.global::<Prof>();
    p.set_remote_pin(pin.into());
    p.set_remote_pin_left(left as i32);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(advert) = s.advert.as_mut() {
            advert.set_pin(true);
        }
        if s.timer.is_none() {
            let timer = slint::Timer::default();
            timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), pair_tick);
            s.timer = Some(timer);
        }
    });
}

fn pair_tick() {
    let server = STATE.with(|s| s.borrow().server.clone());
    let Some(server) = server else { return };
    let (open, left) = server.pairing_state();
    with_prof(|p| {
        p.set_remote_pin_left(left as i32);
        if !open && !p.get_remote_pin().is_empty() {
            p.set_remote_pin(SharedString::new());
        }
    });
    if !open {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if let Some(advert) = s.advert.as_mut() {
                advert.set_pin(false);
            }
            if let Some(timer) = s.timer.take() {
                timer.stop();
            }
        });
    }
}

fn last_addr(cfg: &Config) -> String {
    cfg.remote
        .last_server
        .split_once('@')
        .map(|(_, addr)| addr.to_string())
        .unwrap_or_default()
}

fn connect(ui: &App, addr: &str, pin: &str) {
    let addr = addr.trim().to_string();
    let pin = pin.trim().to_string();
    if addr.is_empty() || !addr.contains(':') {
        ui.global::<Prof>().set_remote_error("Адрес вида 192.168.1.20:47832".into());
        return;
    }
    ui.global::<Prof>().set_remote_error("Подключаемся…".into());
    let weak = ui.as_weak();
    let name = hostname();
    std::thread::spawn(move || {
        let result = (|| -> Result<(String, String), String> {
            let store = Store::open(&remote_dir()).map_err(|e| format!("каталог remote: {e}"))?;
            let target = Target {
                addr: addr.clone(),
                name,
                os: "android".into(),
                client_id: store.client_id().to_string(),
                fingerprint: None,
                token: None,
                pin: (!pin.is_empty()).then_some(pin),
            };
            let paired = Client::connect(&target)?;
            let known = KnownServer {
                id: paired.server_id.clone(),
                name: paired.server_name.clone(),
                addr: addr.clone(),
                fingerprint: paired.fingerprint.clone(),
                token: paired.token.clone(),
                last_seen: store::now(),
            };
            let mut servers = store.known();
            servers.upsert(known);
            if let Err(e) = store.save_known(&servers) {
                log(format!("remote: known_servers: {e}"));
            }
            Ok((paired.server_id, addr))
        })();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            match result {
                Ok((id, addr)) => {
                    let mut c = Config::load();
                    c.remote.mode = "last".into();
                    c.remote.last_server = format!("{id}@{addr}");
                    c.save();
                    ui.global::<Prof>().set_remote_error(SharedString::new());
                    toast("Подключено, перезапуск…");
                    sys::restart_app();
                }
                Err(e) => ui.global::<Prof>().set_remote_error(e.into()),
            }
        });
    });
}

/// Ищет серверы в сети и сортирует: последний, тот же аккаунт, потом по времени.
fn scan() {
    with_prof(|p| {
        p.set_remote_scanning(true);
        p.set_remote_selected(SharedString::new());
        p.set_remote_found(ModelRc::from(Rc::new(VecModel::<RemoteServer>::default())));
    });
    let own_acc = {
        let uid = now::uid();
        (!uid.is_empty()).then(|| store::acc_hash(&uid))
    };
    let own_id = STATE.with(|s| s.borrow().server.as_ref().map(|s| s.id().to_string()));
    let last = last_addr(&Config::load());
    let known: HashMap<String, u64> = Store::open(&remote_dir())
        .map(|s| s.known().servers.into_iter().map(|s| (s.addr, s.last_seen)).collect())
        .unwrap_or_default();
    std::thread::spawn(move || {
        let mut found = mdns::discover(Duration::from_secs(2));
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
            with_prof(|p| {
                p.set_remote_scanning(false);
                p.set_remote_found(ModelRc::from(Rc::new(VecModel::from(list))));
            });
        });
    });
}

fn disconnect() {
    let mut c = Config::load();
    c.remote.mode = "local".into();
    c.save();
    toast("Локальный режим");
    sys::restart_app();
}

/// Подключение к последнему серверу при запуске (не дольше трёх секунд).
pub fn connect_on_start(cfg: &Config) -> Option<(Arc<Session>, String)> {
    if !cfg.remote.connect_on_start() {
        return None;
    }
    let (id, addr) = cfg.remote.last_server.split_once('@')?;
    let store = Store::open(&remote_dir()).ok()?;
    let known = store.known();
    let saved = known.by_id(id);
    let target = Target {
        addr: saved.map(|s| s.addr.clone()).unwrap_or_else(|| addr.to_string()),
        name: hostname(),
        os: "android".into(),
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
                Ok(session) => session,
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
