//! Форматирование метаданных BetterInfo для плейлистов, альбомов и артистов.

use chrono::Datelike;
use yamusic_core::api::ArtistFull;
use yamusic_core::fmt::{date_ru, group_digits, plural, tracks_word};

/// Дата, которая может быть только годом (`initDate: "1996"`).
pub(super) fn year_or_date_ru(s: &str) -> String {
    let s = s.trim();
    if s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit()) {
        s.to_string()
    } else {
        date_ru(s)
    }
}

/// Дата добавления трека в плейлист как `q(addedAt, true)` BetterInfo: «сегодня в 12:34»,
/// «вчера в 12:34», а для старых дат этого года — «1 декабря 12:34».
pub(super) fn added_ru(dt: chrono::DateTime<chrono::Local>) -> String {
    let now = chrono::Local::now();
    let day = dt.date_naive();
    let today = now.date_naive();
    let date = date_ru(&day.format("%Y-%m-%d").to_string());
    let time = dt.format("%H:%M").to_string();
    if day == today {
        format!("сегодня в {time}")
    } else if day == today - chrono::Duration::days(1) {
        format!("вчера в {time}")
    } else if day.year() == now.year() {
        format!("{date} {time}")
    } else {
        date
    }
}

/// «1 час 5 минут 23 секунды» — как `Intl.NumberFormat` с юнитами в BetterInfo.
pub(super) fn duration_ru(ms: u64) -> String {
    let t = ms / 1000;
    let (h, m, s) = (t / 3600, t % 3600 / 60, t % 60);
    let mut parts = Vec::new();
    if h > 0 {
        parts.push(plural(h, "час", "часа", "часов"));
    }
    if m > 0 {
        parts.push(plural(m, "минута", "минуты", "минут"));
    }
    if s > 0 {
        parts.push(plural(s, "секунда", "секунды", "секунд"));
    }
    parts.join(" ")
}

/// «16 треков (1 час 2 минуты 35 секунд)» — `trackCount` и `durationMs` BetterInfo.
pub(super) fn track_summary(count: u64, ms: u64) -> String {
    if count == 0 {
        return String::new();
    }
    let d = duration_ru(ms);
    if d.is_empty() {
        tracks_word(count)
    } else {
        format!("{} ({d})", tracks_word(count))
    }
}

/// Жанры BetterInfo: точные названия и составные вроде `rusrap` / `foreignpop`.
fn genre_base(g: &str) -> Option<(&'static str, bool)> {
    Some(match g {
        "rap" => ("Рэп", false),
        "rock" => ("Рок", false),
        "electronics" => ("Электроника", true),
        "pop" => ("Поп", false),
        "kpop" => ("K-Поп", false),
        "hyperpopgenre" => ("Гиперпоп", false),
        "indie" => ("Инди", false),
        "alternative" => ("Альтернатив", false),
        "edmgenre" => ("EDM", false),
        "dance" => ("Танцевальная музыка", true),
        "rnb" => ("R&B (Ритм-н-блюз)", false),
        "techno" => ("Техно", false),
        "disco" => ("Диско", false),
        "house" => ("Хаус", false),
        "breakbeatgenre" => ("Брейкбит", false),
        "funk" => ("Фанк", false),
        "dub" => ("Даб", false),
        "dnb" => ("D&B (Драм-н-бейс)", false),
        "soundtrack" => ("Саундтрек", false),
        "films" => ("Музыка к фильму", true),
        "tvseries" => ("Музыка к сериалу", true),
        "punk" => ("Панк", false),
        "industrial" => ("Индастриал", false),
        "triphopgenre" => ("Трипхоп", false),
        "newwave" => ("Новая волна", true),
        "bassgenre" => ("Басс", false),
        "soul" => ("Соул", false),
        "stonerrock" => ("Стоунер-рок", false),
        "animated" => ("Анимация", true),
        "children" => ("Музыка для детей", true),
        "metal" => ("Метал", false),
        "numetal" => ("Ню-метал", false),
        "holiday" => ("Праздничная музыка", true),
        "phonkgenre" => ("Фонк", false),
        "folk" => ("Фолк", false),
        _ => return None,
    })
}

pub(super) fn genre_ru(g: &str) -> String {
    if let Some((label, _)) = genre_base(g) {
        return label.to_string();
    }
    for (prefix, m, w) in [
        ("rus", "Русский", "Русская"),
        ("local-", "Местный", "Местная"),
        ("foreign", "Иностранный", "Иностранная"),
        ("classic", "Классический", "Классическая"),
        ("latin", "Латинский", "Латинская"),
        ("african", "Африканский", "Африканская"),
    ] {
        if let Some(rest) = g.strip_prefix(prefix) {
            if let Some((label, fem)) = genre_base(rest) {
                return format!("{} {label}", if fem { w } else { m });
            }
        }
    }
    g.to_string()
}

/// Лайки у кнопки артиста: API отдаёт счётчик без лайка пользователя, а BetterInfo
/// прибавляет единицу, пока кнопка нажата.
pub(super) fn artist_likes(a: &ArtistFull, liked: bool) -> String {
    a.likes
        .filter(|l| *l > 0)
        .map(|l| group_digits(l + u64::from(liked)))
        .unwrap_or_default()
}

/// Значок «Новый релиз» BetterInfo: 30 дней, у свежих (`recent`) — 90.
pub(super) fn new_release(iso: &str, recent: bool) -> bool {
    let limit = chrono::Duration::days(if recent { 90 } else { 30 });
    let now = chrono::Local::now();
    match chrono::DateTime::parse_from_rfc3339(iso) {
        Ok(d) => {
            let age = now - d.with_timezone(&chrono::Local);
            age >= chrono::Duration::zero() && age < limit
        }
        Err(_) => {
            let Some(day) = yamusic_core::api::local_day(iso) else { return false };
            let days = (now.date_naive() - day).num_days();
            days >= 0 && chrono::Duration::days(days) < limit
        }
    }
}

/// «Дата рождения: 20 августа 1996 🎂» и остальные факты BetterInfo через « • ».
pub(super) fn artist_facts(a: &ArtistFull) -> String {
    let mut parts = Vec::new();
    if let Some(n) = a.album_count.filter(|n| *n > 0) {
        parts.push(plural(n, "альбом", "альбома", "альбомов"));
    }
    if let Some(n) = a.track_count.filter(|n| *n > 0) {
        parts.push(tracks_word(n));
    }
    let birth = year_or_date_ru(&a.birth_date);
    if !birth.is_empty() {
        let cake = match chrono::NaiveDate::parse_from_str(a.birth_date.get(..10).unwrap_or(""), "%Y-%m-%d") {
            Ok(d) if d.month() == chrono::Local::now().month() && d.day() == chrono::Local::now().day() => " 🎂",
            _ => "",
        };
        parts.push(format!("Дата рождения: {birth}{cake}"));
    }
    let end = year_or_date_ru(&a.end_date);
    // BetterInfo не показывает дату кончины у 36791: у него она ошибочная.
    if !end.is_empty() && a.id != "36791" {
        parts.push(format!("Дата кончины: {end}"));
    }
    let names: Vec<&str> = a.full_names.iter().map(String::as_str).filter(|n| !n.is_empty()).collect();
    if !names.is_empty() {
        parts.push(format!("AKA: {}", names.join(", ")));
    }
    let genres: Vec<String> = a.genres.iter().map(|g| genre_ru(g)).filter(|g| !g.is_empty()).collect();
    if !genres.is_empty() {
        parts.push(genres.join(", "));
    }
    let countries: Vec<&str> = a.countries.iter().map(String::as_str).filter(|c| !c.is_empty()).collect();
    if !countries.is_empty() {
        parts.push(countries.join(", "));
    }
    parts.join(" • ")
}

#[cfg(test)]
#[test]
fn betterinfo_formats_match_the_plugin() {
    assert_eq!(duration_ru(3_923_670), "1 час 5 минут 23 секунды");
    assert_eq!(track_summary(20, 3_923_670), "20 треков (1 час 5 минут 23 секунды)");
    assert_eq!(track_summary(0, 1000), "");
    assert_eq!(genre_ru("numetal"), "Ню-метал");
    assert_eq!(genre_ru("rusrap"), "Русский Рэп");
    assert_eq!(genre_ru("foreignpop"), "Иностранный Поп");
    assert_eq!(genre_ru("local-alternative"), "Местный Альтернатив");
    assert_eq!(genre_ru("unknown"), "unknown");
    assert_eq!(year_or_date_ru("1996"), "1996");
    assert_eq!(year_or_date_ru("1996-08-20"), date_ru("1996-08-20"));
}
