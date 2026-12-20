//! Серверная сторона для приложения: команды исполняет настоящий `Player`, запросы — его `Api`.
//!
//! Отдельный файл, чтобы `server.rs` оставался транспортом и не знал про плеер и Яндекс.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};


use crate::api::{Api, Track};
use crate::player::{Cmd, LikeCompleted, Player};

use super::proto::{EqState, WireCmd, WireState};
use super::server::{CmdOutcome, Handler, ProxyReq, ProxyResp};

/// Сколько ждём, пока плеер подтвердит лайк.
const REACTION_WAIT: Duration = Duration::from_secs(3);

/// Обработчик сервера поверх живого плеера.
pub struct PlayerHandler {
    player: Mutex<Player>,
    api: Mutex<Option<Api>>,
    name: String,
    start: Instant,
    seq: AtomicU64,
    /// (хеш очереди, номер) — `upcoming` уходит пульту только при изменении.
    queue: Mutex<(u64, u64)>,
}

impl PlayerHandler {
    pub fn new(player: Player, api: Option<Api>, name: String) -> Self {
        PlayerHandler {
            player: Mutex::new(player),
            api: Mutex::new(api),
            name,
            start: Instant::now(),
            seq: AtomicU64::new(0),
            queue: Mutex::new((0, 0)),
        }
    }

    /// Токен сменился (вход или выход): прокси должен ходить уже с новым.
    pub fn set_api(&self, api: Api) {
        *self.api.lock().unwrap_or_else(|e| e.into_inner()) = Some(api);
    }

    pub fn clear_api(&self) {
        *self.api.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn reaction(&self, make: impl FnOnce(Option<LikeCompleted>) -> Cmd) -> CmdOutcome {
        let (tx, rx) = mpsc::channel();
        let callback: LikeCompleted = Box::new(move |_track: &Track, liked: bool, _res: &crate::api::Res<()>| {
            let _ = tx.send(liked);
        });
        self.player
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(make(Some(callback)));
        match rx.recv_timeout(REACTION_WAIT) {
            Ok(liked) => CmdOutcome::liked(liked),
            Err(_) => CmdOutcome::ok(),
        }
    }
}

impl Handler for PlayerHandler {
    fn on_cmd(&self, cmd: WireCmd, _trackid: Option<String>) -> CmdOutcome {
        match cmd {
            WireCmd::LikeTrack(track) => self.reaction(move |cb| Cmd::LikeTrack(track, cb)),
            WireCmd::DislikeTrack(track) => self.reaction(move |cb| Cmd::DislikeTrack(track, cb)),
            WireCmd::Dislike => self.reaction(Cmd::Dislike),
            WireCmd::PlayIds { ids, title, start } => {
                let api = self.api.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let Some(api) = api else { return CmdOutcome::fail("сервер не авторизован в Яндексе") };
                match api.tracks(&ids) {
                    Ok(tracks) if !tracks.is_empty() => {
                        let source = crate::player::Source::List {
                            kind: crate::player::ListKind::Tracks,
                            id: "remote".into(),
                            title,
                        };
                        self.player.lock().unwrap_or_else(|e| e.into_inner()).send(crate::player::Cmd::PlayList {
                            source,
                            tracks,
                            start: start.min(ids.len().saturating_sub(1)),
                            after: crate::player::After::Loop,
                        });
                        CmdOutcome::ok()
                    }
                    Ok(_) => CmdOutcome::fail("треки не найдены"),
                    Err(e) => CmdOutcome::fail(e),
                }
            }
            other => match other.into_cmd() {
                Ok(cmd) => {
                    self.player.lock().unwrap_or_else(|e| e.into_inner()).send(cmd);
                    CmdOutcome::ok()
                }
                Err(e) => CmdOutcome::fail(e),
            },
        }
    }

    fn on_req(&self, req: ProxyReq) -> Result<ProxyResp, String> {
        let api = self.api.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let api = api.ok_or("сервер не авторизован в Яндексе")?;
        let (status, body) = api.proxy_request(&req.method, &req.url, &req.headers, &req.body)?;
        Ok(ProxyResp { status, body })
    }

    fn on_eq(&self, state: EqState) {
        self.player
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_eq(state.on, state.preamp, &state.gains);
    }

    fn state(&self) -> WireState {
        let s = self.player.lock().unwrap_or_else(|e| e.into_inner()).state();
        let trackid = s.track.as_ref().map(|t| t.id.clone()).unwrap_or_default();
        let liked = s.track.as_ref().is_some_and(|t| self.player.lock().unwrap_or_else(|e| e.into_inner()).is_liked(&t.id));
        let hash = queue_hash(&s.upcoming);
        let (queue_seq, queue_changed) = {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            let changed = q.0 != hash;
            if changed {
                q.0 = hash;
                q.1 += 1;
            }
            (q.1, changed)
        };
        let upcoming = if queue_changed { s.upcoming } else { Vec::new() };
        WireState {
            seq: self.seq.fetch_add(1, Ordering::Relaxed) + 1,
            mono_ms: self.start.elapsed().as_millis() as u64,
            status: s.status,
            track: s.track,
            source: s.source,
            upcoming,
            queue_seq,
            position: s.position,
            duration: s.duration,
            volume: s.volume,
            repeat: s.repeat,
            shuffle: s.shuffle,
            playing: s.playing,
            loading: s.loading,
            liked,
            disliked: s.disliked,
            resumed: s.resumed,
            format: s.format,
            error: s.error.map(|(msg, _)| msg),
            uid: s.uid,
            login: s.login,
            has_plus: s.has_plus,
            trackid,
            server_name: self.name.clone(),
        }
    }

    fn account_hash(&self) -> Option<String> {
        let uid = self.player.lock().unwrap_or_else(|e| e.into_inner()).state().uid;
        if uid.is_empty() {
            return None;
        }
        Some(crate::remote::store::acc_hash(&uid))
    }
}

fn queue_hash(tracks: &[Track]) -> u64 {
    tracks.iter().fold(1469598103934665603u64, |h, t| {
        (h ^ t.id.bytes().fold(0u64, |a, b| a.wrapping_mul(131).wrapping_add(b as u64))).wrapping_mul(1099511628211)
    })
}
