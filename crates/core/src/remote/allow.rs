//! Белый список запросов, которые пульт может провести через сервер.
//!
//! Прокси не должен превращаться в «любой запрос с токеном»: разрешены только хосты Яндекса,
//! только https, только известные семейства путей. Мутации (`POST`/`PUT`/`DELETE`) — ещё уже.

use reqwest::Url;

/// Хосты, к которым сервер отпускает запросы пульта.
const HOSTS: &[&str] = &["api.music.yandex.net"];

/// Домены, которые встречаются в ответах API (например, ссылки на волну и картинки).
const DOMAINS: &[&str] = &["yandex.net", "yandex.ru"];

/// Чтение разрешено для этих семейств путей.
const READ: &[&str] = &[
    "/account/about",
    "/account/experiments",
    "/account/settings",
    "/account/status",
    "/albums",
    "/artists",
    "/chart",
    "/collection",
    "/labels",
    "/landing",
    "/landing-blocks",
    "/library",
    "/likes",
    "/non-music",
    "/personal",
    "/pins",
    "/plays",
    "/playlists",
    "/queues",
    "/rotor",
    "/search",
    "/tags",
    "/tracks",
    "/users",
    "/wave",
    "/wheel",
];

/// Запись разрешена только там, где живут действия плеера.
const WRITE: &[&str] = &[
    "/collection",
    "/likes",
    "/pins",
    "/plays",
    "/playlists",
    "/queues",
    "/rotor",
    "/users",
    "/wave",
    "/wheel",
];

/// Никогда, ни одним методом.
const DENY: &[&str] = &["/token", "/device", "/oauth", "/account/login", "/account/logout", "/account/delete"];

fn under(path: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|p| path == *p || path.starts_with(&format!("{p}/")))
}

fn host_ok(host: &str) -> bool {
    HOSTS.contains(&host) || DOMAINS.iter().any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

/// Проверяет запрос пульта. Возвращает причину отказа или `Ok(())`.
pub fn check(method: &str, url: &str) -> Result<(), String> {
    let parsed = Url::parse(url).map_err(|e| format!("адрес не разбирается: {e}"))?;
    if parsed.scheme() != "https" {
        return Err(format!("схема {} запрещена", parsed.scheme()));
    }
    let host = parsed.host_str().ok_or("в адресе нет хоста")?.to_ascii_lowercase();
    if !host_ok(&host) {
        return Err(format!("хост {host} не разрешён"));
    }
    let path = parsed.path();
    if under(path, DENY) {
        return Err(format!("путь {path} запрещён"));
    }
    match method.to_ascii_uppercase().as_str() {
        "GET" | "HEAD" => {
            if under(path, READ) {
                Ok(())
            } else {
                Err(format!("чтение {path} не разрешено"))
            }
        }
        "POST" | "PUT" | "DELETE" | "PATCH" => {
            if under(path, WRITE) {
                Ok(())
            } else {
                Err(format!("изменение {path} не разрешено"))
            }
        }
        other => Err(format!("метод {other} запрещён")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_of_known_families_pass() {
        for url in [
            "https://api.music.yandex.net/account/status",
            "https://api.music.yandex.net/tracks/123/full-info",
            "https://api.music.yandex.net/landing/block/chart",
            "https://api.music.yandex.net/rotor/station/user:onyourwave/tracks?settings2=true",
            "https://api.music.yandex.net/users/1/playlists",
        ] {
            let res = check("GET", url);
            assert!(res.is_ok(), "{url}: {res:?}");
        }
    }

    #[test]
    fn token_and_oauth_are_never_allowed() {
        for url in [
            "https://api.music.yandex.net/token",
            "https://oauth.yandex.ru/token",
            "https://api.music.yandex.net/device/code",
        ] {
            assert!(check("GET", url).is_err(), "{url}");
        }
    }

    #[test]
    fn plain_http_and_foreign_hosts_are_rejected() {
        assert!(check("GET", "http://api.music.yandex.net/account/status").is_err());
        assert!(check("GET", "https://example.com/account/status").is_err());
        assert!(check("GET", "https://api.music.yandex.net.evil.example/account/status").is_err());
    }

    #[test]
    fn account_settings_cannot_be_changed() {
        assert!(check("GET", "https://api.music.yandex.net/account/settings").is_ok());
        assert!(check("POST", "https://api.music.yandex.net/account/settings").is_err());
    }

    #[test]
    fn player_actions_can_write() {
        assert!(check("POST", "https://api.music.yandex.net/rotor/station/x/feedback").is_ok());
        assert!(check("POST", "https://api.music.yandex.net/users/1/likes/tracks/add-multiple").is_ok());
        assert!(check("PUT", "https://api.music.yandex.net/pins").is_ok());
        assert!(check("POST", "https://api.music.yandex.net/albums/1/with-tracks").is_err());
    }

    #[test]
    fn weird_methods_are_rejected() {
        assert!(check("TRACE", "https://api.music.yandex.net/account/status").is_err());
    }
}
