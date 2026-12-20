//! Секция `[remote]` в config.json.

use serde::{Deserialize, Serialize};

/// Удалённое управление: режим работы, порт, последний сервер.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct RemoteConfig {
    /// Сервер слушает порт и принимает пульты. По умолчанию выключен.
    pub enabled: bool,
    /// Публиковаться в mDNS. Действует только при `enabled`.
    pub discoverable: bool,
    /// `local` — обычная работа, `last` — при старте пробовать `last_server`.
    pub mode: String,
    /// `"<server_id>@host:port"` последнего сервера.
    pub last_server: String,
    /// Сколько секунд действует PIN спаривания.
    pub pin_ttl_secs: u64,
    /// Порт сервера. Ноль — выбрать свободный при запуске.
    pub port: u16,
    /// Веб-пульт в браузере: HTTPS и WebSocket на отдельном порту.
    pub web: bool,
    /// Порт веб-пульта.
    pub web_port: u16,
    /// Веб-пульт по TLS. `false` — открытый HTTP в доверенной сети.
    pub web_tls: bool,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        RemoteConfig {
            enabled: false,
            discoverable: true,
            mode: "local".into(),
            last_server: String::new(),
            pin_ttl_secs: 60,
            port: crate::remote::DEFAULT_PORT,
            web: false,
            web_port: crate::remote::DEFAULT_WEB_PORT,
            web_tls: true,
        }
    }
}

impl RemoteConfig {
    /// Пытаться ли подключиться к последнему серверу при запуске.
    pub fn connect_on_start(&self) -> bool {
        self.mode == "last" && !self.last_server.trim().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_safe() {
        let c = RemoteConfig::default();
        assert!(!c.enabled, "слушающий порт по умолчанию не поднимаем");
        assert!(!c.web, "веб-пульт по умолчанию выключен");
        assert!(c.web_tls, "веб по умолчанию только через TLS");
        assert_eq!(c.mode, "local");
        assert!(!c.connect_on_start());
    }

    #[test]
    fn old_config_without_section_still_parses() {
        let c: RemoteConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(c, RemoteConfig::default());
        let c: RemoteConfig = serde_json::from_str(r#"{"mode":"last","last_server":"ab@1.2.3.4:1"}"#).unwrap();
        assert!(c.connect_on_start());
    }
}
