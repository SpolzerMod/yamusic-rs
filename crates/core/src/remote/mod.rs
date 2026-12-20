//! Удалённое управление по локальной сети.
//!
//! Один экземпляр (сервер) играет музыку и принимает пульты; другой (пульт) показывает тот же
//! интерфейс, но его запросы к API и команды плеера уходят на сервер. Аудио не передаётся.
//!
//! Слои:
//! - [`proto`] — сообщения и [`WireCmd`];
//! - [`frame`] — кадры «длина + JSON»;
//! - [`tls`] — TLS 1.3 и кадры поверх него;
//! - [`server`] — порт, спаривание по PIN, команды и состояние;
//! - [`client`] — подключение, пиннинг сертификата, спаривание;
//! - [`store`] — ключи, сертификат, `peers.json`, `known_servers.json`;
//! - [`allow`] — белый список запросов к API;
//! - [`addr`] — только локальная сеть.
//!
//! Пока модуль не подключён к интерфейсу (этап P2), его публичный API не используется:
//! отсюда `dead_code`. Флаг снимается, когда `Player` и `Api` получат удалённый транспорт.

#![allow(dead_code)]

pub mod addr;
pub mod allow;
pub mod client;
pub mod config;
pub mod frame;
pub mod handler;
pub mod mdns;
pub mod proto;
pub mod server;
pub mod session;
pub mod store;
pub mod tls;

pub use config::RemoteConfig;

/// Порт сервера по умолчанию.
pub const DEFAULT_PORT: u16 = 47832;

/// Порт веб-пульта по умолчанию.
pub const DEFAULT_WEB_PORT: u16 = 47833;

#[cfg(test)]
mod tests {
    use super::client::{Client, Target};
    use super::handler::PlayerHandler;
    use super::proto::{Msg, WireCmd, WireState};
    use super::server::{self, CmdOutcome, Handler, ProxyReq, ProxyResp, ServerCfg};
    use tungstenite::client::IntoClientRequest;
    use super::session::Session;
    use crate::api::Api;
    use crate::player::{Cmd, Player, Repeat, Status};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[derive(Default)]
    struct Mock {
        cmds: Mutex<Vec<WireCmd>>,
        state: Mutex<WireState>,
    }

    impl Handler for Mock {
        fn on_cmd(&self, cmd: WireCmd, _trackid: Option<String>) -> CmdOutcome {
            self.cmds.lock().unwrap().push(cmd);
            CmdOutcome::ok()
        }

        fn on_req(&self, _req: ProxyReq) -> Result<ProxyResp, String> {
            Ok(ProxyResp { status: 200, body: b"{\"result\":{}}".to_vec() })
        }

        fn state(&self) -> WireState {
            self.state.lock().unwrap().clone()
        }

        fn account_hash(&self) -> Option<String> {
            Some("acc-hash".into())
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let mut buf = [0u8; 8];
        getrandom::fill(&mut buf).unwrap();
        let name: String = buf.iter().map(|b| format!("{b:02x}")).collect();
        std::env::temp_dir().join(format!("yamusic-remote-{tag}-{name}"))
    }

    fn target(port: u16) -> Target {
        Target {
            addr: format!("127.0.0.1:{port}"),
            name: "Пульт".into(),
            os: "linux".into(),
            client_id: "c1".into(),
            ..Default::default()
        }
    }

    fn wait_for(ms: u64, mut done: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        false
    }

    /// P2: пульт живёт на настоящих `Player` и `Api`, но команды и состояние идут через сервер.
    #[test]
    fn remote_player_and_api_facade() {
        let dir = temp_dir("facade");
        let server_player = Player::spawn(Arc::new(|| {}));
        let handler = Arc::new(PlayerHandler::new(server_player, None, "Сервер".into()));
        let server = server::start_in(
            &dir,
            ServerCfg { name: "Сервер".into(), port: 0, pin_ttl_secs: 60, web: false, web_port: 0, web_tls: true },
            handler,
        )
        .unwrap();
        let pin = server.open_pairing();
        let paired = Client::connect(&Target { pin: Some(pin), ..target(server.port()) }).unwrap();
        let session = Session::start(paired).unwrap();
        let api = Api::remote(session.clone());
        let player = Player::remote(session.clone(), api.clone());

        // Первый снимок: сервер отдаёт своё состояние, а не локальное.
        assert!(wait_for(3000, || player.state().status == Status::LoggedOut), "нет state");
        assert!(wait_for(3000, || (player.state().volume - 0.6).abs() < 0.01), "громкость не пришла");

        player.send(Cmd::Volume(0.3));
        assert!(wait_for(3000, || (player.state().volume - 0.3).abs() < 0.01), "громкость не изменилась");

        player.send(Cmd::Repeat(Repeat::One));
        assert!(wait_for(3000, || player.state().repeat == Repeat::One), "повтор не изменился");

        // Без трека перематывать нечего, и запрос к API без токена на сервере — ошибка.
        assert!(player.seek(10.0).is_none());
        assert!(api.account().is_err());
        assert!(session.alive());

        server.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_pages_pair_cookie_and_logout() {
        let dir = temp_dir("web");
        let handler = Arc::new(Mock::default());
        let server = server::start_in(
            &dir,
            ServerCfg { name: "Веб".into(), port: 0, pin_ttl_secs: 60, web: true, web_port: 0, web_tls: true },
            handler,
        )
        .unwrap();
        let port = server.web_port().expect("веб-порт");
        let base = format!("https://127.0.0.1:{port}");
        let http = reqwest::blocking::Client::builder()
            .danger_accept_invalid_certs(true)
            .no_proxy()
            .build()
            .unwrap();

        let page = http.get(format!("{base}/")).send().unwrap();
        assert_eq!(page.status(), 200);
        assert!(page.text().unwrap().contains("<!doctype html>"));

        let css = http.get(format!("{base}/style.css")).send().unwrap();
        assert_eq!(css.status(), 200);

        let pin = server.open_pairing();
        let pair = http
            .post(format!("{base}/pair"))
            .header("Origin", base.clone())
            .json(&serde_json::json!({"pin": pin, "name": "Браузер", "os": "web"}))
            .send()
            .unwrap();
        assert_eq!(pair.status(), 200);
        let cookie = pair.headers().get("set-cookie").unwrap().to_str().unwrap().to_string();
        assert!(cookie.contains("yam_remote=") && cookie.contains("HttpOnly"), "{cookie}");
        let token = cookie.split(';').next().unwrap().to_string();

        // Чужой Origin — отказ до спаривания.
        let foreign = http
            .post(format!("{base}/pair"))
            .header("Origin", "https://evil.example")
            .json(&serde_json::json!({"pin": pin}))
            .send()
            .unwrap();
        assert_eq!(foreign.status(), 403);

        // WebSocket без cookie — 401, с cookie но без апгрейда — 400.
        let unauth = http
            .get(format!("{base}/ws"))
            .header("Origin", base.clone())
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
            .send()
            .unwrap();
        assert_eq!(unauth.status(), 401);
        let upgrade = http
            .get(format!("{base}/ws"))
            .header("Origin", base.clone())
            .header("Cookie", token.clone())
            .send()
            .unwrap();
        assert_eq!(upgrade.status(), 400);

        let logout = http
            .post(format!("{base}/logout"))
            .header("Origin", base.clone())
            .header("Cookie", token.clone())
            .send()
            .unwrap();
        assert_eq!(logout.status(), 200);
        assert!(logout.headers()["set-cookie"].to_str().unwrap().contains("Max-Age=0"));

        let after = http
            .get(format!("{base}/ws"))
            .header("Origin", base.clone())
            .header("Cookie", token)
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
            .send()
            .unwrap();
        assert_eq!(after.status(), 401);

        server.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Проверка сертификата для теста: самоподписанный сервер.
    #[derive(Debug)]
    struct AnyCert(Arc<rustls::crypto::CryptoProvider>);

    impl rustls::client::danger::ServerCertVerifier for AnyCert {
        fn verify_server_cert(
            &self,
            _end_entity: &rustls::pki_types::CertificateDer<'_>,
            _intermediates: &[rustls::pki_types::CertificateDer<'_>],
            _server_name: &rustls::pki_types::ServerName<'_>,
            _ocsp: &[u8],
            _now: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &rustls::pki_types::CertificateDer<'_>,
            _dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }

        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &rustls::pki_types::CertificateDer<'_>,
            _dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }

        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }

    #[test]
    fn web_websocket_command_and_state() {
        let dir = temp_dir("ws");
        let handler = Arc::new(Mock::default());
        *handler.state.lock().unwrap() = WireState { seq: 3, server_name: "Веб".into(), ..Default::default() };
        let server = server::start_in(
            &dir,
            ServerCfg { name: "Веб".into(), port: 0, pin_ttl_secs: 60, web: true, web_port: 0, web_tls: true },
            handler.clone(),
        )
        .unwrap();
        let port = server.web_port().expect("веб-порт");
        let base = format!("https://127.0.0.1:{port}");
        let http = reqwest::blocking::Client::builder()
            .danger_accept_invalid_certs(true)
            .no_proxy()
            .build()
            .unwrap();
        let pin = server.open_pairing();
        let pair = http
            .post(format!("{base}/pair"))
            .header("Origin", base.clone())
            .json(&serde_json::json!({"pin": pin}))
            .send()
            .unwrap();
        assert_eq!(pair.status(), 200);
        let token = pair.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCert(provider)))
            .with_no_client_auth();
        let name = rustls::pki_types::ServerName::try_from("yamusic-rs".to_string()).unwrap();
        let conn = rustls::ClientConnection::new(Arc::new(cfg), name).unwrap();
        let sock = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut io = super::tls::TlsIo::new(rustls::Connection::Client(conn), sock);
        io.handshake(Duration::from_secs(5)).unwrap();

        let mut request = format!("wss://127.0.0.1:{port}/ws").into_client_request().unwrap();
        request.headers_mut().insert("cookie", reqwest::header::HeaderValue::from_str(&token).unwrap());
        request.headers_mut().insert("origin", reqwest::header::HeaderValue::from_str(&base).unwrap());
        let (mut ws, _) = tungstenite::client::client(request, io).unwrap();
        ws.send(tungstenite::Message::text(r#"{"t":"cmd","id":7,"cmd":"PlayPause"}"#)).unwrap();
        let mut ack = false;
        for _ in 0..20 {
            match ws.read().unwrap() {
                tungstenite::Message::Text(text) if text.contains("\"ack\"") => {
                    ack = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(ack, "нет ack от веб-пульта");
        assert_eq!(handler.cmds.lock().unwrap().len(), 1);

        server.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn garbage_on_tls_port_is_closed() {
        use std::io::{Read, Write};
        let dir = temp_dir("garbage");
        let server = server::start_in(
            &dir,
            ServerCfg { name: "Мусор".into(), port: 0, pin_ttl_secs: 5, web: false, web_port: 0, web_tls: true },
            Arc::new(Mock::default()),
        )
        .unwrap();
        let mut sock = std::net::TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        sock.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut buf = [0u8; 16];
        let n = sock.read(&mut buf).unwrap_or(0);
        assert_eq!(n, 0, "сервер должен закрыть соединение без TLS");
        server.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_remotes_are_counted() {
        let dir = temp_dir("two");
        let server = server::start_in(
            &dir,
            ServerCfg { name: "Два".into(), port: 0, pin_ttl_secs: 60, web: false, web_port: 0, web_tls: true },
            Arc::new(Mock::default()),
        )
        .unwrap();
        let pin1 = server.open_pairing();
        let first = Client::connect(&Target { pin: Some(pin1), ..target(server.port()) }).unwrap();
        let pin2 = server.open_pairing();
        let second = Client::connect(&Target { pin: Some(pin2), ..target(server.port()) }).unwrap();
        assert!(wait_for(3000, || server.online() == 2), "два пульта не учтены: {}", server.online());
        drop(first.client);
        assert!(wait_for(3000, || server.online() == 1), "после обрыва осталось {}", server.online());
        drop(second.client);
        server.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ручной замер: память процесса с тремя пультами и задержка команды на loopback.
    #[test]
    #[ignore]
    fn perf_three_remotes() {
        fn rss_kb() -> u64 {
            std::fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|text| {
                    text.lines()
                        .find(|line| line.starts_with("VmRSS:"))?
                        .split_whitespace()
                        .nth(1)?
                        .parse()
                        .ok()
                })
                .unwrap_or(0)
        }
        let dir = temp_dir("perf");
        let base = rss_kb();
        let server = server::start_in(
            &dir,
            ServerCfg { name: "Замер".into(), port: 0, pin_ttl_secs: 60, web: false, web_port: 0, web_tls: true },
            Arc::new(Mock::default()),
        )
        .unwrap();
        let mut clients = Vec::new();
        for _ in 0..3 {
            let pin = server.open_pairing();
            clients.push(Client::connect(&Target { pin: Some(pin), ..target(server.port()) }).unwrap());
        }
        assert!(wait_for(3000, || server.online() == 3), "пульты не подключились");
        std::thread::sleep(Duration::from_secs(2));
        let after = rss_kb();
        let started = Instant::now();
        for _ in 0..20 {
            let _ = clients[0].client.command(WireCmd::PlayPause, None).unwrap();
        }
        let avg = started.elapsed() / 20;
        println!("RSS: {} → {} КБ (+{}), ack: {:?}", base, after, after.saturating_sub(base), avg);
        assert!(avg < Duration::from_millis(100), "медленный ack: {avg:?}");
        for client in clients {
            drop(client.client);
        }
        server.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_without_tls_uses_plain_http_and_ws() {
        let dir = temp_dir("plain");
        let handler = Arc::new(Mock::default());
        let server = server::start_in(
            &dir,
            ServerCfg { name: "Без TLS".into(), port: 0, pin_ttl_secs: 60, web: true, web_port: 0, web_tls: false },
            handler.clone(),
        )
        .unwrap();
        let port = server.web_port().expect("веб-порт");
        let base = format!("http://127.0.0.1:{port}");
        let http = reqwest::blocking::Client::builder().no_proxy().build().unwrap();

        let page = http.get(format!("{base}/")).send().unwrap();
        assert_eq!(page.status(), 200);

        let pin = server.open_pairing();
        let pair = http
            .post(format!("{base}/pair"))
            .header("Origin", base.clone())
            .json(&serde_json::json!({"pin": pin}))
            .send()
            .unwrap();
        assert_eq!(pair.status(), 200);
        let cookie = pair.headers()["set-cookie"].to_str().unwrap().to_string();
        assert!(cookie.contains("HttpOnly") && !cookie.contains("Secure"), "{cookie}");
        let token = cookie.split(';').next().unwrap().to_string();

        let mut request = format!("ws://127.0.0.1:{port}/ws").into_client_request().unwrap();
        request.headers_mut().insert("cookie", reqwest::header::HeaderValue::from_str(&token).unwrap());
        request.headers_mut().insert("origin", reqwest::header::HeaderValue::from_str(&base).unwrap());
        let sock = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (mut ws, _) = tungstenite::client::client(request, sock).unwrap();
        ws.send(tungstenite::Message::text(r#"{"t":"cmd","id":1,"cmd":"Next"}"#)).unwrap();
        let mut ack = false;
        for _ in 0..20 {
            if let tungstenite::Message::Text(text) = ws.read().unwrap() {
                if text.contains("\"ack\"") {
                    ack = true;
                    break;
                }
            }
        }
        assert!(ack, "нет ack по открытому ws");
        assert_eq!(handler.cmds.lock().unwrap().len(), 1);

        server.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn busy_port_is_skipped() {
        let dir = temp_dir("port");
        let busy = std::net::TcpListener::bind(("0.0.0.0", 0)).unwrap();
        let port = busy.local_addr().unwrap().port();
        let server = server::start_in(
            &dir,
            ServerCfg { name: "Занятый".into(), port, pin_ttl_secs: 5, web: false, web_port: 0, web_tls: true },
            Arc::new(Mock::default()),
        )
        .unwrap();
        assert_ne!(server.port(), port, "сервер занял чужой порт");
        assert_eq!(server.port(), port + 1);
        server.stop();
        drop(busy);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pairing_commands_state_and_revocation() {
        let dir = temp_dir("it");
        let handler = Arc::new(Mock::default());
        *handler.state.lock().unwrap() = WireState { trackid: "t1".into(), seq: 42, ..Default::default() };
        let server = server::start_in(
            &dir,
            ServerCfg { name: "Тестовый".into(), port: 0, pin_ttl_secs: 60, web: false, web_port: 0, web_tls: true },
            handler.clone(),
        )
        .unwrap();
        let port = server.port();
        assert_eq!(server.peers().len(), 0);

        // Окно закрыто: подключиться нельзя.
        let err = Client::connect(&target(port)).unwrap_err();
        assert!(err.contains("окно спаривания"), "{err}");

        // Неверный PIN.
        let pin = server.open_pairing();
        let wrong = if pin == "0000" { "1111" } else { "0000" };
        let err = Client::connect(&Target { pin: Some(wrong.into()), ..target(port) }).unwrap_err();
        assert!(err.contains("PIN"), "{err}");

        // Верный PIN: токен и отпечаток.
        let mut paired = Client::connect(&Target { pin: Some(pin), ..target(port) }).unwrap();
        assert_eq!(paired.server_name, "Тестовый");
        assert_eq!(paired.acc.as_deref(), Some("acc-hash"));
        assert_eq!(paired.server_id.len(), 16);
        assert_eq!(paired.fingerprint.len(), 64);
        assert_eq!(server.peers().len(), 1);

        // Команда доходит до плеера.
        match paired.client.command(WireCmd::Next, None).unwrap() {
            Msg::Ack { ok, .. } => assert!(ok),
            other => panic!("не ack: {other:?}"),
        }
        assert_eq!(handler.cmds.lock().unwrap().len(), 1);

        // Перемотка устаревшего трека отклоняется.
        match paired.client.command(WireCmd::Seek(10.0), Some("t2".into())).unwrap() {
            Msg::Ack { ok, err, .. } => {
                assert!(!ok);
                assert_eq!(err.as_deref(), Some("stale_track"));
            }
            other => panic!("не ack: {other:?}"),
        }

        // Состояние приходит само.
        let mut state = None;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Some(Msg::State { state: s }) = paired.client.recv(Duration::from_millis(300)).unwrap() {
                state = Some(s);
                break;
            }
        }
        assert_eq!(state.map(|s| s.seq), Some(42));

        // Прокси API.
        let (status, body) = paired
            .client
            .request("GET", "https://api.music.yandex.net/account/status", Default::default(), None)
            .unwrap();
        assert_eq!(status, 200);
        assert!(body.starts_with(b"{\"result\""));

        // Запрещённый путь не уходит наружу.
        let err = paired
            .client
            .request("GET", "https://api.music.yandex.net/token", Default::default(), None)
            .unwrap_err();
        assert!(err.contains("запрещён"), "{err}");

        // Повторный вход по токену, без PIN.
        let token = paired.token.clone();
        let fingerprint = paired.fingerprint.clone();
        drop(paired.client);
        let mut again = Client::connect(&Target {
            token: Some(token.clone()),
            fingerprint: Some(fingerprint.clone()),
            ..target(port)
        })
        .unwrap();
        match again.client.command(WireCmd::PlayPause, None).unwrap() {
            Msg::Ack { ok, .. } => assert!(ok),
            other => panic!("не ack: {other:?}"),
        }

        // Подмена сертификата отвергается до отправки токена.
        let err = Client::connect(&Target {
            token: Some(token.clone()),
            fingerprint: Some("00".repeat(32)),
            ..target(port)
        })
        .unwrap_err();
        assert!(err.contains("подменили"), "{err}");

        // Отзыв устройства закрывает вход.
        assert!(server.revoke("c1"));
        assert!(server.peers().is_empty());
        let err = Client::connect(&Target { token: Some(token), fingerprint: Some(fingerprint), ..target(port) })
            .unwrap_err();
        assert!(err.contains("окно спаривания"), "{err}");

        server.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
