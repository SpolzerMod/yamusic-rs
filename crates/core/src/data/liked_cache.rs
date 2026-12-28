//! Постоянный кэш любимых треков. На Android его ставит оболочка, на десктопе хук пустой.

use crate::api::{Api, Track};
use crate::audio::stream::Buf;
use crate::config::log;
use std::collections::HashSet;
use std::fs::File;
use std::sync::{Arc, Mutex, OnceLock};

/// Открыть, проверить и записать файл любимого трека.
pub trait LikedCache: Send + Sync {
    fn open(&self, id: &str) -> Option<File>;
    fn contains(&self, id: &str) -> bool;
    fn store_buf(&self, id: &str, buf: &Buf) -> Result<(), String>;
    /// Лайк или его снятие: скачать трек, которого нет в текущем буфере, или удалить файл.
    fn liked_changed(&self, track: Track, liked: bool, api: Option<Api>);
}

static HOOK: Mutex<Option<Arc<dyn LikedCache>>> = Mutex::new(None);
static SAVING: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn saving() -> &'static Mutex<HashSet<String>> {
    SAVING.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Поставить или снять хранилище. Android вызывает при старте.
pub fn set(cache: Option<Arc<dyn LikedCache>>) {
    *HOOK.lock().unwrap() = cache;
}

pub fn hook() -> Option<Arc<dyn LikedCache>> {
    HOOK.lock().unwrap().clone()
}

/// Файл для воспроизведения, если кэш его уже сохранил.
pub fn open(id: &str) -> Option<File> {
    hook()?.open(id)
}

pub fn contains(id: &str) -> bool {
    hook().is_some_and(|h| h.contains(id))
}

pub fn liked_changed(track: Track, liked: bool, api: Option<Api>) {
    if let Some(h) = hook() {
        h.liked_changed(track, liked, api);
    }
}

/// Скопировать докачанный буфер в кэш, если файла ещё нет. Повторный вызов, пока идёт запись, ничего не делает.
pub fn maybe_store(id: &str, buf: &Arc<Buf>) {
    let Some(hook) = hook() else { return };
    if !buf.finished_ok() || hook.contains(id) {
        return;
    }
    {
        let mut saving = saving().lock().unwrap();
        if !saving.insert(id.to_string()) {
            return;
        }
    }
    let (id, buf) = (id.to_string(), buf.clone());
    std::thread::spawn(move || {
        if let Err(e) = hook.store_buf(&id, &buf) {
            log(format!("кэш {id}: {e}"));
        }
        saving().lock().unwrap().remove(&id);
    });
}
