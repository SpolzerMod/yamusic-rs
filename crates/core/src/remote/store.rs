//! Файлы удалённого управления: id сервера, сертификат, сопряжённые устройства.
//!
//! Всё лежит в `<каталог данных>/remote` с правами только для владельца: ключ TLS и токены
//! пультов не должны читаться другими пользователями.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Сопряжённое устройство на сервере. Токен хранится только хешем.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub os: String,
    /// `sha256(token)` в hex.
    pub token_sha256: String,
    pub paired_at: u64,
    pub last_seen: u64,
}

/// `peers.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Peers {
    #[serde(default)]
    pub peers: Vec<Peer>,
}

impl Peers {
    pub fn by_token(&self, token: &str) -> Option<&Peer> {
        let hash = sha256_hex(token.as_bytes());
        self.peers.iter().find(|p| p.token_sha256 == hash)
    }

    pub fn touch(&mut self, id: &str) {
        if let Some(peer) = self.peers.iter_mut().find(|p| p.id == id) {
            peer.last_seen = now();
        }
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.peers.len();
        self.peers.retain(|p| p.id != id);
        self.peers.len() != before
    }
}

/// Сервер, к которому уже подключались (сторона пульта).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnownServer {
    pub id: String,
    pub name: String,
    pub addr: String,
    /// sha256 сертификата, hex.
    pub fingerprint: String,
    pub token: String,
    pub last_seen: u64,
}

/// `known_servers.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Known {
    #[serde(default)]
    pub servers: Vec<KnownServer>,
}

impl Known {
    pub fn by_id(&self, id: &str) -> Option<&KnownServer> {
        self.servers.iter().find(|s| s.id == id)
    }

    pub fn upsert(&mut self, server: KnownServer) {
        match self.servers.iter_mut().find(|s| s.id == server.id) {
            Some(old) => *old = server,
            None => self.servers.push(server),
        }
    }
}

/// Отпечаток сертификата в том же виде, что хранится на пульте.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Короткий публичный хеш аккаунта для сравнения «тот же аккаунт» после `hello`.
pub fn acc_hash(uid: &str) -> String {
    let digest = Sha256::digest(uid.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(&digest[..8])
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn random_hex(bytes: usize) -> io::Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| io::Error::other(format!("нет случайных чисел: {e}")))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Секрет для токена пульта: 32 случайных байта.
pub fn random_token() -> io::Result<String> {
    random_hex(32)
}

/// Стабильный id устройства: 8 случайных байт.
pub fn random_id() -> io::Result<String> {
    random_hex(8)
}

/// Каталог `remote` и его содержимое.
pub struct Store {
    dir: PathBuf,
    id: String,
    client_id: String,
    cert: Vec<u8>,
    key: Vec<u8>,
}

impl Store {
    /// Открывает каталог, создавая id и сертификат при первом запуске.
    pub fn open(dir: &Path) -> io::Result<Store> {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
        let id = match read(&dir.join("server_id")) {
            Ok(text) if !text.trim().is_empty() => text.trim().to_string(),
            _ => {
                let id = random_hex(8)?;
                write(&dir.join("server_id"), id.as_bytes())?;
                id
            }
        };
        let client_id = match read(&dir.join("client_id")) {
            Ok(text) if !text.trim().is_empty() => text.trim().to_string(),
            _ => {
                let id = random_hex(8)?;
                write(&dir.join("client_id"), id.as_bytes())?;
                id
            }
        };
        let (cert, key) = match (fs::read(dir.join("server.crt")), fs::read(dir.join("server.key"))) {
            (Ok(cert), Ok(key)) if !cert.is_empty() && !key.is_empty() => (cert, key),
            _ => {
                let generated = generate_cert()?;
                write(&dir.join("server.crt"), &generated.0)?;
                write(&dir.join("server.key"), &generated.1)?;
                generated
            }
        };
        Ok(Store { dir: dir.to_path_buf(), id, client_id, cert, key })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 16 hex-символов; для показа — первые 6.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Id этого устройства как пульта (он же id в `peers.json` сервера).
    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    pub fn cert(&self) -> &[u8] {
        &self.cert
    }

    pub fn key(&self) -> &[u8] {
        &self.key
    }

    pub fn fingerprint(&self) -> String {
        sha256_hex(&self.cert)
    }

    pub fn peers(&self) -> Peers {
        fs::read_to_string(self.dir.join("peers.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_peers(&self, peers: &Peers) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(peers).map_err(io::Error::other)?;
        write(&self.dir.join("peers.json"), &json)
    }

    pub fn known(&self) -> Known {
        fs::read_to_string(self.dir.join("known_servers.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_known(&self, known: &Known) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(known).map_err(io::Error::other)?;
        write(&self.dir.join("known_servers.json"), &json)
    }
}

fn read(path: &Path) -> io::Result<String> {
    fs::read_to_string(path)
}

/// Пишет файл атомарно и закрывает его от других пользователей.
fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path)
}

/// Самоподписанный сертификат: DER сертификата и DER ключа (PKCS#8).
fn generate_cert() -> io::Result<(Vec<u8>, Vec<u8>)> {
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["yamusic-rs".to_string(), "localhost".to_string()])
            .map_err(|e| io::Error::other(format!("сертификат: {e}")))?;
    Ok((cert.der().to_vec(), signing_key.serialize_der()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let mut buf = [0u8; 8];
        getrandom::fill(&mut buf).unwrap();
        let name: String = buf.iter().map(|b| format!("{b:02x}")).collect();
        std::env::temp_dir().join(format!("yamusic-remote-{tag}-{name}"))
    }

    #[test]
    fn id_and_certificate_are_stable() {
        let dir = temp_dir("store");
        let first = Store::open(&dir).unwrap();
        let second = Store::open(&dir).unwrap();
        assert_eq!(first.id(), second.id());
        assert_eq!(first.cert(), second.cert());
        assert_eq!(first.key(), second.key());
        assert_eq!(first.fingerprint().len(), 64);
        assert!(!first.cert().is_empty() && !first.key().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn peers_roundtrip_and_removal() {
        let dir = temp_dir("peers");
        let store = Store::open(&dir).unwrap();
        let token = random_token().unwrap();
        let mut peers = Peers::default();
        peers.peers.push(Peer {
            id: "p1".into(),
            name: "Ноутбук".into(),
            os: "linux".into(),
            token_sha256: sha256_hex(token.as_bytes()),
            paired_at: now(),
            last_seen: now(),
        });
        store.save_peers(&peers).unwrap();
        let loaded = store.peers();
        assert!(loaded.by_token(&token).is_some());
        assert!(loaded.by_token("другой").is_none());
        let mut loaded = loaded;
        assert!(loaded.remove("p1"));
        assert!(!loaded.remove("p1"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn secrets_are_not_world_readable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("perm");
        let store = Store::open(&dir).unwrap();
        store.save_peers(&Peers::default()).unwrap();
        for name in ["server.key", "server.crt", "peers.json", "server_id"] {
            let mode = fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{name}: {mode:o}");
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
