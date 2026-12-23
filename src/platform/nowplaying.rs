//! «Сейчас играет» и медиаклавиши на macOS: карточка в Пункте управления, кнопки
//! воспроизведения на клавиатуре и в наушниках.

use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig};
use std::time::Duration;
use yamusic_core::config::log;
use yamusic_core::player::Player;

/// Команда от системы. Время — в секундах.
pub enum Event {
    PlayPause,
    Play,
    Pause,
    Next,
    Prev,
    Seek(f32),
}

/// Поднять интеграцию с «Сейчас играет».
pub fn spawn(player: Player, on_event: impl Fn(Event) + Send + Sync + 'static) {
    let started = std::thread::Builder::new().name("nowplaying".into()).spawn(move || {
        if let Err(e) = run(player, on_event) {
            log(format!("Now Playing: {e}"));
        }
    });
    if let Err(e) = started {
        log(format!("Now Playing: поток не запустился: {e}"));
    }
}

fn run(player: Player, on_event: impl Fn(Event) + Send + Sync + 'static) -> Result<(), String> {
    let config = PlatformConfig { dbus_name: "yamusic_rs", display_name: env!("APP_NAME"), hwnd: None };
    let mut controls = MediaControls::new(config).map_err(|e| format!("{e:?}"))?;
    controls
        .attach(move |e: MediaControlEvent| {
            let ev = match e {
                MediaControlEvent::Play => Event::Play,
                MediaControlEvent::Pause => Event::Pause,
                MediaControlEvent::Toggle | MediaControlEvent::Stop => Event::PlayPause,
                MediaControlEvent::Next => Event::Next,
                MediaControlEvent::Previous => Event::Prev,
                MediaControlEvent::Seek(dir) => Event::Seek(match dir {
                    souvlaki::SeekDirection::Forward => 5.0,
                    souvlaki::SeekDirection::Backward => -5.0,
                }),
                MediaControlEvent::SeekBy(dir, d) => Event::Seek(match dir {
                    souvlaki::SeekDirection::Forward => d.as_secs_f32(),
                    souvlaki::SeekDirection::Backward => -d.as_secs_f32(),
                }),
                MediaControlEvent::SetPosition(pos) => Event::Seek(pos.0.as_secs_f32()),
                _ => return,
            };
            on_event(ev);
        })
        .map_err(|e| format!("{e:?}"))?;

    let mut track: Option<String> = None;
    let mut playing: Option<bool> = None;
    let mut last_pos: Option<f32> = None;

    loop {
        std::thread::sleep(Duration::from_millis(500));
        let s = player.state();
        let id = s.track.as_ref().map(|t| t.id.clone());

        if id != track {
            let meta = s.track.as_ref().map(|t| metadata(t, s.duration)).unwrap_or_default();
            controls.set_metadata(meta).ok();
            track = id;
            last_pos = None;
        }
        let pos = MediaPosition(Duration::from_secs_f64(s.position.max(0.0) as f64));
        let progress = Some(pos);
        let playback = if s.playing { MediaPlayback::Playing { progress } } else { MediaPlayback::Paused { progress: None } };
        if playing != Some(s.playing) || last_pos.map(|p| (p - s.position).abs() > 1.5).unwrap_or(true) {
            controls.set_playback(playback).ok();
            playing = Some(s.playing);
            last_pos = Some(s.position);
        }
    }
}

fn metadata(t: &yamusic_core::api::Track, duration: f32) -> MediaMetadata<'_> {
    let album = (!t.album_title.is_empty()).then_some(t.album_title.as_str());
    let dur = if duration > 0.0 {
        Duration::from_secs_f32(duration)
    } else if t.duration_ms > 0 {
        Duration::from_millis(t.duration_ms)
    } else {
        Duration::ZERO
    };
    MediaMetadata {
        title: Some(t.title.as_str()),
        artist: Some(t.artists.as_str()),
        album,
        cover_url: None,
        duration: (dur > Duration::ZERO).then_some(dur),
    }
}
