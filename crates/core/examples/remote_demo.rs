//! Демо-сервер удалённого управления для ручной проверки пульта (телефон, Waydroid, браузер).
//!
//! Запуск: `cargo run -p yamusic-core --example remote_demo -- /tmp/remote-demo`
//! Печатает PIN и слушает порт 47832. API-прокси в демо недоступен, команды плеера работают.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use yamusic_core::api::Track;
use yamusic_core::player::{Repeat, Source, Status};
use yamusic_core::remote::mdns;
use yamusic_core::remote::proto::{EqState, WireCmd, WireState};
use yamusic_core::remote::server::{self, CmdOutcome, Handler, ProxyReq, ProxyResp, ServerCfg};

struct Demo {
    state: Mutex<WireState>,
}

fn track(id: &str, title: &str, artists: &str, ms: u64) -> Track {
    let value = json!({
        "id": id,
        "album_id": "1",
        "title": title,
        "version": "",
        "artists": artists,
        "artist_list": [{ "id": "1", "name": artists, "cover": null, "cutout": null, "various": false, "decomposed": [] }],
        "duration_ms": ms,
        "cover": null,
        "cutout": null,
        "explicit": false,
        "lyrics": false,
        "best": false,
        "color": null,
        "album_title": "Демо-альбом",
        "year": 2026,
        "position": 1,
        "batch_id": "",
        "mood": null,
        "kind": "music",
        "disk": null,
        "pub_date": null,
        "remember_position": false,
        "stream_progress": null
    });
    serde_json::from_value(value).expect("track")
}

impl Handler for Demo {
    fn on_cmd(&self, cmd: WireCmd, _trackid: Option<String>) -> CmdOutcome {
        let mut s = self.state.lock().unwrap();
        match cmd {
            WireCmd::PlayPause => s.playing = !s.playing,
            WireCmd::Resume => s.playing = true,
            WireCmd::Next | WireCmd::Prev => s.position = 0.0,
            WireCmd::Seek(seconds) => s.position = seconds.clamp(0.0, s.duration),
            WireCmd::Volume(v) => s.volume = v.clamp(0.0, 1.0),
            WireCmd::Repeat(r) => s.repeat = r,
            WireCmd::Shuffle(on) => s.shuffle = on,
            WireCmd::LikeTrack(_) => {
                s.liked = !s.liked;
                return CmdOutcome::liked(s.liked);
            }
            WireCmd::DislikeTrack(_) | WireCmd::Dislike => {
                s.liked = false;
                return CmdOutcome::liked(false);
            }
            WireCmd::Jump(i) => {
                let chosen = s.upcoming.get(i).cloned();
                s.position = 0.0;
                if let Some(t) = chosen {
                    s.trackid = t.id.clone();
                    s.track = Some(t);
                }
            }
            _ => {}
        }
        CmdOutcome::ok()
    }

    fn on_req(&self, _req: ProxyReq) -> Result<ProxyResp, String> {
        Err("демо: API Яндекса недоступен".into())
    }

    fn state(&self) -> WireState {
        self.state.lock().unwrap().clone()
    }

    fn on_eq(&self, _state: EqState) {}
}

fn main() {
    let dir = std::env::args().nth(1).unwrap_or_else(|| "/tmp/opencode/remote-demo".into());
    let first = track("1", "Демо-трек", "Демо-исполнитель", 180_000);
    let second = track("2", "Второй трек", "Демо-исполнитель", 200_000);
    let state = WireState {
        seq: 0,
        mono_ms: 0,
        status: Status::Ready,
        track: Some(first.clone()),
        source: Source::Wave,
        upcoming: vec![first, second],
        queue_seq: 1,
        position: 10.0,
        duration: 180.0,
        volume: 0.6,
        repeat: Repeat::Off,
        shuffle: false,
        playing: false,
        loading: false,
        liked: false,
        disliked: false,
        resumed: false,
        format: "MP3 320".into(),
        error: None,
        uid: "demo".into(),
        login: "demo".into(),
        has_plus: true,
        trackid: "1".into(),
        server_name: "Демо-сервер".into(),
    };
    let handler = Arc::new(Demo { state: Mutex::new(state) });
    let server = server::start_in(
        Path::new(&dir),
        ServerCfg { name: "Демо-сервер".into(), port: 47832, pin_ttl_secs: 300, web: false, web_port: 0, web_tls: true },
        handler,
    )
    .expect("сервер");
    let _advert = mdns::Advert::start("Демо-сервер", server.id(), "linux", server.port(), true);
    let pin = server.open_pairing();
    println!("PIN={pin} port={}", server.port());
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}
