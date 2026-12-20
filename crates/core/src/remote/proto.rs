//! Сообщения протокола удалённого управления.
//!
//! Кадр — 4 байта длины (big-endian) и JSON. Внутри — [`Msg`]. Команды плеера
//! передаются как [`WireCmd`]: это `Cmd` без замыканий и без входа/выхода из аккаунта.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Duration;

use crate::api::Track;
use crate::player::{After, Cmd, Loudness, Repeat, Source, Status};

/// Версия протокола. Несовпадение — отказ на `hello`.
pub const PROTO_VER: u16 = 1;

/// Команда плеера, пригодная для передачи по сети.
///
/// Повторяет [`Cmd`] один в один, кроме трёх вариантов с замыканием: `LikeTrack`, `Dislike`
/// и `DislikeTrack` теряют колбэк, результат приходит в `ack`. `Login`, `Logout` и `Leave`
/// по сети не передаются: токен принадлежит серверу, а выход — локальное действие.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum WireCmd {
    PlayPause,
    /// Снять с паузы (если уже играет — ничего не делать).
    Resume,
    Next,
    Prev,
    Seek(f32),
    Volume(f32),
    Loudness(Loudness),
    LikeTrack(Track),
    Dislike,
    /// Дизлайк трека или снятие дизлайка; трек не пропускается.
    DislikeTrack(Track),
    Wave(Source),
    /// Заново начать «Мою волну» с настройками.
    TuneWave(Vec<String>),
    /// Играть треки по id: так веб-пульт запускает результаты поиска и плейлисты,
    /// не собирая структуру `Track` в браузере.
    PlayIds { ids: Vec<String>, title: String, start: usize },
    PlayList { source: Source, tracks: Vec<Track>, start: usize, after: After },
    Jump(usize),
    Repeat(Repeat),
    Shuffle(bool),
    Enqueue { tracks: Vec<Track>, next: bool },
    AllowExplicit(bool),
    Crossfade(Duration),
}

impl WireCmd {
    /// `Err("not_allowed")` — команда не имеет смысла на другом устройстве.
    pub fn from_cmd(cmd: Cmd) -> Result<Self, &'static str> {
        Ok(match cmd {
            Cmd::PlayPause => WireCmd::PlayPause,
            Cmd::Resume => WireCmd::Resume,
            Cmd::Next => WireCmd::Next,
            Cmd::Prev => WireCmd::Prev,
            Cmd::Seek(seconds) => WireCmd::Seek(seconds),
            Cmd::Volume(v) => WireCmd::Volume(v),
            Cmd::Loudness(l) => WireCmd::Loudness(l),
            Cmd::LikeTrack(track, _) => WireCmd::LikeTrack(track),
            Cmd::Dislike(_) => WireCmd::Dislike,
            Cmd::DislikeTrack(track, _) => WireCmd::DislikeTrack(track),
            Cmd::Wave(source) => WireCmd::Wave(source),
            Cmd::TuneWave(seeds) => WireCmd::TuneWave(seeds),
            Cmd::PlayList { source, tracks, start, after } => WireCmd::PlayList { source, tracks, start, after },
            Cmd::Jump(index) => WireCmd::Jump(index),
            Cmd::Repeat(repeat) => WireCmd::Repeat(repeat),
            Cmd::Shuffle(on) => WireCmd::Shuffle(on),
            Cmd::Enqueue { tracks, next } => WireCmd::Enqueue { tracks, next },
            Cmd::AllowExplicit(allow) => WireCmd::AllowExplicit(allow),
            Cmd::Crossfade(duration) => WireCmd::Crossfade(duration),
            Cmd::Login(_) | Cmd::Logout | Cmd::Leave(_) => return Err("not_allowed"),
        })
    }
}

impl WireCmd {
    /// Превращает команду в локальную. `PlayIds` разрешается на сервере и здесь не проходит.
    pub fn into_cmd(self) -> Result<Cmd, &'static str> {
        Ok(match self {
            WireCmd::PlayPause => Cmd::PlayPause,
            WireCmd::Resume => Cmd::Resume,
            WireCmd::Next => Cmd::Next,
            WireCmd::Prev => Cmd::Prev,
            WireCmd::Seek(seconds) => Cmd::Seek(seconds),
            WireCmd::Volume(v) => Cmd::Volume(v),
            WireCmd::Loudness(l) => Cmd::Loudness(l),
            WireCmd::LikeTrack(track) => Cmd::LikeTrack(track, None),
            WireCmd::Dislike => Cmd::Dislike(None),
            WireCmd::DislikeTrack(track) => Cmd::DislikeTrack(track, None),
            WireCmd::Wave(source) => Cmd::Wave(source),
            WireCmd::TuneWave(seeds) => Cmd::TuneWave(seeds),
            WireCmd::PlayList { source, tracks, start, after } => Cmd::PlayList { source, tracks, start, after },
            WireCmd::Jump(index) => Cmd::Jump(index),
            WireCmd::Repeat(repeat) => Cmd::Repeat(repeat),
            WireCmd::Shuffle(on) => Cmd::Shuffle(on),
            WireCmd::Enqueue { tracks, next } => Cmd::Enqueue { tracks, next },
            WireCmd::AllowExplicit(allow) => Cmd::AllowExplicit(allow),
            WireCmd::Crossfade(duration) => Cmd::Crossfade(duration),
            WireCmd::PlayIds { .. } => return Err("play_ids_resolved_on_server"),
        })
    }
}

/// Снимок состояния плеера сервера. Собирается из `Shared`; `Instant` заменён на текст ошибки.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WireState {
    /// Порядковый номер снимка: пульт отбрасывает опоздавшие.
    pub seq: u64,
    /// Монотонное время сервера в миллисекундах — для интерполяции позиции.
    pub mono_ms: u64,
    /// Состояние входа: logged_out / connecting / ready / failed.
    pub status: Status,
    pub track: Option<Track>,
    pub source: Source,
    pub upcoming: Vec<Track>,
    /// Номер очереди: `upcoming` шлётся, только если изменился.
    pub queue_seq: u64,
    pub position: f32,
    pub duration: f32,
    pub volume: f32,
    pub repeat: Repeat,
    pub shuffle: bool,
    pub playing: bool,
    pub loading: bool,
    pub liked: bool,
    pub disliked: bool,
    /// Трек продолжен с прошлого раза: плеер виден сразу, на паузе.
    pub resumed: bool,
    /// «MP3 320», «AAC».
    pub format: String,
    pub error: Option<String>,
    pub uid: String,
    pub login: String,
    pub has_plus: bool,
    /// Id играющего трека: с ним сверяется перемотка.
    pub trackid: String,
    /// Имя сервера для бейджа на пульте.
    pub server_name: String,
}

/// Эквалайзер сервера: ползунки на пульте меняют звук там, где он играет.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct EqState {
    pub on: bool,
    pub preamp: f32,
    pub gains: [f32; 10],
}

/// Конверт протокола. Поле `t` — тип сообщения.
///
/// Варианты заметно разного размера (`State` несёт трек и очередь, `Ping` — ничего), но это
/// сообщение на один кадр: лишняя косвенность только добавила бы аллокацию на каждую отправку.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Msg {
    Hello {
        ver: u16,
        id: String,
        name: String,
        os: String,
        token: Option<String>,
    },
    /// Первый ответ сервера: версия, имя и (если авторизован) хеш аккаунта.
    HelloOk {
        ver: u16,
        server_name: String,
        id: String,
        acc: Option<String>,
    },
    /// Токена нет или он не подошёл: открыто ли окно спаривания.
    Pair {
        open: bool,
        ttl_secs: u64,
    },
    PairReq {
        pin: String,
        name: String,
        os: String,
    },
    PairOk {
        token: String,
        server_name: String,
    },
    PairFail {
        reason: String,
        retry_in_secs: u64,
    },
    AuthOk {
        server_name: String,
    },
    Cmd {
        id: u64,
        cmd: WireCmd,
        /// Трек, который был на пульте в момент перемотки.
        trackid: Option<String>,
    },
    Ack {
        id: u64,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        err: Option<String>,
        /// Итоговое состояние лайка для `LikeTrack`/`DislikeTrack`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        liked: Option<bool>,
    },
    State {
        state: WireState,
    },
    /// Настройки эквалайзера с пульта.
    Eq {
        state: EqState,
    },
    Ping,
    Pong,
    /// Запрос к API Яндекса через сервер.
    Req {
        id: u64,
        method: String,
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        /// Тело в base64: JSON не умеет байты.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
    },
    Resp {
        id: u64,
        status: u16,
        /// Тело в base64, как пришло от Яндекса.
        body: String,
    },
    Err {
        /// Номер запроса или команды, если ошибка относится к ним.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        msg: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::ListKind;
    use std::time::Duration;

    /// Трек собирается из JSON: так тест не зависит от приватных полей `Track`
    /// (`playlist_slot`) и заодно проверяет `Deserialize`.
    fn track(id: &str) -> Track {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "album_id": "42",
            "title": "Трек",
            "version": "",
            "artists": "Исполнитель",
            "artist_list": [{
                "id": "7",
                "name": "Исполнитель",
                "cover": null,
                "cutout": null,
                "various": false,
                "decomposed": []
            }],
            "duration_ms": 179570u64,
            "cover": "https://avatars.yandex.net/x",
            "cutout": null,
            "explicit": false,
            "lyrics": true,
            "best": false,
            "color": [1, 2, 3],
            "album_title": "Альбом",
            "year": 2020,
            "position": 1,
            "batch_id": "batch",
            "mood": { "hue": 0.5, "energy": 0.5 },
            "kind": "music",
            "disk": null,
            "pub_date": null,
            "remember_position": false,
            "stream_progress": null
        }))
        .expect("трек из JSON")
    }

    /// Каждый вариант `Cmd` (кроме запрещённых) переживает JSON туда и обратно.
    #[test]
    fn wire_cmd_roundtrip() {
        let variants = vec![
            WireCmd::PlayPause,
            WireCmd::Resume,
            WireCmd::Next,
            WireCmd::Prev,
            WireCmd::Seek(12.5),
            WireCmd::Volume(0.4),
            WireCmd::Loudness(Loudness::Decibels),
            WireCmd::LikeTrack(track("1")),
            WireCmd::Dislike,
            WireCmd::DislikeTrack(track("2")),
            WireCmd::Wave(Source::Wave),
            WireCmd::Wave(Source::Seed { station: "artist:1".into(), header: "h".into(), title: "t".into() }),
            WireCmd::Wave(Source::List { kind: ListKind::Album, id: "3".into(), title: "a".into() }),
            WireCmd::TuneWave(vec!["setting1".into()]),
            WireCmd::PlayIds { ids: vec!["1".into(), "2".into()], title: "Поиск".into(), start: 1 },
            WireCmd::PlayList {
                source: Source::List { kind: ListKind::Playlist, id: "u:k".into(), title: "p".into() },
                tracks: vec![track("3"), track("4")],
                start: 1,
                after: After::Loop,
            },
            WireCmd::PlayList {
                source: Source::Wave,
                tracks: vec![],
                start: 0,
                after: After::Wave(Source::Wave),
            },
            WireCmd::Jump(3),
            WireCmd::Repeat(Repeat::One),
            WireCmd::Shuffle(true),
            WireCmd::Enqueue { tracks: vec![track("5")], next: true },
            WireCmd::AllowExplicit(false),
            WireCmd::Crossfade(Duration::from_secs(6)),
        ];
        for cmd in variants {
            let json = serde_json::to_string(&cmd).unwrap();
            let back: WireCmd = serde_json::from_str(&json).unwrap();
            assert_eq!(serde_json::to_value(&cmd).unwrap(), serde_json::to_value(&back).unwrap(), "{json}");
        }
    }

    /// Вход, выход и закрытие приложения по сети не передаются.
    #[test]
    fn local_only_commands_are_rejected() {
        assert_eq!(WireCmd::from_cmd(Cmd::Login("t".into())).unwrap_err(), "not_allowed");
        assert_eq!(WireCmd::from_cmd(Cmd::Logout).unwrap_err(), "not_allowed");
        let (tx, _rx) = std::sync::mpsc::channel();
        assert_eq!(WireCmd::from_cmd(Cmd::Leave(tx)).unwrap_err(), "not_allowed");
    }

    /// Колбэк лайка не попадает на провод, но сам трек — попадает.
    #[test]
    fn like_keeps_track_without_callback() {
        let cmd = Cmd::LikeTrack(track("9"), Some(Box::new(|_, _, _| {})));
        let wire = WireCmd::from_cmd(cmd).unwrap();
        let json = serde_json::to_string(&wire).unwrap();
        assert!(json.contains("\"9\""));
        assert!(!json.contains("callback"));
    }

    /// Конверт сообщения: тег `t` и поле `state`.
    #[test]
    fn state_message_shape() {
        let msg = Msg::State { state: WireState { seq: 7, volume: 0.6, ..Default::default() } };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"t\":\"state\""), "{json}");
        let back: Msg = serde_json::from_str(&json).unwrap();
        match back {
            Msg::State { state } => assert_eq!(state.seq, 7),
            _ => panic!("не state"),
        }
    }
}
