//! Веб-пульт: HTTPS-статика и WebSocket на том же сертификате, что и TCP-пульт.
//!
//! Протокол тот же (`Msg`), меняется только транспорт: одно сообщение WebSocket — один `Msg`.
//! Вход — PIN и `HttpOnly` cookie; токен в JavaScript не попадает.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use rustls::{Connection, ServerConnection};
use serde::Deserialize;
use serde_json::json;
use tungstenite::handshake::derive_accept_key;
use tungstenite::protocol::{Role, WebSocket};
use tungstenite::Message;

use super::super::allow;
use super::super::proto::{Msg, WireCmd};
use super::super::tls::TlsIo;
use super::{Inner, PairRefusal};

const INDEX: &[u8] = include_bytes!("web/index.html");
const APP_JS: &[u8] = include_bytes!("web/app.js");
const STYLE: &[u8] = include_bytes!("web/style.css");

const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const TICK: Duration = Duration::from_millis(250);
const STATE_EVERY: Duration = Duration::from_millis(500);

const CSP: &str = "default-src 'self'; img-src https://avatars.yandex.net data:; connect-src 'self' ws: wss:; style-src 'self'; script-src 'self'; object-src 'none'; frame-ancestors 'none'";

/// Одно HTTP-соединение: статика, спаривание или WebSocket.
pub(super) fn serve(inner: Arc<Inner>, sock: TcpStream, _peer: SocketAddr) {
    inner.active.fetch_add(1, Ordering::Relaxed);
    let _guard = super::ActiveGuard(&inner.active);
    let _ = sock.set_nodelay(true);
    let mut io = if inner.web_tls {
        let Ok(conn) = ServerConnection::new(inner.tls.clone()) else { return };
        let mut tls = TlsIo::new(Connection::Server(conn), sock);
        if tls.handshake(Duration::from_secs(5)).is_err() {
            return;
        }
        WebIo::Tls(Box::new(tls))
    } else {
        // Открытый HTTP: только для доверенной сети, включается явно (`web_tls = false`).
        WebIo::Plain(sock)
    };
    let _ = io.set_read_timeout(READ_TIMEOUT);
    let request = match read_request(&mut io) {
        Ok(request) => request,
        Err(_) => return,
    };
    let path = request.path.split('?').next().unwrap_or("/").to_string();
    match (request.method.as_str(), path.as_str()) {
        ("GET", "/") => {
            let _ = respond(&mut io, "200 OK", "text/html; charset=utf-8", &[("Cache-Control", "no-store")], INDEX);
        }
        ("GET", "/app.js") => {
            let _ = respond(&mut io, "200 OK", "text/javascript; charset=utf-8", &[("Cache-Control", "no-cache")], APP_JS);
        }
        ("GET", "/style.css") => {
            let _ = respond(&mut io, "200 OK", "text/css; charset=utf-8", &[("Cache-Control", "no-cache")], STYLE);
        }
        ("POST", "/pair") => pair(&inner, &mut io, &request),
        ("POST", "/logout") => logout(&inner, &mut io, &request),
        ("GET", "/ws") if is_websocket(&request) => websocket(inner.clone(), io, &request),
        ("GET", "/ws") => {
            let _ = respond_json(&mut io, "400 Bad Request", json!({"error": "websocket_only"}));
        }
        _ => {
            let _ = respond(&mut io, "404 Not Found", "text/plain; charset=utf-8", &[], b"not found");
        }
    }
}

#[derive(Deserialize)]
struct PairBody {
    pin: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    os: String,
    #[serde(default)]
    client_id: String,
}

fn pair(inner: &Arc<Inner>, io: &mut WebIo, request: &Request) {
    if !origin_ok(request) {
        let _ = respond_json(io, "403 Forbidden", json!({"error": "origin"}));
        return;
    }
    let Ok(body) = serde_json::from_slice::<PairBody>(&request.body) else {
        let _ = respond_json(io, "400 Bad Request", json!({"error": "body"}));
        return;
    };
    let name = if body.name.is_empty() { "Браузер".to_string() } else { body.name };
    let os = if body.os.is_empty() { "web".to_string() } else { body.os };
    match inner.try_pair(&body.pin, &name, &os, &body.client_id) {
        Ok(token) => {
            let cookie = cookie_header(inner, &token, false);
            let _ = respond_json_headers(
                io,
                "200 OK",
                &[("Set-Cookie", cookie.as_str())],
                json!({"server_name": inner.name, "server_id": inner.id}),
            );
        }
        Err(refusal) => refuse(io, refusal),
    }
}

fn logout(inner: &Arc<Inner>, io: &mut WebIo, request: &Request) {
    if !origin_ok(request) {
        let _ = respond_json(io, "403 Forbidden", json!({"error": "origin"}));
        return;
    }
    if let Some(token) = cookie(request) {
        let mut peers = inner.peers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(id) = peers.by_token(&token).map(|p| p.id.clone()) {
            peers.remove(&id);
            let snapshot = peers.clone();
            drop(peers);
            let _ = inner.store.save_peers(&snapshot);
        }
    }
    let _ = respond_json_headers(
        io,
        "200 OK",
        &[("Set-Cookie", cookie_header(inner, "", true).as_str())],
        json!({"ok": true}),
    );
}

fn refuse(io: &mut WebIo, refusal: PairRefusal) {
    let _ = respond_json(
        io,
        "403 Forbidden",
        json!({"error": refusal.reason, "retry_in_secs": refusal.retry}),
    );
}

fn websocket(inner: Arc<Inner>, mut io: WebIo, request: &Request) {
    if !origin_ok(request) {
        let _ = respond_json(&mut io, "403 Forbidden", json!({"error": "origin"}));
        return;
    }
    let Some(token) = cookie(request) else {
        let _ = respond_json(&mut io, "401 Unauthorized", json!({"error": "cookie"}));
        return;
    };
    {
        let mut peers = inner.peers.lock().unwrap_or_else(|e| e.into_inner());
        let Some(peer) = peers.by_token(&token) else {
            drop(peers);
            let _ = respond_json(&mut io, "401 Unauthorized", json!({"error": "token"}));
            return;
        };
        let id = peer.id.clone();
        peers.touch(&id);
    }
    inner.save_peers();
    // Рукопожатие WebSocket поверх уже открытого TLS: 101 и Sec-WebSocket-Accept.
    let key = request.headers.get("sec-websocket-key").cloned().unwrap_or_default();
    let accept = derive_accept_key(key.as_bytes());
    let head = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    if io.write_all(head.as_bytes()).and_then(|_| io.flush()).is_err() {
        return;
    }
    let _ = io.set_read_timeout(TICK);
    let mut online = super::Online { counter: &inner.online, active: true };
    inner.online.fetch_add(1, Ordering::Relaxed);

    let mut ws = WebSocket::from_raw_socket(io, Role::Server, None);
    let mut last_state = Instant::now() - STATE_EVERY;
    loop {
        if inner.stop.load(Ordering::Relaxed) {
            break;
        }
        match ws.read() {
            Ok(Message::Text(text)) => {
                if let Ok(message) = serde_json::from_str::<Msg>(text.as_str()) {
                    if !handle(&inner, &mut ws, message) {
                        break;
                    }
                }
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if is_timeout(&e) => {}
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => break,
            Err(e) => {
                crate::config::log(format!("remote: веб-соединение: {e}"));
                break;
            }
        }
        if last_state.elapsed() >= STATE_EVERY {
            if send(&mut ws, &Msg::State { state: inner.handler.state() }).is_err() {
                break;
            }
            last_state = Instant::now();
        }
    }
    online.active = false;
    inner.online.fetch_sub(1, Ordering::Relaxed);
    let _ = ws.close(None);
}

/// Возвращает false, когда соединение пора закрыть.
fn handle(inner: &Arc<Inner>, ws: &mut WebSocket<WebIo>, msg: Msg) -> bool {
    match msg {
        Msg::Ping => send(ws, &Msg::Pong).is_ok(),
        Msg::Cmd { id, cmd, trackid } => {
            if let (WireCmd::Seek(_), Some(trackid)) = (&cmd, trackid.as_deref()) {
                let current = inner.handler.state().trackid;
                if !trackid.is_empty() && !current.is_empty() && trackid != current {
                    return send(ws, &Msg::Ack { id, ok: false, err: Some("stale_track".into()), liked: None }).is_ok();
                }
            }
            let outcome = inner.handler.on_cmd(cmd, trackid);
            send(ws, &Msg::Ack { id, ok: outcome.ok, err: outcome.err, liked: outcome.liked }).is_ok()
        }
        Msg::Eq { state } => {
            inner.handler.on_eq(state);
            true
        }
        Msg::Req { id, method, url, headers, body } => {
            if let Err(reason) = allow::check(&method, &url) {
                return send(ws, &Msg::Err { id: Some(id), msg: reason }).is_ok();
            }
            let body = body.and_then(|text| base64::engine::general_purpose::STANDARD.decode(text).ok()).unwrap_or_default();
            match inner.handler.on_req(super::ProxyReq { method, url, headers, body }) {
                Ok(resp) => send(
                    ws,
                    &Msg::Resp { id, status: resp.status, body: base64::engine::general_purpose::STANDARD.encode(resp.body) },
                )
                .is_ok(),
                Err(e) => send(ws, &Msg::Err { id: Some(id), msg: e }).is_ok(),
            }
        }
        Msg::Err { msg, .. } => {
            crate::config::log(format!("remote: веб: {msg}"));
            true
        }
        _ => send(ws, &Msg::Err { id: None, msg: "unexpected".into() }).is_ok(),
    }
}

// `tungstenite::Error` большой, но это не горячий путь: сообщение на кадр.
#[allow(clippy::result_large_err)]
fn send(ws: &mut WebSocket<WebIo>, msg: &Msg) -> Result<(), tungstenite::Error> {
    let text = serde_json::to_string(msg).map_err(|_| tungstenite::Error::Utf8)?;
    ws.send(Message::Text(text.into()))
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

/// Поток веб-пульта: TLS или открытый TCP.
enum WebIo {
    Tls(Box<TlsIo>),
    Plain(TcpStream),
}

impl WebIo {
    fn set_read_timeout(&self, timeout: Duration) -> io::Result<()> {
        match self {
            WebIo::Tls(io) => io.set_read_timeout(timeout),
            WebIo::Plain(sock) => sock.set_read_timeout(Some(timeout)),
        }
    }
}

impl Read for WebIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            WebIo::Tls(io) => io.read(buf),
            WebIo::Plain(sock) => sock.read(buf),
        }
    }
}

impl Write for WebIo {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            WebIo::Tls(io) => io.write(buf),
            WebIo::Plain(sock) => sock.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            WebIo::Tls(io) => io.flush(),
            WebIo::Plain(sock) => sock.flush(),
        }
    }
}

/// Cookie входа. Без TLS флаг `Secure` не ставим: браузер такой cookie не сохранит.
fn cookie_header(inner: &Inner, token: &str, clear: bool) -> String {
    let secure = if inner.web_tls { "; Secure" } else { "" };
    let age = if clear { "Max-Age=0" } else { "Max-Age=31536000" };
    format!("yam_remote={token}; HttpOnly{secure}; SameSite=Strict; Path=/; {age}")
}

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn read_request(io: &mut WebIo) -> io::Result<Request> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    let head_end = loop {
        if let Some(pos) = find(&buf, b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > MAX_HEAD {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "заголовки"));
        }
        let n = io.read(&mut tmp)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "http"));
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split_whitespace();
    let method = first.next().unwrap_or_default().to_string();
    let path = first.next().unwrap_or_default().to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length = headers.get("content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    if length > MAX_BODY {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "тело"));
    }
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < length {
        let n = io.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(length);
    Ok(Request { method, path, headers, body })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn cookie(request: &Request) -> Option<String> {
    request
        .headers
        .get("cookie")?
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .find(|(name, _)| *name == "yam_remote")
        .map(|(_, value)| value.to_string())
}

fn is_websocket(request: &Request) -> bool {
    request.headers.get("upgrade").is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
        && request.headers.contains_key("sec-websocket-key")
}

fn origin_ok(request: &Request) -> bool {
    let Some(host) = request.headers.get("host") else { return false };
    if let Some(origin) = request.headers.get("origin") {
        // Схема зависит от режима веба: https с TLS и http без него.
        return origin.eq_ignore_ascii_case(&format!("https://{host}"))
            || origin.eq_ignore_ascii_case(&format!("http://{host}"));
    }
    // Некоторые клиенты не присылают Origin, но помечают запрос как свой.
    request.headers.get("sec-fetch-site").is_some_and(|v| v == "same-origin")
}

fn respond(io: &mut WebIo, status: &str, content_type: &str, extra: &[(&str, &str)], body: &[u8]) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: {CSP}\r\n",
        body.len()
    );
    for (name, value) in extra {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    io.write_all(head.as_bytes())?;
    io.write_all(body)?;
    io.flush()
}

fn respond_json(io: &mut WebIo, status: &str, value: serde_json::Value) -> io::Result<()> {
    respond_json_headers(io, status, &[], value)
}

fn respond_json_headers(io: &mut WebIo, status: &str, headers: &[(&str, &str)], value: serde_json::Value) -> io::Result<()> {
    let body = value.to_string();
    respond(io, status, "application/json; charset=utf-8", headers, body.as_bytes())
}
