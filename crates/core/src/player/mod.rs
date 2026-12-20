//! Движок воспроизведения: очередь, сессия волны, предзагрузка и аудиопоток.

mod engine;
mod queue;
pub mod trailer;
mod wave_session;

use crate::api::{Account, Batch, Res, Track, WAVE};
use crate::audio::decode::Decoded;
use crate::audio::eq::EqParams;
use crate::audio::stream::Buf;
use crate::remote::proto::{EqState, WireCmd};
use crate::remote::session::Session;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use engine::Engine;
use wave_session::Resume;

#[derive(Clone, PartialEq, Default, Debug, Serialize, Deserialize)]
pub enum Status {
    #[default]
    LoggedOut,
    Connecting,
    Ready,
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum ListKind {
    Playlist,
    Album,
    Artist,
    Likes,
    Tracks,
}

/// Что сейчас играет.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum Source {
    #[default]
    Wave,
    /// Волна по станции: `artist:ID`, `track:ID`, `album:ID`, `playlist:UID_KIND`.
    Seed { station: String, header: String, title: String },
    List { kind: ListKind, id: String, title: String },
}

impl Source {
    pub fn station(&self) -> Option<&str> {
        match self {
            Source::Wave => Some(WAVE),
            Source::Seed { station, .. } => Some(station),
            Source::List { .. } => None,
        }
    }
}

/// Что играть, когда список закончится.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum After {
    Loop,
    Wave(Source),
}

#[derive(Clone, Copy, PartialEq, Default, Debug, Serialize, Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Clone, Default)]
pub struct Shared {
    pub status: Status,
    pub uid: String,
    pub login: String,
    pub has_plus: bool,
    pub track: Option<Track>,
    pub source: Source,
    pub upcoming: Vec<Track>,
    pub playing: bool,
    /// Пауза по воле слушателя, а не ожидание следующего трека.
    pub paused: bool,
    pub likes_revision: i32,
    /// Текущий трек в «Не нравится».
    pub disliked: bool,
    pub loading: bool,
    pub position: f32,
    pub(super) track_generation: u64,
    pub(super) seek_request: u64,
    pub duration: f32,
    pub volume: f32,
    pub repeat: Repeat,
    pub shuffle: bool,
    pub error: Option<(String, Instant)>,
    /// Трек продолжен с того места, где его оставили в прошлый раз: плеер виден сразу, на паузе.
    pub resumed: bool,
    /// Формат играющего файла: «MP3 320», «AAC».
    pub format: String,
    /// Сколько прослушиваний принял сервер: по нему обновляется история.
    pub plays_sent: u64,
}

/// Как положение ползунка громкости переводится в усиление.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Loudness {
    Square,
    /// 50 дБ на всю шкалу: каждый шаг ползунка на слух одинаковый (#44).
    Decibels,
}

pub enum Cmd {
    Login(String),
    Logout,
    PlayPause,
    /// Снять с паузы (если уже играет — ничего не делать).
    Resume,
    Next,
    Prev,
    Seek(f32),
    Volume(f32),
    Loudness(Loudness),
    LikeTrack(Track, Option<LikeCompleted>),
    Dislike(Option<LikeCompleted>),
    /// Дизлайк трека из меню или снять его, если уже стоит; трек не пропускается.
    DislikeTrack(Track, Option<LikeCompleted>),
    Wave(Source),
    /// Заново начать «Мою волну» с настройками (seeds `setting…`).
    TuneWave(Vec<String>),
    PlayList { source: Source, tracks: Vec<Track>, start: usize, after: After },
    /// Перейти к треку из очереди (индекс в `upcoming`).
    Jump(usize),
    Repeat(Repeat),
    Shuffle(bool),
    /// «Играть следующим» (`next`) или «Добавить в конец очереди».
    Enqueue { tracks: Vec<Track>, next: bool },
    /// Переключатель «Треки 18+».
    AllowExplicit(bool),
    /// Сколько треки перетекают друг в друга; ноль — без кроссфейда.
    Crossfade(Duration),
    /// Приложение закрывается: записать в Ynison, где остановились, и ответить.
    Leave(Sender<()>),
}

#[derive(Clone, PartialEq, Eq)]
struct PrefetchKey {
    id: String,
    quality: u8,
}

impl PrefetchKey {
    fn current(id: &str) -> Self {
        Self { id: id.to_owned(), quality: crate::api::QUALITY.load(std::sync::atomic::Ordering::Relaxed) }
    }

    fn matches(&self, id: &str) -> bool {
        self.id == id && self.quality == crate::api::QUALITY.load(std::sync::atomic::Ordering::Relaxed)
    }
}

type Audio = (Arc<Buf>, Decoded, String);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reaction {
    Like,
    Dislike,
}

impl Reaction {
    fn applied(self, saved: Option<Self>, remove: bool) -> Option<Self> {
        if remove { saved.filter(|old| *old != self) } else { Some(self) }
    }
}

enum Msg {
    Cmd(Cmd),
    Seek { seconds: f32, track_generation: u64, request: u64 },
    Account(Res<Account>),
    Likes(String, Res<Vec<String>>),
    Dislikes(String, Res<Vec<String>>),
    ReactionFinished { uid: String, id: String, seq: u64, kind: Reaction, remove: bool, result: Res<()> },
    Batch { res: Res<Batch>, replace: bool, gen: u64 },
    Audio { gen: u64, res: Res<Audio> },
    Prefetch { request: u64, key: PrefetchKey, res: Res<Audio> },
    Resume(Res<Option<Resume>>),
    PlaySent,
}

type Notify = Arc<dyn Fn() + Send + Sync>;
pub type LikeCompleted = Box<dyn FnOnce(&Track, bool, &Res<()>) + Send>;
type Job = Box<dyn FnOnce() + Send>;
pub type Likes = Arc<Mutex<HashSet<String>>>;

#[derive(Clone)]
pub struct Player {
    tx: Sender<Msg>,
    shared: Arc<Mutex<Shared>>,
    likes: Likes,
    dislikes: Likes,
    pub eq: Arc<EqParams>,
    /// Пульт: команды и состояние идут через сервер. Переключатель, чтобы подключаться
    /// к серверу без перезапуска приложения.
    remote: Arc<Mutex<Option<Arc<Session>>>>,
}

impl Player {
    pub fn spawn(notify: Notify) -> Player {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Shared { volume: 0.6, ..Default::default() }));
        let likes: Likes = Default::default();
        let eq: Arc<EqParams> = Default::default();
        let dislikes: Likes = Default::default();
        let p = Player { tx: tx.clone(), shared: shared.clone(), likes: likes.clone(), dislikes: dislikes.clone(), eq: eq.clone(), remote: Default::default() };
        thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                let mut engine = Engine::new(tx, shared, likes, notify, eq);
                engine.dislikes = dislikes;
                engine.run(rx)
            })
            .expect("audio thread");
        p
    }

    /// Пульт: тот же интерфейс, но команды уходят на сервер и своего аудио-движка нет.
    pub fn remote(session: Arc<Session>, api: crate::api::Api) -> Player {
        let shared = session.shared();
        let likes: Likes = Default::default();
        let dislikes: Likes = Default::default();
        let eq: Arc<EqParams> = Default::default();
        let (tx, _rx) = mpsc::channel();
        let p = Player { tx, shared: shared.clone(), likes: likes.clone(), dislikes: dislikes.clone(), eq, remote: Default::default() };
        p.attach_remote(session, api);
        p
    }

    /// Включить режим пульта у уже живущего плеера: локальный звук ставится на паузу,
    /// команды и состояние начинают ходить через сервер.
    pub fn attach_remote(&self, session: Arc<Session>, api: crate::api::Api) {
        // Своё воспроизведение — на паузу, но не «переключить»: если уже стоит, не запускаем.
        if self.shared.lock().unwrap_or_else(|e| e.into_inner()).playing {
            self.send_local(Cmd::PlayPause);
        }
        let mirror = session.shared();
        *self.remote.lock().unwrap_or_else(|e| e.into_inner()) = Some(session);
        let shared = mirror;
        let likes = self.likes.clone();
        let dislikes = self.dislikes.clone();
        thread::Builder::new()
            .name("remote-likes".into())
            .spawn(move || {
                let mut uid = String::new();
                for _ in 0..50 {
                    uid = shared.lock().unwrap_or_else(|e| e.into_inner()).uid.clone();
                    if !uid.is_empty() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(200));
                }
                if uid.is_empty() {
                    return;
                }
                if let Ok(ids) = api.liked_ids(&uid) {
                    likes.lock().unwrap_or_else(|e| e.into_inner()).extend(ids);
                }
                if let Ok(ids) = api.disliked_ids(&uid) {
                    dislikes.lock().unwrap_or_else(|e| e.into_inner()).extend(ids);
                }
            })
            .ok();
    }

    /// Вернуться к локальному воспроизведению.
    pub fn detach_remote(&self) {
        *self.remote.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Работаем ли пультом.
    pub fn is_remote(&self) -> bool {
        self.remote.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    fn session(&self) -> Option<Arc<Session>> {
        self.remote.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Команда своему движку, даже когда включён пульт.
    fn send_local(&self, c: Cmd) {
        let _ = self.tx.send(Msg::Cmd(c));
    }

    pub fn send(&self, c: Cmd) {
        if let Some(session) = self.session() {
            match c {
                Cmd::Login(_) | Cmd::Logout => {
                    crate::config::log("remote: вход и выход из аккаунта доступны только на сервере");
                }
                Cmd::Leave(_) => {}
                Cmd::LikeTrack(track, done) => self.react(&session, track, done, false, false),
                Cmd::DislikeTrack(track, done) => self.react(&session, track, done, false, true),
                Cmd::Dislike(done) => {
                    if let Some(track) = self.state().track {
                        self.react(&session, track, done, true, false);
                    }
                }
                other => match WireCmd::from_cmd(other) {
                    Ok(cmd) => {
                        if let Err(e) = session.send_cmd(cmd) {
                            crate::config::log(format!("remote: команда: {e}"));
                        }
                    }
                    Err(e) => crate::config::log(format!("remote: команда не передаётся: {e}")),
                },
            }
            return;
        }
        let _ = self.tx.send(Msg::Cmd(c));
    }

    /// Лайк/дизлайк: сервер отвечает, каким стал лайк; заодно правим локальные наборы.
    fn react(&self, session: &Arc<Session>, track: Track, done: Option<LikeCompleted>, is_dislike: bool, is_dislike_track: bool) {
        let id = track.id.clone();
        let shown = track.clone();
        let likes = self.likes.clone();
        let dislikes = self.dislikes.clone();
        let cmd = if is_dislike_track {
            WireCmd::DislikeTrack(track)
        } else if is_dislike {
            WireCmd::Dislike
        } else {
            WireCmd::LikeTrack(track)
        };
        let result = session.send_with_ack(
            cmd,
            Box::new(move |liked| {
                if liked {
                    likes.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone());
                    dislikes.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                } else {
                    likes.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                    if is_dislike || is_dislike_track {
                        dislikes.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone());
                    }
                }
                if let Some(cb) = done {
                    let res: Res<()> = Ok(());
                    cb(&shown, liked, &res);
                }
            }),
        );
        if let Err(e) = result {
            crate::config::log(format!("remote: лайк: {e}"));
        }
    }

    /// Перед выходом: дождаться, пока Ynison запишет, где остановились, но не дольше 3 секунд.
    pub fn leave(&self) {
        if self.is_remote() {
            return;
        }
        let (done, wait) = mpsc::channel();
        self.send(Cmd::Leave(done));
        let _ = wait.recv_timeout(Duration::from_secs(3));
    }

    /// Сразу запоминаем выбранное время, иначе бегунок на миг вернётся к старой позиции.
    pub fn seek(&self, seconds: f32) -> Option<f32> {
        if let Some(session) = self.session() {
            let shared = session.shared();
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            if !seconds.is_finite() || s.loading || s.track.is_none() || s.duration <= 0.0 {
                return None;
            }
            let seconds = seconds.clamp(0.0, s.duration);
            let trackid = s.track.as_ref().map(|t| t.id.clone());
            if let Err(e) = session.send_seek(seconds, trackid) {
                crate::config::log(format!("remote: перемотка: {e}"));
            }
            s.position = seconds;
            return Some(seconds);
        }
        let mut s = self.shared.lock().unwrap();
        if !seconds.is_finite() || s.loading || s.track.is_none() || s.duration <= 0.0 {
            return None;
        }
        let seconds = seconds.clamp(0.0, s.duration);
        let request = s.seek_request.wrapping_add(1);
        self.tx.send(Msg::Seek { seconds, track_generation: s.track_generation, request }).ok()?;
        s.seek_request = request;
        s.position = seconds;
        Some(seconds)
    }

    pub fn state(&self) -> Shared {
        match self.session() {
            Some(session) => session.snapshot(),
            None => self.shared.lock().unwrap().clone(),
        }
    }

    /// Эквалайзер: на пульте меняет звук сервера, локально — свой.
    pub fn set_eq(&self, on: bool, preamp: f32, gains: &[f32; 10]) {
        self.eq.set(on, preamp, gains);
        if let Some(session) = self.session() {
            if let Err(e) = session.send_eq(EqState { on, preamp, gains: *gains }) {
                crate::config::log(format!("remote: эквалайзер: {e}"));
            }
        }
    }

    pub fn is_liked(&self, id: &str) -> bool {
        self.likes.lock().unwrap().contains(id)
    }

    pub fn is_disliked(&self, id: &str) -> bool {
        self.dislikes.lock().unwrap().contains(id)
    }
}
