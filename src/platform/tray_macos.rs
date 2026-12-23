//! Значок в строке меню macOS (NSStatusItem) и меню с управлением плеером.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};
use yamusic_core::config::log;

#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Event {
    Toggle,
    Show,
    PlayPause,
    Prev,
    Next,
    Updates,
    Terms,
    Recommendations,
    Support,
    Quit,
}

/// Состояние пунктов меню трея: окно спрятано, играет ли трек, доступны ли переключения.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct MenuState {
    pub minimized: bool,
    pub playing: bool,
    pub can_prev: bool,
    pub can_next: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct Labels {
    toggle: String,
    updates: String,
    play_pause: String,
    prev: String,
    next: String,
    about: String,
    terms: String,
    recommendations: String,
    support: String,
    quit: String,
}

impl Labels {
    fn for_state(s: MenuState) -> Self {
        let tr = crate::i18n::tr;
        Self {
            toggle: tr(if s.minimized { "Развернуть" } else { "Свернуть" }),
            updates: tr("Проверить обновления"),
            play_pause: tr(if s.playing { "Пауза" } else { "Воспроизведение" }),
            prev: tr("Предыдущая песня"),
            next: tr("Следующая песня"),
            about: tr("О приложении"),
            terms: tr("Пользовательское соглашение"),
            recommendations: tr("Правила рекомендаций"),
            support: tr("Чат с поддержкой"),
            quit: tr("Закрыть приложение"),
        }
    }
}

struct TrayHost {
    _tray: TrayIcon,
    toggle: MenuItem,
    play_pause: MenuItem,
    prev: MenuItem,
    next: MenuItem,
    on_event: Rc<dyn Fn(Event)>,
    state: Box<dyn Fn() -> MenuState>,
    last_state: MenuState,
    last_labels: Labels,
}

static ACTIVE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static TRAY: RefCell<Option<TrayHost>> = const { RefCell::new(None) };
}

fn emit(e: Event) {
    let _ = slint::invoke_from_event_loop(move || {
        let f = TRAY.with(|t| t.borrow().as_ref().map(|t| t.on_event.clone()));
        if let Some(f) = f {
            f(e);
        }
    });
}

/// Значок в строке меню: шаблонный (монохромный с альфой), чтобы подхватывал цвет панели.
fn load_icon() -> Option<Icon> {
    let img = image::load_from_memory(include_bytes!("../../packaging/icons/32.png")).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).ok()
}

/// Обработчики кликов по значку и пунктам меню. Глобальные на процесс, вешаются один раз.
fn install_handlers() {
    TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: tray_icon::MouseButton::Left,
            button_state: tray_icon::MouseButtonState::Up,
            ..
        } = event
        {
            emit(Event::Toggle);
        }
    }));
    MenuEvent::set_event_handler(Some(Arc::new(|event: MenuEvent| {
        let e = match event.id().as_ref() {
            "toggle" => Event::Toggle,
            "updates" => Event::Updates,
            "play_pause" => Event::PlayPause,
            "prev" => Event::Prev,
            "next" => Event::Next,
            "terms" => Event::Terms,
            "recommendations" => Event::Recommendations,
            "support" => Event::Support,
            "quit" => Event::Quit,
            _ => return,
        };
        emit(e);
    })));
}

/// Создать значок в строке меню. Без него приложение работает без трея.
pub fn install(on_event: impl Fn(Event) + 'static, state: impl Fn() -> MenuState + 'static) {
    let initial = state();
    let labels = Labels::for_state(initial);
    let item = |id: &str, text: &str, enabled: bool| MenuItem::with_id(id, text, enabled, None);

    let toggle = item("toggle", &labels.toggle, true);
    let updates = item("updates", &labels.updates, true);
    let play_pause = item("play_pause", &labels.play_pause, true);
    let prev = item("prev", &labels.prev, initial.can_prev);
    let next = item("next", &labels.next, initial.can_next);
    let terms = item("terms", &labels.terms, true);
    let recommendations = item("recommendations", &labels.recommendations, true);
    let support = item("support", &labels.support, true);
    let quit = item("quit", &labels.quit, true);

    let menu = Menu::new();
    let about = Submenu::with_id("about", &labels.about, true);
    for r in [
        menu.append(&toggle),
        menu.append(&updates),
        menu.append(&PredefinedMenuItem::separator()),
        menu.append(&play_pause),
        menu.append(&prev),
        menu.append(&next),
        menu.append(&PredefinedMenuItem::separator()),
        about.append(&terms),
        about.append(&recommendations),
        about.append(&support),
        menu.append(&about),
        menu.append(&PredefinedMenuItem::separator()),
        menu.append(&quit),
    ] {
        if let Err(e) = r {
            log(format!("меню трея: {e}"));
        }
    }

    let Some(icon) = load_icon() else {
        log("значок трея не загрузился");
        return;
    };
    let builder = TrayIconBuilder::new()
        .with_tooltip(env!("APP_NAME"))
        .with_icon_templated(icon)
        .with_menu(Box::new(menu));
    let tray = match builder.build() {
        Ok(t) => t,
        Err(e) => {
            log(format!("трей недоступен: {e}"));
            return;
        }
    };
    if TRAY.with(|t| t.borrow().is_none()) {
        install_handlers();
    }
    ACTIVE.store(true, Ordering::Relaxed);
    TRAY.with(|t| {
        *t.borrow_mut() = Some(TrayHost {
            _tray: tray,
            toggle,
            play_pause,
            prev,
            next,
            on_event: Rc::new(on_event),
            state: Box::new(state),
            last_state: initial,
            last_labels: labels,
        });
    });
}

/// Доступен ли значок в строке меню.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Обновить пункты меню, если состояние окна, плеера или языка изменилось.
pub fn refresh() {
    if !active() {
        return;
    }
    TRAY.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else { return };
        let Some(t) = guard.as_mut() else { return };
        let state = (t.state)();
        let labels = Labels::for_state(state);
        if state == t.last_state && labels == t.last_labels {
            return;
        }
        if labels.toggle != t.last_labels.toggle {
            t.toggle.set_text(&labels.toggle);
        }
        if labels.play_pause != t.last_labels.play_pause {
            t.play_pause.set_text(&labels.play_pause);
        }
        if labels.updates != t.last_labels.updates {
            t._tray.set_tooltip(Some(env!("APP_NAME"))).ok();
        }
        if state.can_prev != t.last_state.can_prev {
            t.prev.set_enabled(state.can_prev);
        }
        if state.can_next != t.last_state.can_next {
            t.next.set_enabled(state.can_next);
        }
        t.last_state = state;
        t.last_labels = labels;
    });
}

/// Снять значок из строки меню перед выходом.
pub fn remove() {
    ACTIVE.store(false, Ordering::Relaxed);
    TRAY.with(|t| {
        let _ = t.borrow_mut().take();
    });
}
