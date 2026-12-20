//! Обнаружение в локальной сети: mDNS `_yamusic-rs._tcp.local`.
//!
//! В TXT нет ничего производного от uid: только имя, версия, порт, ОС и флаг открытого
//! окна спаривания. Хеш аккаунта сервер отдаёт уже внутри TLS в ответе на `hello`.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use mdns_sd::{ResolvedService, ServiceDaemon, ServiceEvent, ServiceInfo};

use super::addr::is_local;

/// Тип сервиса в mDNS.
pub const SERVICE: &str = "_yamusic-rs._tcp.local.";
const PROTO: u16 = 1;

/// Разрешение имён: `(id, имя, адрес, порт, ос, открыт ли PIN, полное имя записи)`.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub id: String,
    pub name: String,
    pub addr: String,
    pub port: u16,
    pub os: String,
    pub pin: bool,
    pub fullname: String,
}

/// Публикация сервера в сети.
pub struct Advert {
    daemon: ServiceDaemon,
    info: ServiceInfo,
}

impl Advert {
    /// Начинает публикацию. `None` — mDNS недоступен (нет сети, порт занят).
    pub fn start(name: &str, id: &str, os: &str, port: u16, pin: bool) -> Option<Advert> {
        let daemon = ServiceDaemon::new().ok()?;
        let info = service_info(name, id, os, port, pin)?;
        if daemon.register(info.clone()).is_err() {
            let _ = daemon.shutdown();
            return None;
        }
        Some(Advert { daemon, info })
    }

    /// Открылось или закрылось окно спаривания: переобъявляем запись.
    pub fn set_pin(&mut self, pin: bool) {
        let current = self.info.get_property_val_str("pin") == Some("1");
        if current == pin {
            return;
        }
        let name = self.info.get_property_val_str("name").unwrap_or_default().to_string();
        let id = self.info.get_property_val_str("id").unwrap_or_default().to_string();
        let os = self.info.get_property_val_str("os").unwrap_or_default().to_string();
        if let Some(info) = service_info(&name, &id, &os, self.info.get_port(), pin) {
            let _ = self.daemon.register(info.clone());
            self.info = info;
        }
    }

    pub fn stop(self) {
        let _ = self.daemon.unregister(self.info.get_fullname());
        let _ = self.daemon.shutdown();
    }
}

fn service_info(name: &str, id: &str, os: &str, port: u16, pin: bool) -> Option<ServiceInfo> {
    let hostname = std::env::var("HOSTNAME").unwrap_or_else(|_| "yamusic-rs".into());
    let host = format!("{}-{}.local.", sanitize(&hostname), &id[..id.len().min(6)]);
    let props = [
        ("id".to_string(), id.to_string()),
        ("name".to_string(), name.to_string()),
        ("ver".to_string(), PROTO.to_string()),
        ("os".to_string(), os.to_string()),
        ("pin".to_string(), if pin { "1" } else { "0" }.to_string()),
    ];
    ServiceInfo::new(SERVICE, &instance(name, id), &host, "0.0.0.0", port, &props[..])
        .ok()
        .map(|info| info.enable_addr_auto())
        .map(|mut info| {
            info.set_requires_probe(false);
            info
        })
}

/// Имя экземпляра: человеческое имя и короткий id, чтобы различать два одинаковых хоста.
fn instance(name: &str, id: &str) -> String {
    let short = &id[..id.len().min(6)];
    format!("{name} ({short})")
}

fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c.to_ascii_lowercase() } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

/// Ищет серверы `timeout` и возвращает найденные, по одному на `id`.
pub fn discover(timeout: Duration) -> Vec<Found> {
    let Ok(daemon) = ServiceDaemon::new() else { return Vec::new() };
    let Ok(rx) = daemon.browse(SERVICE) else {
        let _ = daemon.shutdown();
        return Vec::new();
    };
    let deadline = Instant::now() + timeout;
    let mut found: HashMap<String, Found> = HashMap::new();
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                if let Some(item) = parse(&info) {
                    found.insert(item.id.clone(), item);
                }
            }
            Ok(ServiceEvent::ServiceRemoved(_, fullname)) => {
                found.retain(|_, item| item.fullname != fullname);
            }
            Ok(_) => {}
            Err(_) => {}
        }
    }
    let _ = daemon.stop_browse(SERVICE);
    let _ = daemon.shutdown();
    found.into_values().collect()
}

fn parse(info: &ResolvedService) -> Option<Found> {
    let id = info.get_property_val_str("id")?.to_string();
    let name = info.get_property_val_str("name").unwrap_or("Яндекс Музыка RS").to_string();
    let os = info.get_property_val_str("os").unwrap_or_default().to_string();
    let port = info.get_port();
    if port == 0 {
        return None;
    }
    let addr = pick_address(info, port)?;
    Some(Found {
        id,
        name,
        addr,
        port,
        os,
        pin: info.get_property_val_str("pin") == Some("1"),
        fullname: info.get_fullname().to_string(),
    })
}

/// Берём локальный IPv4, иначе любой IPv4. IPv6 в локальной сети почти не встречается.
fn pick_address(info: &ResolvedService, port: u16) -> Option<String> {
    let v4 = info.get_addresses_v4();
    let ip = v4
        .iter()
        .find(|ip| is_local(IpAddr::V4(**ip)))
        .or_else(|| v4.iter().next())?;
    Some(SocketAddr::new(IpAddr::V4(*ip), port).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instances_differ_by_short_id() {
        assert_eq!(instance("Дом", "0123456789abcdef"), "Дом (012345)");
        assert_ne!(instance("Дом", "aaaaaa"), instance("Дом", "bbbbbb"));
    }

    /// Живой mDNS: в контейнере multicast может быть выключен, поэтому тест необязательный.
    #[test]
    #[ignore]
    fn advert_is_discovered_on_this_host() {
        let Some(advert) = Advert::start("Тест", "0011223344556677", "linux", 47832, true) else {
            return;
        };
        std::thread::sleep(Duration::from_millis(300));
        let found = discover(Duration::from_secs(2));
        advert.stop();
        assert!(found.iter().any(|f| f.id == "0011223344556677"), "{found:?}");
    }

    #[test]
    fn host_is_safe_for_dns() {
        assert_eq!(sanitize("My PC (home)"), "my-pc--home");
    }
}
