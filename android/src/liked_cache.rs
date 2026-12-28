//! Постоянный кэш любимых треков: папка по умолчанию или дерево SAF.

use crate::sys;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use yamusic_core::api::{self, Api, Track};
use yamusic_core::audio::stream::Buf;
use yamusic_core::config::{log, Config};
use yamusic_core::data::liked_cache::LikedCache;
use yamusic_core::data::save::{audio_ext, save_track, Naming};

const EXTS: [&str; 4] = ["mp3", "m4a", "aac", "flac"];

enum Job {
    Download(Track),
    Remove(String),
}

static JOBS: OnceLock<Sender<Job>> = OnceLock::new();
static API: Mutex<Option<Arc<Api>>> = Mutex::new(None);

struct Store;

impl LikedCache for Store {
    fn open(&self, id: &str) -> Option<File> {
        if !enabled() {
            return None;
        }
        open_file(&stem(id))
    }

    fn contains(&self, id: &str) -> bool {
        enabled() && exists(&stem(id))
    }

    fn store_buf(&self, id: &str, buf: &Buf) -> Result<(), String> {
        if !enabled() {
            return Ok(());
        }
        let stem = stem(id);
        if exists(&stem) {
            return Ok(());
        }
        let tmp_dir = sys::cache_base().join("liked");
        std::fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
        let part = tmp_dir.join(format!("{stem}.part"));
        {
            let mut out = File::create(&part).map_err(|e| e.to_string())?;
            buf.copy_to(&mut out)?;
        }
        finish_part(&stem, &part)
    }

    fn liked_changed(&self, track: Track, liked: bool, api: Option<Api>) {
        if !enabled() {
            if !liked {
                remove_id(&track.id);
            }
            return;
        }
        if let Some(api) = api {
            *API.lock().unwrap() = Some(Arc::new(api));
        }
        if liked {
            if !exists(&stem(&track.id)) {
                let _ = jobs().send(Job::Download(track));
            }
        } else {
            let _ = jobs().send(Job::Remove(track.id));
        }
    }
}

/// Поставить хук плеера и очередь фоновых загрузок.
pub fn start() {
    let (tx, rx) = mpsc::channel();
    let _ = JOBS.set(tx);
    std::thread::Builder::new()
        .name("liked-cache".into())
        .spawn(move || {
            while let Ok(job) = rx.recv() {
                match job {
                    Job::Download(t) => {
                        if let Err(e) = download_track(&t) {
                            log(format!("кэш {}: {e}", t.id));
                        }
                    }
                    Job::Remove(id) => remove_id(&id),
                }
            }
        })
        .ok();
    yamusic_core::data::liked_cache::set(Some(Arc::new(Store)));
}

pub fn set_api(api: Arc<Api>) {
    *API.lock().unwrap() = Some(api);
}

pub fn display_path() -> String {
    let c = Config::load();
    if c.cache_liked_uri.is_empty() {
        sys::default_liked_dir().display().to_string()
    } else {
        sys::liked_folder_label(&c.cache_liked_uri)
    }
}

/// Забрать URI из диалога выбора папки. true — путь обновился.
pub fn take_picked_folder() -> bool {
    let Some(uri) = sys::take_picked_folder() else { return false };
    let mut c = Config::load();
    c.cache_liked_uri = uri;
    c.save();
    true
}

fn jobs() -> Sender<Job> {
    JOBS.get().cloned().expect("liked cache started")
}

fn enabled() -> bool {
    Config::load().cache_liked
}

fn stem(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

fn tree_uri() -> Option<String> {
    let uri = Config::load().cache_liked_uri;
    (!uri.is_empty()).then_some(uri)
}

fn default_dir() -> PathBuf {
    sys::default_liked_dir()
}

fn exists(stem: &str) -> bool {
    if let Some(uri) = tree_uri() {
        sys::saf_exists(&uri, stem)
    } else {
        find_in_dir(&default_dir(), stem).is_some()
    }
}

fn open_file(stem: &str) -> Option<File> {
    if let Some(uri) = tree_uri() {
        sys::saf_open_read(&uri, stem)
    } else {
        File::open(find_in_dir(&default_dir(), stem)?).ok()
    }
}

fn find_in_dir(dir: &Path, stem: &str) -> Option<PathBuf> {
    EXTS.iter().map(|e| dir.join(format!("{stem}.{e}"))).find(|p| p.is_file() && p.metadata().is_ok_and(|m| m.len() > 0))
}

fn remove_id(id: &str) {
    let stem = stem(id);
    if let Some(uri) = tree_uri() {
        sys::saf_delete(&uri, &stem);
        return;
    }
    let dir = default_dir();
    for ext in EXTS {
        let _ = std::fs::remove_file(dir.join(format!("{stem}.{ext}")));
    }
}

fn finish_part(stem: &str, part: &Path) -> Result<(), String> {
    let mut head = [0u8; 16];
    {
        use std::io::Read;
        let mut f = File::open(part).map_err(|e| e.to_string())?;
        let n = f.read(&mut head).map_err(|e| e.to_string())?;
        if n < head.len() {
            let _ = std::fs::remove_file(part);
            return Err("файл слишком короткий".into());
        }
    }
    let name = format!("{stem}.{}", audio_ext(&head));
    if let Some(uri) = tree_uri() {
        let ok = sys::saf_import(&uri, &name, part);
        let _ = std::fs::remove_file(part);
        return if ok { Ok(()) } else { Err("не удалось записать в выбранную папку".into()) };
    }
    let dir = default_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let dest = dir.join(&name);
    if std::fs::rename(part, &dest).is_err() {
        std::fs::copy(part, &dest).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(part);
    }
    Ok(())
}

fn download_track(t: &Track) -> Result<(), String> {
    if !enabled() || exists(&stem(&t.id)) {
        return Ok(());
    }
    let api = API.lock().unwrap().clone().ok_or("нет входа")?;
    let tmp = sys::cache_base().join("liked").join(stem(&t.id));
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let flac = api::QUALITY.load(std::sync::atomic::Ordering::Relaxed) == 0;
    let stop = std::sync::atomic::AtomicBool::new(false);
    let file = save_track(&api, &tmp, t, Naming::Plain, flac, concat!("yamusic-rs ", env!("CARGO_PKG_VERSION")), &stop)?;
    let stem = stem(&t.id);
    let ext = file
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp3")
        .to_string();
    let named = tmp.join(format!("{stem}.{ext}"));
    if file != named {
        let _ = std::fs::rename(&file, &named);
    }
    let named = if named.is_file() { named } else { file };
    let result = if let Some(uri) = tree_uri() {
        let name = format!("{stem}.{ext}");
        let ok = sys::saf_import(&uri, &name, &named);
        if ok { Ok(()) } else { Err("не удалось записать в выбранную папку".into()) }
    } else {
        let dir = default_dir();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let dest = dir.join(format!("{stem}.{ext}"));
        if std::fs::rename(&named, &dest).is_err() {
            std::fs::copy(&named, &dest).map_err(|e| e.to_string())?;
        }
        Ok(())
    };
    let _ = std::fs::remove_file(&named);
    result
}
