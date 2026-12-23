//! macOS: окно через winit, пути ~/Library, один экземпляр через unix-сокет, диалоги NSOpenPanel.

use slint::winit_030::WinitWindowAccessor;
use std::io::Read;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;

/// Как app_id в main.rs и имя LaunchAgent в автозапуске.
const APP_ID: &str = "yamusic-rs";

/// Сокет единственного экземпляра. Путь, как у Linux, но XDG_RUNTIME_DIR там не встречается:
/// временная папка на macOS тоже уникальна для пользователя.
fn socket_path() -> PathBuf {
    let uid = unsafe { libc::getuid() };
    std::env::temp_dir().join(format!("yamusic-rs-{uid}.sock"))
}

/// Значок окна на macOS берёт бандл (`.icns`), отдельно выставлять нечего.
pub fn prepare(_: &slint::Window) {}


/// Рамка окна: обычная, фиксированная мини-плашка или растягиваемая. На macOS плашка
/// без системных декораций, как и на остальных ОС; разворачивать её не даём.
#[derive(Clone, Copy, PartialEq)]
pub enum Frame {
    Normal,
    FixedMini,
    SizableMini,
}

pub fn set_frame(w: &slint::Window, frame: Frame) {
    use slint::winit_030::WinitWindowAccessor;
    let mini = frame != Frame::Normal;
    w.with_winit_window(|ww| {
        ww.set_resizable(frame != Frame::FixedMini);
        if mini {
            ww.set_maximized(false);
        }
    });
}

pub fn is_maximized(w: &slint::Window) -> bool {
    w.with_winit_window(|ww| ww.is_maximized()).unwrap_or(false)
}

/// Окно уже создано: winit делает это не сразу после `show()`.
pub fn created(w: &slint::Window) -> bool {
    w.with_winit_window(|_| ()).is_some()
}

pub fn raise(w: &slint::Window) {
    w.set_minimized(false);
    w.with_winit_window(|w| w.focus_window());
}

pub fn is_shown(w: &slint::Window) -> bool {
    w.is_visible()
}

pub fn hide(w: &slint::Window) {
    let _ = w.hide();
}

pub fn minimize(w: &slint::Window) {
    w.set_minimized(true);
}

pub fn scale(w: &slint::Window) -> f32 {
    w.with_winit_window(|w| w.scale_factor() as f32).unwrap_or(1.0)
}

/// В этой системе нет настройки «строк за щелчок»: прокрутка трекпада и Magic Mouse идёт
/// точными пикселями и встроена в Slint, поэтому ничего не масштабируем.
pub fn wheel_px(_horizontal: bool) -> Option<f32> {
    None
}

/// Внешние инсеты системной строки меню и Dock на главном экране, в точках.
/// `(лево, верх, право, низ)` — ноль, если измерить не удаётся.
fn system_insets() -> (f64, f64, f64, f64) {
    use objc2_app_kit::NSScreen;
    use objc2_foundation::MainThreadMarker;
    let empty = (0.0, 0.0, 0.0, 0.0);
    let Some(mtm) = MainThreadMarker::new() else { return empty };
    let Some(screen) = NSScreen::mainScreen(mtm) else { return empty };
    let f = screen.frame();
    let v = screen.visibleFrame();
    let top = (f.origin.y + f.size.height) - (v.origin.y + v.size.height);
    let bottom = v.origin.y - f.origin.y;
    let left = v.origin.x - f.origin.x;
    let right = (f.origin.x + f.size.width) - (v.origin.x + v.size.width);
    (left, top, right, bottom)
}

/// Рабочая область монитора с окном, в физических пикселях: лево, верх, право, низ.
/// Инсеты меню-бара и Dock берём у главного экрана и масштабируем до монитора окна.
pub fn work_area(w: &slint::Window) -> (i32, i32, i32, i32) {
    let k = scale(w) as f64;
    let (left, top, right, bottom) = system_insets();
    let mon = w.with_winit_window(|ww| ww.current_monitor()).flatten();
    match mon {
        Some(m) => {
            let p = m.position();
            let s = m.size();
            (
                p.x + (left * k) as i32,
                p.y + (top * k) as i32,
                p.x + s.width as i32 - (right * k) as i32,
                p.y + s.height as i32 - (bottom * k) as i32,
            )
        }
        None => {
            let s = w.size();
            (0, 0, s.width as i32, s.height as i32)
        }
    }
}

/// Диалог выбора картинки (JPEG, PNG). `None` — пользователь отказался.
pub fn pick_image(_: &slint::Window, title: &str) -> Option<String> {
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter(crate::i18n::tr("Изображения"), &["jpg", "jpeg", "png"])
        .pick_file()
        .map(|p| p.to_string_lossy().into_owned())
}

/// Диалог выбора аудиофайлов, можно несколько. Пусто — пользователь отказался.
pub fn pick_audio(_: &slint::Window, title: &str) -> Vec<String> {
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter(crate::i18n::tr("Аудиофайлы"), &["mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "wma"])
        .pick_files()
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// Диалог выбора папки, открывается на `start`. `None` — пользователь отказался.
pub fn pick_folder(_: &slint::Window, title: &str, start: &str) -> Option<String> {
    rfd::FileDialog::new()
        .set_title(title)
        .set_directory(start)
        .pick_folder()
        .map(|p| p.to_string_lossy().into_owned())
}

pub fn open_url(url: &str) {
    if let Ok(mut child) = Command::new("open").arg(url).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// Показать файл в Finder.
pub fn reveal_file(path: &str) {
    let _ = Command::new("open").arg("-R").arg(path).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

/// Отдать системе память, которую процесс сейчас не трогает, — как Linux `malloc_trim`.
pub fn trim_memory() {
    extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }
    unsafe {
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}

pub fn release_memory() {
    trim_memory();
}

/// Светлая ли тема приложения на macOS («Системные настройки → Внешний вид»).
pub fn system_light_theme() -> bool {
    let out = Command::new("defaults")
        .args(["read", "-g", "AppleInterfaceStyle"])
        .stderr(Stdio::null())
        .output()
        .ok();
    !matches!(out, Some(o) if String::from_utf8_lossy(&o.stdout).trim().eq_ignore_ascii_case("Dark"))
}

/// Разбор вывода `defaults read -g AppleLanguages`: строки вида `    "ru-RU",` в скобках.
fn parse_languages(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.trim().trim_matches(|c| c == '"' || c == ',' || c == '(' || c == ')' || c == ' ').to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Предпочитаемые языки интерфейса по порядку: `defaults read -g AppleLanguages`
/// (например, `ru-RU`, `en-US`). Пустой вывод (нет ключа или нет прав) — пустой список.
pub fn preferred_languages() -> Vec<String> {
    let out = Command::new("defaults")
        .args(["read", "-g", "AppleLanguages"])
        .stderr(Stdio::null())
        .output()
        .ok();
    let Some(out) = out else { return Vec::new() };
    parse_languages(&String::from_utf8_lossy(&out.stdout))
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

pub fn config_base() -> PathBuf {
    home().join("Library/Application Support")
}

pub fn cache_base() -> PathBuf {
    home().join("Library/Caches")
}

pub fn music_dir() -> PathBuf {
    home().join("Music")
}

pub fn hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    let ret = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if ret != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8(buf[..end].to_vec()).ok().filter(|s| !s.is_empty())
}

thread_local! {
    /// Ядро буфера: NSPasteboard нельзя создавать из произвольного потока.
    static CLIPBOARD: std::cell::RefCell<Option<arboard::Clipboard>> = const { std::cell::RefCell::new(None) };
}

pub fn copy_text(text: &str) {
    CLIPBOARD.with(|c| {
        let mut c = c.borrow_mut();
        if c.is_none() {
            *c = arboard::Clipboard::new().ok();
        }
        if let Some(c) = c.as_mut() {
            let _ = c.set_text(text);
        }
    });
}

/// Положить в буфер обмена картинку RGBA.
pub fn copy_image(width: u32, height: u32, rgba: &[u8]) {
    CLIPBOARD.with(|c| {
        let mut c = c.borrow_mut();
        if c.is_none() {
            *c = arboard::Clipboard::new().ok();
        }
        if let Some(c) = c.as_mut() {
            let image = arboard::ImageData { width: width as usize, height: height as usize, bytes: rgba.into() };
            let _ = c.set_image(image);
        }
    });
}

fn escape_plist(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn plist_path() -> PathBuf {
    home().join("Library/LaunchAgents").join(format!("{APP_ID}.plist"))
}

pub fn autostart_enabled() -> bool {
    plist_path().exists()
}

/// Пplist в `~/Library/LaunchAgents`: запускаемся с окном скрытым, когда входим в систему.
pub fn set_autostart(on: bool) -> bool {
    let file = plist_path();
    if !on {
        return std::fs::remove_file(&file).is_ok() || !file.exists();
    }
    let Some(exe) = std::env::current_exe().ok() else { return false };
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{APP_ID}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
        <string>--tray</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
</dict>
</plist>
"#,
        exe = escape_plist(&exe.to_string_lossy()),
    );
    file.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && std::fs::write(&file, xml).is_ok()
}

pub fn refresh_autostart() {
    if autostart_enabled() {
        set_autostart(true);
    }
}

static LISTENER: Mutex<Option<UnixListener>> = Mutex::new(None);

/// Занять сокет единственного экземпляра. Сокет остаётся на диске и после падения,
/// поэтому занятый, но молчащий файл считается брошенным.
pub fn claim_instance() -> bool {
    let path = socket_path();
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            if UnixStream::connect(&path).is_ok() {
                return false;
            }
            let _ = std::fs::remove_file(&path);
            match UnixListener::bind(&path) {
                Ok(l) => l,
                Err(_) => return true,
            }
        }
        // Нет доступа к папке — работаем без проверки второго запуска.
        Err(_) => return true,
    };
    *LISTENER.lock().unwrap() = Some(listener);
    true
}

/// Второй запуск: попросить работающий экземпляр показать окно.
pub fn wake_existing() {
    use std::io::Write;
    if let Ok(mut s) = UnixStream::connect(socket_path()) {
        let _ = s.write_all(b"show");
    }
}

/// Звать `f` из фонового потока, когда второй запуск просит показать окно.
/// Пустое соединение — это проверка из `claim_instance`, на неё не реагируем.
pub fn on_wake(f: impl Fn() + Send + 'static) {
    let Some(listener) = LISTENER.lock().unwrap().take() else { return };
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let mut buf = [0u8; 4];
            if s.read(&mut buf).is_ok_and(|n| n > 0) {
                f();
            }
        }
    });
}

pub fn cleanup() {
    super::tray::remove();
    let _ = std::fs::remove_file(socket_path());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_languages() {
        let out = "\n    en-RU,\n    ru-RU\n)\n";
        assert_eq!(parse_languages(out), vec!["en-RU", "ru-RU"]);
        assert!(parse_languages("").is_empty());
    }

    #[test]
    fn plist_escape() {
        assert_eq!(escape_plist("/Applications/A & B <x>.app"), "/Applications/A &amp; B &lt;x&gt;.app");
    }

    #[test]
    fn socket_is_per_user() {
        let p = socket_path();
        assert!(p.to_string_lossy().contains(&format!("yamusic-rs-{}", unsafe { libc::getuid() })));
        assert_eq!(p.extension().and_then(|e| e.to_str()), Some("sock"));
    }

    #[test]
    fn wheel_has_no_step_setting() {
        assert_eq!(wheel_px(false), None);
        assert_eq!(wheel_px(true), None);
    }
}
