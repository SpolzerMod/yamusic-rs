//! Замена треков версиями без цензуры — порт FckCensor из PulseSync.
//!
//! Берём только готовые замены аудио из FckCensorData: `list_v2.json` → `tracksStorages`.
//! Для трека из списка вместо ссылки Яндекс Музыки играет файл с GitHub. Остальные
//! возможности аддона (подмена исполнителей, обложек, возврат удалённых треков) не нужны.

use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::Duration;

/// Список замен, который ведёт автор FckCensor.
const LIST_URL: &str = "https://raw.githubusercontent.com/Hazzz895/FckCensorData/refs/heads/main/list_v2.json";
/// Копия списка: без сети замены работают с прошлого запуска.
const CACHE: &str = "fckcensor-list.json";
const UA: &str = concat!("yamusic-rs/", env!("CARGO_PKG_VERSION"));

static ENABLED: AtomicBool = AtomicBool::new(true);
static REPLACEMENTS: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();

fn map() -> &'static RwLock<HashMap<String, String>> {
    REPLACEMENTS.get_or_init(Default::default)
}

/// Включена ли замена в настройках.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// Ссылка на версию трека без цензуры. `None` — замены нет или она выключена.
pub fn replacement(track_id: &str) -> Option<String> {
    if !ENABLED.load(Ordering::Relaxed) {
        return None;
    }
    map().read().ok()?.get(track_id).cloned()
}

/// Есть ли для трека замена в списке. Не зависит от настройки: по ней UI решает, рисовать ли
/// значок, а саму настройку проверяет отдельно.
pub fn has_replacement(track_id: &str) -> bool {
    map().read().is_ok_and(|m| m.contains_key(track_id))
}

/// Загрузить копию списка и обновить её с GitHub в фоне. Вызывается при запуске.
pub fn start(enabled: bool) {
    set_enabled(enabled);
    if let Ok(text) = std::fs::read_to_string(cache_path()) {
        match parse_list(&text) {
            Ok(list) if !list.is_empty() => store(list),
            Ok(_) => {}
            Err(e) => crate::config::log(format!("FckCensorData, копия списка: {e}")),
        }
    }
    refresh();
}

/// Обновить список замен в фоне.
pub fn refresh() {
    std::thread::spawn(|| match fetch_list() {
        Ok(text) => match parse_list(&text) {
            Ok(list) if !list.is_empty() => {
                crate::config::log(format!("FckCensorData: замен треков — {}", list.len()));
                store(list);
                if let Err(e) = save_cache(&text) {
                    crate::config::log(format!("FckCensorData, копия списка: {e}"));
                }
            }
            Ok(_) => crate::config::log("FckCensorData: список замен пуст"),
            Err(e) => crate::config::log(format!("FckCensorData: {e}")),
        },
        Err(e) => crate::config::log(format!("FckCensorData: {e}")),
    });
}

fn store(list: HashMap<String, String>) {
    if let Ok(mut current) = map().write() {
        *current = list;
    }
}

fn cache_path() -> PathBuf {
    crate::config::dir().join(CACHE)
}

fn save_cache(text: &str) -> std::io::Result<()> {
    let dir = crate::config::dir();
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join(CACHE), text)
}

fn fetch_list() -> Result<String, String> {
    let http = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(10))
        .user_agent(UA)
        .build()
        .map_err(|e| crate::config::chain(&e))?;
    let resp = http.get(LIST_URL).send().map_err(|e| crate::config::chain(&e))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    resp.text().map_err(|e| crate::config::chain(&e))
}

/// `list_v2.json` → id трека → прямая ссылка на файл.
///
/// Как в FckCensor: первый источник в массиве побеждает (аддон кладёт новые хранилища в
/// начало списка, они обрабатываются первыми); внутри `tracksStorages` сначала
/// проверяется карта `tracks` (число или строка без схемы — id файла в `urlTemplate`,
/// строка со схемой — готовый адрес), затем `trackIds`. Адреса без схемы получают `https://`.
fn parse_list(text: &str) -> Result<HashMap<String, String>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("JSON: {e}"))?;
    let sources = v.get("sources").and_then(Value::as_array).ok_or("нет sources")?;
    let mut out = HashMap::new();
    for source in sources {
        let Some(storages) = source.get("tracksStorages").and_then(Value::as_array) else { continue };
        for storage in storages {
            let template = storage.get("urlTemplate").and_then(Value::as_str);
            if let Some(tracks) = storage.get("tracks").and_then(Value::as_object) {
                for (id, value) in tracks {
                    if let Some(url) = stored_url(value, template) {
                        out.entry(id.clone()).or_insert_with(|| direct(&url));
                    }
                }
            }
            let (Some(ids), Some(template)) = (storage.get("trackIds").and_then(Value::as_array), template) else {
                continue;
            };
            for value in ids {
                let id = match value {
                    Value::Number(n) => n.as_u64(),
                    Value::String(s) => s.parse().ok(),
                    Value::Object(o) => o.get("id").and_then(|x| match x {
                        Value::Number(n) => n.as_u64(),
                        Value::String(s) => s.parse().ok(),
                        _ => None,
                    }),
                    _ => None,
                };
                if let Some(id) = id {
                    let url = template.replace("%%", &id.to_string());
                    out.entry(id.to_string()).or_insert_with(|| direct(&url));
                }
            }
        }
    }
    Ok(out)
}

/// Значение из `tracks`: аддон подставляет число или путь без схемы в `urlTemplate`,
/// а готовый адрес со схемой оставляет как есть.
fn stored_url(value: &Value, template: Option<&str>) -> Option<String> {
    match value {
        Value::Number(n) => template.map(|t| t.replace("%%", &n.to_string())),
        Value::String(s) if s.contains("://") => Some(s.clone()),
        Value::String(s) => Some(match template {
            Some(t) => t.replace("%%", s),
            None => s.clone(),
        }),
        Value::Object(o) => stored_url(o.get("url")?, template),
        _ => None,
    }
}

/// FckCensor добавляет `https://`, если схема не указана.
fn direct(url: &str) -> String {
    if url.contains("://") {
        url.trim().to_string()
    } else {
        format!("https://{}", url.trim())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_numbers_strings_and_track_ids() {
        let text = r#"{
            "sources": [{
                "tracksStorages": [{
                    "urlTemplate": "raw.githubusercontent.com/Hazzz895/FckCensorData/refs/heads/main/tracks/%%",
                    "trackIds": [111, {"id": 222, "durationMs": 1000}],
                    "tracks": {"333": 444, "555": "example.com/track.mp3"}
                }]
            }]
        }"#;
        let list = parse_list(text).unwrap();
        assert_eq!(list["111"], "https://raw.githubusercontent.com/Hazzz895/FckCensorData/refs/heads/main/tracks/111");
        assert_eq!(list["222"], "https://raw.githubusercontent.com/Hazzz895/FckCensorData/refs/heads/main/tracks/222");
        assert_eq!(list["333"], "https://raw.githubusercontent.com/Hazzz895/FckCensorData/refs/heads/main/tracks/444");
        // Строка без схемы подставляется в urlTemplate, как число
        assert_eq!(list["555"], "https://raw.githubusercontent.com/Hazzz895/FckCensorData/refs/heads/main/tracks/example.com/track.mp3");
        assert!(!list.contains_key("444"));
    }

    #[test]
    fn first_source_wins_and_map_beats_ids() {
        let text = r#"{
            "sources": [
                {"tracksStorages": [{"urlTemplate": "first.example/%%", "trackIds": [7], "tracks": {"7": 9}}]},
                {"tracksStorages": [{"urlTemplate": "second.example/%%", "trackIds": [7, 8]}]}
            ]
        }"#;
        let list = parse_list(text).unwrap();
        // Первый источник в массиве побеждает (обрабатывается первым, or_insert не перезаписывает)
        assert_eq!(list["7"], "https://first.example/9");
        assert_eq!(list["8"], "https://second.example/8");
    }

    #[test]
    fn direct_url_keeps_scheme() {
        assert_eq!(direct("https://example.com/a"), "https://example.com/a");
        assert_eq!(direct("http://example.com/a"), "http://example.com/a");
        assert_eq!(direct("example.com/a"), "https://example.com/a");
    }
}
