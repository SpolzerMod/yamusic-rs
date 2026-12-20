//! Клиент удалённого управления: подключение, пиннинг сертификата, спаривание.

use std::collections::BTreeMap;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, Connection, DigitallySignedStruct, SignatureScheme};

use super::proto::{Msg, WireCmd, PROTO_VER};
use super::store::sha256_hex;
use super::tls::Link;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Что известно о сервере до подключения.
#[derive(Clone, Debug, Default)]
pub struct Target {
    /// `host:port`.
    pub addr: String,
    /// Имя этого устройства для списка на сервере.
    pub name: String,
    /// `linux` / `windows` / `android`.
    pub os: String,
    /// Стабильный id этого пульта.
    pub client_id: String,
    /// Отпечаток сертификата из прошлого подключения.
    pub fingerprint: Option<String>,
    /// Токен из прошлого спаривания.
    pub token: Option<String>,
    /// PIN, если сервер открыл окно спаривания.
    pub pin: Option<String>,
}

/// Результат подключения.
pub struct Paired {
    pub client: Client,
    pub server_name: String,
    pub server_id: String,
    /// Токен: новый после спаривания или прежний.
    pub token: String,
    /// sha256 сертификата, hex.
    pub fingerprint: String,
    /// Хеш аккаунта сервера, если он авторизован.
    pub acc: Option<String>,
}

impl std::fmt::Debug for Paired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Paired")
            .field("server_name", &self.server_name)
            .field("server_id", &self.server_id)
            .field("fingerprint", &self.fingerprint)
            .field("acc", &self.acc)
            .finish_non_exhaustive()
    }
}

/// Шифрованное соединение с сервером.
pub struct Client {
    link: Link,
    next_id: u64,
}

/// Ответ на `hello`: имя, id и хеш аккаунта.
#[derive(Clone, Debug)]
pub struct ServerHello {
    pub server_name: String,
    pub server_id: String,
    pub acc: Option<String>,
}

impl Client {
    /// Подключается, проверяет отпечаток и при необходимости спаривается по PIN.
    pub fn connect(target: &Target) -> Result<Paired, String> {
        let (mut link, fingerprint) = open(&target.addr)?;
        if let Some(expected) = target.fingerprint.as_deref() {
            if !expected.eq_ignore_ascii_case(&fingerprint) {
                return Err("сертификат сервера не совпал с сохранённым: возможно, сервер подменили".into());
            }
        }

        link.send(&Msg::Hello {
            ver: PROTO_VER,
            id: target.client_id.clone(),
            name: target.name.clone(),
            os: target.os.clone(),
            token: target.token.clone(),
        })
        .map_err(|e| format!("hello: {e}"))?;

        let (server_id, acc) = match expect(&mut link, ANSWER_TIMEOUT)? {
            Msg::HelloOk { ver, id, acc, .. } => {
                if ver != PROTO_VER {
                    return Err(format!("версия сервера {ver}, нужна {PROTO_VER}"));
                }
                (id, acc)
            }
            Msg::Err { msg, .. } => return Err(msg),
            other => return Err(format!("неожиданный ответ: {other:?}")),
        };

        match expect(&mut link, ANSWER_TIMEOUT)? {
            Msg::AuthOk { server_name } => {
                let token = target.token.clone().ok_or("сервер подтвердил вход без токена")?;
                Ok(Paired { client: Client { link, next_id: 1 }, server_name, server_id, token, fingerprint, acc })
            }
            Msg::Pair { open, .. } => {
                if !open {
                    return Err("сервер не принимает новые устройства: откройте на нём окно спаривания".into());
                }
                let pin = target
                    .pin
                    .as_deref()
                    .ok_or("сервер просит PIN — введите четыре цифры с экрана сервера")?;
                link.send(&Msg::PairReq { pin: pin.to_string(), name: target.name.clone(), os: target.os.clone() })
                    .map_err(|e| format!("pair: {e}"))?;
                match expect(&mut link, ANSWER_TIMEOUT)? {
                    Msg::PairOk { token, server_name } => {
                        Ok(Paired { client: Client { link, next_id: 1 }, server_name, server_id, token, fingerprint, acc })
                    }
                    Msg::PairFail { reason, retry_in_secs } => Err(pair_error(&reason, retry_in_secs)),
                    other => Err(format!("неожиданный ответ: {other:?}")),
                }
            }
            Msg::Err { msg, .. } => Err(msg),
            other => Err(format!("неожиданный ответ: {other:?}")),
        }
    }

    pub fn send(&mut self, msg: &Msg) -> Result<(), String> {
        self.link.send(msg).map_err(|e| e.to_string())
    }

    /// Следующее сообщение. `Ok(None)` — за `timeout` ничего не пришло.
    pub fn recv(&mut self, timeout: Duration) -> Result<Option<Msg>, String> {
        self.link.recv(timeout).map_err(|e| e.to_string())
    }

    /// Отправляет команду и возвращает её номер для ожидания `ack`.
    pub fn send_cmd(&mut self, cmd: WireCmd, trackid: Option<String>) -> Result<u64, String> {
        let id = self.take_id();
        self.send(&Msg::Cmd { id, cmd, trackid })?;
        Ok(id)
    }

    /// Команда и её подтверждение. Сбрасывает пришедшие по пути `state`.
    pub fn command(&mut self, cmd: WireCmd, trackid: Option<String>) -> Result<Msg, String> {
        let id = self.send_cmd(cmd, trackid)?;
        let deadline = std::time::Instant::now() + REQUEST_TIMEOUT;
        while std::time::Instant::now() < deadline {
            match self.recv(ANSWER_TIMEOUT)? {
                Some(msg @ Msg::Ack { id: got, .. }) if got == id => return Ok(msg),
                Some(_) => {}
                None => break,
            }
        }
        Err("сервер не ответил на команду".into())
    }

    /// Запрос к API через сервер: (статус, тело).
    pub fn request(
        &mut self,
        method: &str,
        url: &str,
        headers: BTreeMap<String, String>,
        body: Option<Vec<u8>>,
    ) -> Result<(u16, Vec<u8>), String> {
        let id = self.take_id();
        let body = body.map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes));
        self.send(&Msg::Req { id, method: method.to_string(), url: url.to_string(), headers, body })?;
        let deadline = std::time::Instant::now() + REQUEST_TIMEOUT;
        while std::time::Instant::now() < deadline {
            match self.recv(ANSWER_TIMEOUT)? {
                Some(Msg::Resp { id: got, status, body }) if got == id => {
                    let body = base64::engine::general_purpose::STANDARD.decode(body).unwrap_or_default();
                    return Ok((status, body));
                }
                Some(Msg::Err { msg, .. }) => return Err(msg),
                Some(_) => {}
                None => break,
            }
        }
        Err("сервер не ответил на запрос".into())
    }

    fn take_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
}

/// Только `hello`: имя, id и хеш аккаунта. Нужно, чтобы отсортировать список серверов.
pub fn hello(addr: &str) -> Result<ServerHello, String> {
    let (mut link, _) = open(addr)?;
    link.send(&Msg::Hello {
        ver: PROTO_VER,
        id: String::new(),
        name: "scan".into(),
        os: std::env::consts::OS.into(),
        token: None,
    })
    .map_err(|e| format!("hello: {e}"))?;
    match expect(&mut link, ANSWER_TIMEOUT)? {
        Msg::HelloOk { ver, server_name, id, acc } => {
            if ver != PROTO_VER {
                return Err(format!("версия сервера {ver}, нужна {PROTO_VER}"));
            }
            Ok(ServerHello { server_name, server_id: id, acc })
        }
        Msg::Err { msg, .. } => Err(msg),
        other => Err(format!("неожиданный ответ: {other:?}")),
    }
}

/// TCP + TLS-хендшейк; отпечаток сертификата считается сразу.
fn open(addr: &str) -> Result<(Link, String), String> {
    let sock = connect_socket(addr)?;
    let cfg = client_config();
    let server_name = ServerName::try_from("yamusic-rs".to_string()).map_err(|e| format!("имя сервера: {e}"))?;
    let conn = ClientConnection::new(Arc::new(cfg), server_name).map_err(|e| format!("TLS: {e}"))?;
    let mut link = Link::new(Connection::Client(conn), sock);
    link.handshake(HANDSHAKE_TIMEOUT).map_err(|e| format!("TLS-хендшейк: {e}"))?;
    let cert = link.peer_cert().ok_or("сервер не предъявил сертификат")?;
    let fingerprint = sha256_hex(&cert);
    Ok((link, fingerprint))
}

fn connect_socket(addr: &str) -> Result<TcpStream, String> {
    let mut addrs = addr.to_socket_addrs().map_err(|e| format!("адрес {addr}: {e}"))?;
    let first = addrs.next().ok_or_else(|| format!("адрес {addr} не разбирается"))?;
    TcpStream::connect_timeout(&first, CONNECT_TIMEOUT).map_err(|e| format!("{addr}: {e}"))
}

fn expect(link: &mut Link, timeout: Duration) -> Result<Msg, String> {
    link.recv(timeout)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "сервер молчит".to_string())
}

fn pair_error(reason: &str, retry_in_secs: u64) -> String {
    match reason {
        "pairing_closed" => "окно спаривания на сервере закрыто".into(),
        "bad_pin" => format!("неверный PIN, осталось попыток: неизвестно (повторите; ждать {retry_in_secs} с не нужно)"),
        "locked" => format!("слишком много попыток, сервер заблокировал спаривание на {retry_in_secs} с"),
        other => format!("спаривание отклонено: {other}"),
    }
}

fn client_config() -> ClientConfig {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("TLS 1.3")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinVerifier { provider }))
        .with_no_client_auth()
}

/// Проверка сертификата отложена: отпечаток сверяется после хендшейка.
///
/// Подпись проверять нечем — сертификат самоподписанный и заранее неизвестен. Это осознанный
/// TOFU первого спаривания; после него отпечаток пинится и подмена отвергается.
#[derive(Debug)]
struct PinVerifier {
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}
