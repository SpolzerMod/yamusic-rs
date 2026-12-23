# ТЗ: поддержка macOS в yamusic-rs

Документ описывает, что нужно сделать, чтобы приложение собиралось и работало на macOS
(Apple Silicon и Intel). Составлен по текущему состоянию репозитория (версия 1.2.2).

## 1. Цель

Собрать `Yamusic-rs.app` (универсальный или два бинарника под `aarch64-apple-darwin` и
`x86_64-apple-darwin`), который:

- запускается на macOS 13+ без установленного Xcode и без зависимостей из Homebrew;
- входит в аккаунт по коду, хранит токены в связке ключей macOS;
- воспроизводит звук через CoreAudio, работает с «Моей волной», коллекцией, скачиванием;
- имеет иконку в меню-баре, интеграцию с «Сейчас играет» (Now Playing), медиаклавишами;
- поддерживает мини-плеер и полноэкранный режим;
- упакован в `.dmg`, подписан Developer ID и нотаризован (открывается без предупреждения Gatekeeper);
- автоматически собирается в CI и попадает в релиз.

Вне рамок: App Store (sandbox, Mac App Store), iOS/iPadOS, Catalyst, виджеты, Handoff,
уведомления macOS (Notification Center), App Intents.

## 2. Исходное состояние

### 2.1. Что уже кроссплатформенно

| Слой | Где | Комментарий |
| :--- | :--- | :--- |
| Ядро (API Яндекса, плеер, кэш, настройки) | `crates/core` | Не зависит от ОС. `rodio`/`cpal` в `audio/` уже умеют CoreAudio. `symphonia`, `rubato`, `reqwest` — чистый Rust. |
| UI и логика окна | `src/gui`, `ui/` | Slint 1.19 + winit 0.30 + `skia-software`. Slint и Skia официально поддерживают macOS. |
| Discord RPC | `src/platform/discord.rs` | Уже есть ветка `#[cfg(unix)]`, ищет сокет в `$TMPDIR` и `/tmp` — почти наверняка заработает. |

### 2.2. Что платформенно-зависимо и требует работы

| Файл / узел | Windows | Linux | Нужно для macOS |
| :--- | :--- | :--- | :--- |
| `src/platform/sys/` | `windows.rs` | `linux.rs` | новый `macos.rs` (весь набор `pub fn` из обоих файлов) |
| `src/platform/mod.rs` | `cfg`-диспетчер `sys` | | добавить ветку `target_os = "macos"` |
| `src/platform/secret.rs` | DPAPI | Secret Service | связка ключей macOS (Keychain) |
| `src/platform/tray.rs`, `tray_linux.rs` | Win32 `NOTIFYICON` | StatusNotifierItem (`ksni`) | иконка в меню-баре (`NSStatusItem`) |
| `src/platform/smtc.rs`, `mpris.rs` | SMTC | MPRIS | Now Playing (`MPNowPlayingInfoCenter` + `MPRemoteCommandCenter`) |
| `src/platform/thumbbar.rs` | превью на панели задач | — | не нужен (no-op) |
| `src/platform/update.rs` | подмена `.exe` | нет (Android отдельно) | проверка обновлений + установка `.app`/dmg |
| `src/gui/keys.rs` | Ctrl-модификатор | Ctrl | Cmd как основной модификатор (`ModifiersState::SUPER`) |
| `src/gui/shell.rs` | `set_frame`, `start_move`, `start_resize`, `set_dark_titlebar` | | поведение нативных декораций macOS |
| `build.rs` | встраивание `.rc`/иконки | | не трогать (всё под `cfg(windows)`); иконка и `Info.plist` — в составе `.app` |
| `.github/workflows/build.yml` | job `windows` | `linux`, `linux-arm64` | job `macos` (arm64 + x86_64), подпись, нотаризация, dmg |
| упаковка | exe, `.deb`, `.rpm`, AppImage | | `tools/macos.sh`, `.icns`, `Info.plist`, entitlements |

### 2.3. Ограничения и принципы

- Новые зависимости — только под `[target.'cfg(target_os = "macos")'.dependencies]`, чтобы не
  увеличивать Windows/Linux/Android сборки.
- Максимум переиспользования кода: общий unix-сокет единственного экземпляра и копирование в
  буфер (Linux-реализацию) не дублировать, а вынести в `sys/unix.rs` либо переиспользовать в `macos.rs`.
- Никаких внешних зависимостей времени выполнения (FFmpeg, GTK, X11 и т.п.), только системные
  фреймворки macOS (AppKit, Security, MediaPlayer, CoreAudio) и предсобранная Skia.
- Стиль кода — как в репозитории: `cfg`-ветки вместо runtime-проверок ОС, комментарии на русском,
  `cargo clippy --release --all-targets -- -D warnings` обязателен.

## 3. Этапы работ

### Этап 0. Сборка «как есть» и каркас (0.5–1 день)

Задачи:

1. На macOS с Xcode Command Line Tools выполнить `cargo build --release` и `cargo test --release`,
   зафиксировать все ошибки платформенных веток.
2. В `src/platform/mod.rs` добавить:
   ```rust
   #[cfg_attr(target_os = "macos", path = "sys/macos.rs")]
   ```
   и ветки для модулей трея/медиа (аналогично Linux).
3. Создать `src/platform/sys/macos.rs` с сигнатурами всех функций, которые используют
   `gui/*` и `platform/*`:
   `created`, `prepare`, `raise`, `hide`, `is_shown`, `minimize`, `is_minimized`, `is_maximized`,
   `scale`, `wheel_px`, `work_area`, `set_frame` (`Frame`), `start_move`, `start_resize`,
   `pick_image`, `pick_audio`, `pick_folder`, `open_url`, `reveal_file`, `trim_memory`,
   `release_memory`, `system_light_theme`, `preferred_languages`, `config_base`, `cache_base`,
   `music_dir`, `hostname`, `copy_text`, `copy_image`, `autostart_enabled`, `set_autostart`,
   `refresh_autostart`, `claim_instance`, `wake_existing`, `on_wake`, `cleanup`, `set_dark_titlebar`
   (no-op или не включать), `audio_identity` (no-op).
   Сначала допустимы заглушки (`None`, `false`, `unimplemented!()`), чтобы компилятор перечислил
   все места вызова.
4. Проверить `cargo check --release --target aarch64-apple-darwin` и `x86_64-apple-darwin`.
5. Зафиксировать в `Cargo.toml`:
   ```toml
   [target.'cfg(target_os = "macos")'.dependencies]
   arboard = { version = "3.7", default-features = false, features = ["image-data"] } # уточнить доступные фичи под macOS
   ```
   (остальные зависимости — по мере этапов ниже).
6. Проверить известные риски сборки:
   - `skia-safe`/Slint скачивают предсобранные бинарники Skia под macOS — проверить, что
     `renderer-skia` + `skia-software` собирается и окно рисуется;
   - `vendor/i-slint-core`, `i-slint-compiler`, `i-slint-renderer-skia` (патч в `Cargo.toml`) —
     убедиться, что патчи компилируются под macOS;
   - `reqwest` с `rustls-tls-native-roots` — системные корневые сертификаты macOS подхватываются;
   - `build.rs` не вызывает `rc.exe` (уже `#[cfg(windows)]`).

Критерий: окно открывается, видна разметка, ошибки платформенных вызовов заменены заглушками.

### Этап 1. Платформенный слой `src/platform/sys/macos.rs` (3–5 дней)

| Функция | Реализация |
| :--- | :--- |
| `config_base` | `~/Library/Application Support` (`$HOME/Library/Application Support`), с учётом `dirs`-подхода; каталог приложения создаёт `init_config`. |
| `cache_base` | `~/Library/Caches` (используется `cache_base().join("yamusic-rs")`). |
| `music_dir` | `~/Music` (или `NSSearchPathForDirectoriesInDomains(NSMusicDirectory)`). |
| `hostname` | `libc::gethostname` (добавить `libc` в macOS-зависимости) или `scutil --get ComputerName`; вернуть `Option<String>`, пустую строку отфильтровать. |
| `preferred_languages` | `NSLocale::preferred_languages` (objc2-foundation) или `defaults read -g AppleLanguages`; нормализовать `ru-RU` → `ru` (как выбирает `i18n`); вернуть список по приоритету. |
| `system_light_theme` | `NSApp.effectiveAppearance` (Aqua — светлая, DarkAqua — тёмная) через objc2-app-kit в главном потоке; фолбэк — `defaults read -g AppleInterfaceStyle`. При смене темы подписаться на `NSDistributedNotificationCenter` `AppleInterfaceThemeChangedNotification` и перерисовывать окно, как на Windows/Linux. |
| `set_dark_titlebar` | не нужен: заголовок системный, цвет идёт из темы; `#[cfg(windows)]` на вызове в `gui/shell.rs` проверить. |
| `open_url` | `Command::new("open").arg(url)`, не ждать процесса (как Linux `xdg-open`). |
| `reveal_file` | `open -R <path>` (Finder показывает файл в папке). |
| `pick_image` | `NSOpenPanel` через `rfd` (или objc2-app-kit): один файл, фильтр `jpg/jpeg/png` (UTType image), модальный; вернуть путь. |
| `pick_audio` | `NSOpenPanel`: несколько файлов, фильтр `mp3/flac/wav/m4a/aac/ogg/opus/wma` (по UTType с расширениями), вернуть `Vec<String>`. |
| `pick_folder` | `NSOpenPanel` с `canChooseDirectories`, стартовая папка `start`. |
| `copy_text` / `copy_image` | `NSPasteboard` (через `arboard` с macos-фичами или objc2-app-kit): текст и RGBA-картинка. `arboard` на macOS использует Objective-C API, отдельный поток не требуется. |
| `autostart_enabled` / `set_autostart` | `~/Library/LaunchAgents/<bundle-id>.plist` с `ProgramArguments = [путь к бинарнику внутри .app, "--tray"]`, `RunAtLoad = true`, `KeepAlive = false`. Путь брать из `current_exe()` (для `.app` это `Contents/MacOS/yamusic-rs`). Запись — `plist` crate или ручной XML. Для macOS 13+ допустим `SMAppService.mainApp.register()` — но plist проще и работает на 12+. При `on = false` — удалить файл. |
| `refresh_autostart` | как на Linux: перезаписать plist текущим путём, если автозапуск включён. |
| `claim_instance` / `wake_existing` / `on_wake` | Unix-сокет, но путь: `$TMPDIR/yamusic-rs-<uid>.sock` (на macOS `XDG_RUNTIME_DIR` нет; `std::env::temp_dir()` даёт `/var/folders/...`, уникальный для пользователя — тоже подходит). Лучше вынести общий код из `sys/linux.rs` в `sys/unix.rs` и подключить в обоих. |
| `cleanup` | `tray::remove()` + удалить сокет. |
| `created` | `w.with_winit_window(|_| ()).is_some()`. |
| `scale` | `w.with_winit_window(|w| w.scale_factor())` — на Retina 2.0; проверить, что Slint не масштабирует дважды (сравнить с Linux-веткой). |
| `work_area` | видимая область экрана **без меню-бара и Dock**: `NSScreen::visibleFrame` (origin внизу слева — пересчитать в top-left координаты, либо через winit + вычитание высоты меню-бара и Dock). Нужно для позиционирования мини-плеера у края. |
| `minimize` | `w.set_minimized(true)` (winit). |
| `is_minimized` | `w.set_minimized(false)` не подходит; проверить доступность состояния через `winit::Window::is_minimized()`/NSWindow `isMiniaturized`; если недоступно — хранить флаг в модуле по событиям. |
| `is_maximized` | проверить Slint/winit `is_maximized()`; для «зелёной» кнопки macOS это fullscreen, а не maximize — для мини-плеера/плашки вернуть `false` или состояние из Slint. |
| `hide` | `w.hide()` (winit `< 0.30` `set_visible(false)`; Slint `w.hide()`), затем убрать приложение из Dock? **Нет** — приложение остаётся в Dock, окно скрывается; окно прячется через `NSApp.hide`? Достаточно скрыть окно, иконка в Dock остаётся. |
| `is_shown` | `w.is_visible()` (проверить, что после скрытия из трея возвращает `false`). |
| `raise` | `w.set_minimized(false)`, `w.with_winit_window(|w| w.focus_window())` + активация приложения `NSApp::activateIgnoringOtherApps(true)` через objc2-app-kit, иначе окно не выходит на передний план. |
| `set_frame(Frame)` | `Normal` — нативные декорации (`set_decorations(true)`), resizable; `FixedMini` — `set_decorations(false)`, `set_resizable(false)`, `set_skip_taskbar` не нужен (Dock-иконка остаётся); `SizableMini` — `set_decorations(false)`, resizable. Подъём окна поверх остальных для мини-плеера — `set_window_level`/NSWindow `level`, если принято решение, что мини-плеер always-on-top (сейчас такого нет — не вводить). |
| `start_move` | на macOS нельзя перетаскивать borderless окно за заголовок средствами WM — использовать `winit::Window::drag_window()` (macOS поддерживает через `performWindowDragWithEvent`); вызывать из той же точки `gui/shell.rs`, где сейчас `sys::start_move`. |
| `start_resize(dir)` | для borderless мини-плеера: `winit::Window::drag_resize_window(direction)` (проверить поддержку на macOS в winit 0.30; если нет — реализовать ручной ресайз через `set_outer_position`/`request_inner_size` по событиям мыши в `gui/shell.rs` под `cfg(macos)` либо сделать мини-плеер без ручного ресайза краями, только кнопкой). |
| `wheel_px` | `None` — на macOS везде точный `PixelDelta` (трекпад, Magic Mouse, «естественная прокрутка»), системной настройки «строк за щелчок» нет. Проверить `src/gui/wheel.rs`, что `None` не приводит к двойному масштабированию. |
| `trim_memory` / `release_memory` | `malloc_zone_pressure_relief(NULL, 0)` через libc (`extern "C"`), либо `libc::malloc_zone_pressure_relief`. На macOS это штатный способ вернуть память системе; проверить отсутствие крэша. |
| `audio_identity` | no-op: имя аудиопотока в «Мониторинге системы» берётся из `CFBundleName` бандла. |
| `raw_handle`, `wide`, `app_icon`, `taskbar_light_theme` | не нужны (Windows-only); вызовы в `gui/*` закрыть `cfg(windows)`, если ещё не закрыты. |

### Этап 2. Хранение токена — Keychain (1–2 дня)

- В `src/platform/secret.rs` добавить `#[cfg(target_os = "macos")] mod keychain` по образцу Linux:
  `store(name, secret) -> bool`, `load(name) -> Option<String>`, `forget(name)`.
- Реализация: `security-framework` (`SecItemAdd` / `SecItemCopyMatching` / `SecItemDelete`) или
  `keyring` crate с фичей `apple-native`. Сервис — `ru.yamusic-rs` (совпадает с
  `CFBundleIdentifier`), аккаунты `token` / `refresh`, `kSecAttrAccessibleAfterFirstUnlock`
  (доступно после первого входа в систему), `kSecValueData` — UTF-8 секрет.
- В `config.json` хранить только имя записи (как на Linux), кэшировать значения в `Mutex`, как
  Linux-реализация, чтобы не дёргать Keychain на каждое сохранение настроек.
- Fallback: если Keychain недоступен (ошибка `SecItem*`) — вернуть `false`, токен остаётся в
  `config.json` (так же, как Linux при отсутствии Secret Service), один раз записать в лог.
- Тесты: сохранение/чтение/удаление; повторный `store` с тем же значением не пишет в Keychain;
  после перезапуска токен читается; `forget` удаляет запись.

### Этап 3. Системные интеграции (3–4 дня)

#### 3.1. Трей в меню-баре — `src/platform/tray_macos.rs`

- Использовать `tray-icon` (NSStatusItem + меню через `muda`) или objc2-app-kit напрямую.
- Публичный интерфейс как у `tray.rs` / `tray_linux.rs`: `Event` (показать/скрыть, play/pause,
  next/prev, выход, ссылки «Условия», «Рекомендации», «Поддержка»…), `MenuState`, `install`,
  `refresh`, `remove`, `active`, `wake_existing`, `emit`.
- Иконка: шаблонная монохромная (`is_template = true`), чтобы сама адаптировалась к тёмной/светлой
  панели. Подготовить `packaging/macos/tray-template.png` (16×16 и 32×32 @2x, только чёрный с
  альфой) из существующего значка.
- Поведение: левый клик — показать/скрыть окно (как на Linux); правый — меню. Пункты меню — те
  же, что на Windows/Linux; состояние (играет/пауза, можно prev/next) обновляется через `refresh`.
- В `src/platform/mod.rs` подключить модуль под `cfg(target_os = "macos")`, в
  `cleanup_tray`, `tray_active` расширить `any(windows, linux, macos)`.

#### 3.2. Now Playing и медиа-клавиши — `src/platform/nowplaying.rs`

- Модуль под `cfg(target_os = "macos")` по образцу `smtc.rs`/`mpris.rs`: подписка на
  `MPRemoteCommandCenter` (play, pause, togglePlayPause, nextTrack, previousTrack,
  changePlaybackPosition) и публикация в `MPNowPlayingInfoCenter::defaultCenter()`
  (`MPMediaItemPropertyTitle`, `Artist`, `AlbumTitle`, `PlaybackDuration`,
  `MPNowPlayingInfoPropertyElapsedPlaybackTime`, `MPNowPlayingInfoPropertyPlaybackRate`,
  `MPMediaItemPropertyArtwork` — обложка из `gui/covers.rs` в `NSImage`/`MPMediaItemArtwork`,
  `MPNowPlayingInfoPropertyDefaultPlaybackRate`).
- События маппить в `MediaEvent` (как `mpris::spawn`): Play, Pause, PlayPause, Next, Prev,
  Seek. Raise/Quit — через `NSApp` (активация приложения, `terminate`).
- Источник данных о треке и состоянии — существующий `Player` (как в `smtc::spawn`/`mpris::spawn`),
  обновление при смене трека/паузе/перемотке, позиция — раз в секунду (или по событиям).
- Зависимости: `objc2`, `objc2-foundation`, `objc2-app-kit`, `objc2-media-player` (или готовый
  крейт `souvlaki` с macOS-бэкендом — предпочтительнее, если закрывает все команды; решение
  принять на этапе 0 по результатам проверки API).
- В `platform/mod.rs`: `install_media` под `cfg(target_os = "macos")`.

#### 3.3. Discord RPC

- Проверить `open_pipe` в `discord.rs` на macOS: Discord держит `discord-ipc-0` в `$TMPDIR`
  (`/var/folders/.../T/discord-ipc-0`) — текущий код уже проверяет `TMPDIR`. При необходимости
  добавить путь `$HOME/Library/Application Support/discord` (обычно не нужен).
- Написать юнит-тест/ручную проверку: статус «Слушает …» появляется в профиле Discord.

### Этап 4. Окно, ввод и UX (2–3 дня)

1. **Декорации.** На Windows и Linux приложение рисует собственный заголовок, на macOS для
   `Frame::Normal` использовать системный заголовок с traffic lights (`sync_decorations` в
   `gui/shell.rs` уже умеет `set_decorations(true)`). Проверить, что при `system_frame` вёрстка
   заголовка (`App.systemFrame`) скрывает собственные кнопки и область перетаскивания не
   конфликтует с системной. Смена темы — системная (см. `system_light_theme`).
2. **Мини-плеер.** Borderless-окно, перетаскивание через `drag_window`, закрытие/скрытие через
   существующие обработчики; проверить позиционирование по `work_area` (Dock/меню-бар), поведение
   при подключении/отключении внешнего монитора, восстановление размера после перезапуска.
3. **Полноэкранный режим** (`gui/fullscreen.rs`). Проверить Slint/winit fullscreen на macOS
   (нативный полноэкранный Space): вход/выход, переключение трека и текст песни, скрытие курсора.
   Если стандартный winit fullscreen ведёт себя нестабильно — использовать `toggle_fullscreen`
   через winit с отслеживанием `is_maximized`.
4. **Клавиатура** (`gui/keys.rs`). Ввести «Primary»-модификатор:
   `fn primary(m: ModifiersState) -> bool { cfg!(target_os = "macos") ? m.super_key() : m.control_key() }`.
   Применить к сочетаниям копирования/вставки/выделения, поиску, настройкам (Cmd+,), закрытию окна
   (Cmd+W → скрыть в трей/закрыть), выходу (Cmd+Q → штатный выход с сохранением), перемотке
   (Cmd+стрелки не обязательно), переключению воспроизведения (пробел — без изменений).
   Учесть, что macOS перехватывает Cmd+Tab, Cmd+H, Cmd+M и т.п. — не дублировать.
5. **Скролл и колесо** (`gui/wheel.rs`). Убедиться, что `PixelDelta` на macOS не умножается на
   коэффициент строк (см. `wheel_px = None`), инерционная прокрутка трекпада работает плавно,
   горизонтальная прокрутка страницы альбома/плейлиста работает.
6. **Контекстные меню** (`gui/menus.rs`). Проверить отрисовку и закрытие меню по клику вне,
   то, что Slint-меню не конфликтует с системными. Нативные `NSMenu` не обязательны.
7. **Retina/HiDPI.** Проверить чёткость шрифтов и обложек при `scale_factor = 2.0`,
   отсутствие размытых иконок, корректный размер окна в логических пикселях при первом запуске.
8. **Вход по коду.** `open_url("https://ya.ru/device")` → Safari/Chrome; код копируется в буфер
   (Cmd+C в поле кода). Проверить `hostname()` в запросе устройства (отправляется на сервер при
   логине через `device_code`).
9. **Второй экземпляр.** Запуск бинарника из терминала дважды: второй должен разбудить первый и
   завершиться. Запуск `.app` из Finder, когда уже запущен, — LaunchServices активирует первое
   приложение; проверить, что окно показывается (в том числе, если оно скрыто).
10. **`--tray` и запуск скрытым.** Автозапуск стартует с `--tray`: окно не показывается, иконка в
    меню-баре есть. Иконка в Dock при этом остаётся — зафиксировать как ожидаемое поведение
    (либо скрывать через `NSApp.setActivationPolicy(.Accessory)` при старте в трее и возвращать
    `.Regular` при показе окна — решить на этапе реализации, с тестом).
11. **Рефокус.** Клик по иконке в Dock и по трею возвращает окно на передний план (активация
    приложения, см. `raise`).

### Этап 5. Обновления и автозапуск (1.5–3 дня)

Модуль `src/platform/update.rs` сейчас целиком про `.exe`; разделить по ОС:

- Windows — текущая логика без изменений.
- macOS:
  1. **Проверка обновлений** — та же `yamusic_core::update::check(APP)`. В `AppInfo` добавить
     поля/выбор ассета под macOS (или оставить общий `Release` и брать ссылку на `.dmg`/`.zip`).
  2. **MVP (обязательно):** при наличии новой версии показывать, как сейчас, сообщение и кнопку,
     открывающую страницу релиза (`sys::open_url(&r.page)`), либо прямую ссылку на `.dmg`.
  3. **Полное самообновление (желательно):** релизный артефакт `yamusic-rs-aarch64.app.zip` /
     `x86_64.app.zip` + SHA-256. Скачать, сверить длину и SHA-256 (как в Windows), распаковать во
     временный каталог (`/tmp`), снять `com.apple.quarantine` у нового бандла (или скачивать без
     флага — при обновлении из самой программы карантин не ставится, но проверить), закрыть
     старый процесс и заменить `/Applications/Yamusic-rs.app` (переименование старого бандла в
     `.old`, перенос нового, перезапуск с аргументом `--after-update`; при отсутствии прав
     записи — открыть dmg и попросить перенести вручную). Не забыть удалить `.old` через
     несколько секунд после старта.
  4. Критично: подпись и нотаризация остаются валидными, т.к. заменяется весь бандл целиком;
     проверить `codesign --verify --deep --strict` после установки.
- **Автозапуск** — plist LaunchAgent (этап 1), плюс обновление пути при обновлении/перемещении
  бандла (`refresh_autostart` при старте).
- **`--after-update`** — оставить ожидание закрытия старого процесса (как в `main.rs`, 15 секунд).

### Этап 6. Упаковка `.app` и `.dmg` (2–3 дня)

1. **Иконка** `icons/app.icns` (или `packaging/macos/AppIcon.icns`). Собрать через `iconutil`
   из `.iconset` (16, 32, 64, 128, 256, 512, 1024 PNG; использовать существующие
   `packaging/icons/*.png`, недостающие размеры сгенерировать из исходников `icons/`).
   Скрипт `tools/macos.sh` собирает `.icns` из PNG на macOS-раннере, если бинарник `.icns` не
   хранится в репозитории — решить в пользу хранения готового `.icns` (воспроизводимость).
2. **Структура бандла** (собирает `tools/macos.sh`):
   ```
   Yamusic-rs.app/Contents/
     Info.plist
     MacOS/yamusic-rs
     Resources/AppIcon.icns
   ```
   Имя бандла: `Yamusic-rs.app` (латиница для стабильных путей; отображаемое имя
   `CFBundleDisplayName` — «Яндекс Музыка RS»).
3. **`Info.plist`** (шаблон `packaging/macos/Info.plist`):
   - `CFBundleIdentifier` — `ru.yamusic-rs` (или `io.github.spolzermod.yamusic-rs`; должен
     совпадать с сервисом Keychain и именем LaunchAgent);
   - `CFBundleName` = `CFBundleDisplayName` = «Яндекс Музыка RS»;
   - `CFBundleExecutable` = `yamusic-rs`;
   - `CFBundleIconFile` = `AppIcon`;
   - `CFBundleShortVersionString` = версия из `Cargo.toml` (подставлять в скрипте);
   - `CFBundleVersion` = `CFBundleShortVersionString` + номер сборки (или версия);
   - `CFBundlePackageType` = `APPL`;
   - `CFBundleInfoDictionaryVersion` = `6.0`;
   - `CFBundleDevelopmentRegion` = `ru`;
   - `CFBundleLocalizations` = `[ru, en, uz, kk]`;
   - `LSMinimumSystemVersion` = `13.0` (уточнить по минимальной версии, поддерживаемой Slint/winit; 11/12 — проверить);
   - `LSApplicationCategoryType` = `public.app-category.music`;
   - `NSHighResolutionCapable` = `true`;
   - `NSPrincipalClass` = `NSApplication`;
   - `LSMultipleInstancesProhibited` = `true` (запрет запуска второй копии LaunchServices; сокет — дополнительно);
   - `NSHumanReadableCopyright` = «GPL-3.0-only. Неофициальный клиент, не связан с Яндексом».
   - Без `NSAppTransportSecurity` (только HTTPS), без privacy-ключей (микрофон/камера не нужны).
4. **Подпись.** `packaging/macos/entitlements.plist` (минимум: без sandbox; при необходимости
   `com.apple.security.network.client` для hardened runtime — обычно не требуется, но
   зафиксировать). Подпись:
   `codesign --force --deep --options runtime --timestamp --sign "Developer ID Application: <Team> (<TeamID>)" ...`
   (подпись `--deep` допустима для простого бандла из одного бинаря; для строгости подписать
   сначала бинарник, потом бандл). Проверка: `codesign --verify --deep --strict --verbose=2`,
   `spctl -a -t exec -vv`.
5. **Нотаризация.** `xcrun notarytool submit <archive> --keychain-profile ... --wait`,
   затем `xcrun stapler staple` для `.app` и `.dmg`; проверка `spctl -a -t open --context context:primary-signature`.
6. **DMG.** `hdiutil create` (формат UDZO) с содержимым: `Yamusic-rs.app` и симлинк на
   `/Applications` (drag-to-Applications). Фон и красивое окно — опционально (можно
   `create-dmg`). Подписать DMG (`codesign --sign "Developer ID Application: ..."`), нотаризовать
   и застаплить.
7. **Имя артефактов:** `yamusic-rs-arm64.dmg`, `yamusic-rs-x86_64.dmg` (и `*-app.zip` для
   самообновления). Универсальный бинарник (`lipo`) — опционально; проще два отдельных, как на
   Linux.
8. **Документация:** README.md (таблица «Где работает»: macOS 13+ Intel/Apple Silicon; раздел
   «Установка → macOS»: открыть DMG, перетащить в Applications, при первом запуске — разрешить
   в «Системных настройках → Конфиденциальность и безопасность» для неподписанных сборок или
   ничего не делать для подписанных), README.en.md, `SECURITY.md` (Keychain вместо DPAPI/Secret
   Service), `docs/ARCHITECTURE.md` (упомянуть `sys/macos.rs`, `tray_macos.rs`,
   `nowplaying.rs`).
9. **Необязательно:** Homebrew cask (`brew install --cask yamusic-rs`) в отдельном tap.

### Этап 7. CI/CD (1–2 дня)

В `.github/workflows/build.yml` добавить job `macos`:

1. Матрица/два job'а: `macos-14` (arm64) и `macos-15-intel` (x86_64) — точные названия раннеров
   актуальны на момент реализации; альтернатива — один `macos-14` с кросс-сборкой
   `cargo build --target x86_64-apple-darwin` (Skia-бинарники под оба таргета есть).
2. Шаги:
   - `actions/checkout`, `dtolnay/rust-toolchain@stable` (+ `components: clippy`, `targets`),
     `Swatinem/rust-cache@v2`;
   - на одном из job'ов — `cargo clippy --release --all-targets -- -D warnings`, `cargo test --release`;
   - `cargo build --release`;
   - `tools/macos.sh` — собрать `.app`, подпись/нотаризация/stapling/сборка `.dmg` (для
     push/PR — ad-hoc подпись `codesign -s -` и `.dmg` без нотаризации, чтобы артефакт можно было
     проверить локально; для тегов — полный цикл);
   - `SHA-256` всех артефактов в лог;
   - `upload-artifact` (`archive: false`) — `yamusic-rs-arm64.dmg`, `yamusic-rs-x86_64.dmg`
     (и zip для обновления).
3. Секреты репозитория: `MACOS_CERT_P12` (base64), `MACOS_CERT_PASSWORD`, `MACOS_TEAM_ID`,
   `MACOS_KEYCHAIN_PASSWORD`, ключ App Store Connect (`APPLE_API_KEY_ID`, `APPLE_API_ISSUER`,
   `APPLE_API_KEY` или `APPLE_ID`+`APPLE_APP_PASSWORD`). В PR из форков секретов нет — полный
   цикл подписи/нотаризации должен корректно пропускаться (`if: startswith(github.ref, 'refs/tags/v')`).
   В шаге подписи — импорт сертификата во временную связку ключей и её удаление в `always()`.
4. В job `release`: `needs: [windows, linux, linux-arm64, android, macos]`; артефакты уже
   подхватятся `download-artifact dist/*`.
5. Проверка воспроизводимости: как для Windows/Linux, зафиксировать SHA-256; проверить, что
   повторная сборка того же тега даёт совпадающий (насколько позволяет подпись/нотаризация —
   как минимум бинарник до подписи).

### Этап 8. Тестирование и приёмка (2–3 дня)

Unit-тесты (`cargo test`), закрывающие новую платформенную логику:

- нормализация `preferred_languages` (`ru-RU` → `ru`, `en-US` → `en`, пустой список);
- путь сокета/сохранение и разбор LaunchAgent plist;
- `secret` на macOS (интеграционный тест под `#[cfg(target_os = "macos")]`, может требовать
  доступ к Keychain — пометить `#[ignore]`, запускать вручную);
- пути `config_base`/`cache_base`/`music_dir` (под `$HOME` в тестовом окружении);
- `wheel_px` на macOS = `None`.

Ручной чек-лист (прогнать на Apple Silicon и Intel, macOS 13/14/15):

| # | Проверка | Ожидание |
| :--- | :--- | :--- |
| 1 | Запуск `.app` из Finder на чистой системе (без Xcode/brew) | окно открывается |
| 2 | Первый запуск: вход по коду через `open_url` → браузер | код принимается, вход выполнен |
| 3 | Токен в Keychain; перезапуск приложения | вход сохранён, токен не в `config.json` |
| 4 | Отзыв токена / смена аккаунта | корректный выход, повторный вход |
| 5 | Воспроизведение трека, пауза, перемотка, громкость, эквалайзер | звук через CoreAudio |
| 6 | «Моя волна», коллекция, поиск, подкасты/книги, история | всё работает |
| 7 | Скачивание трека в `~/Music/Яндекс Музыка` | файл с тегами и обложкой |
| 8 | Переключение трека с медиаклавиш / из «Сейчас играет» (Control Center) | команды доходят, метаданные и обложка отображаются |
| 9 | Иконка в меню-баре: показать/скрыть, play/pause, next/prev, выход, ссылки | работает, иконка адаптируется к теме |
| 10 | Мини-плеер: перетаскивание, границы экрана, Dock/меню-бар, закрытие | не уезжает под Dock, drag работает |
| 11 | Полноэкранный режим и полноэкранный плеер с текстом | вход/выход, текст прокручивается |
| 12 | Светлая/тёмная тема, смена темы в «Системных настройках» на лету | интерфейс обновляется |
| 13 | Retina и внешний монитор с другим масштабом | чётко, размеры корректны |
| 14 | Cmd+C/V/A/Z, Cmd+, (настройки), Cmd+W, Cmd+Q, пробел, стрелки | работают как ожидается |
| 15 | Второй запуск (терминал и Finder) | второй экземпляр не появляется, окно первого активируется |
| 16 | Автозапуск с `--tray`: включить, перелогиниться | стартует скрытым, иконка в меню-баре |
| 17 | Автозапуск выключить | plist удалён, не стартует |
| 18 | Discord RPC (включён в настройках) | статус «Слушает …» |
| 19 | Проверка обновлений (подменить версию/тег) | сообщение, ссылка/обновление |
| 20 | DMG: открыть, перетащить, запустить | Gatekeeper не ругается (подписанная сборка) |
| 21 | `codesign --verify --deep --strict`, `spctl -a -t exec -vv` | pass / accepted |
| 22 | Память и процессор через Мониторинг системы (сравнить с официальным клиентом) | сопоставимо с Linux/Windows-метриками |

## 4. Матрица возможностей по ОС

| Возможность | Windows | Linux | macOS |
| :--- | :--- | :--- | :--- |
| Окно Slint + Skia software | да | да | да |
| Кастомный заголовок | да | да | системный заголовок (Normal), borderless (мини) |
| Трей | панель задач | StatusNotifierItem | меню-бар (NSStatusItem) |
| Медиа-интеграция | SMTC | MPRIS | Now Playing + MPRemoteCommandCenter |
| Токен | DPAPI | Secret Service | Keychain |
| Автозапуск | реестр | `.desktop` в autostart | LaunchAgent plist |
| Самообновление | подмена exe | — | MVP: ссылка на релиз; полное: замена `.app` |
| Диалоги выбора файлов | Win32 | zenity/kdialog | NSOpenPanel (rfd) |
| Превью панели задач | да | — | — |
| Discord RPC | да | да | да (проверить) |

## 5. Риски и их снятие

| Риск | Вероятность | Решение |
| :--- | :--- | :--- |
| Skia/Slint не собирается или падает на macOS (патченые `vendor/*`, software-рендерер) | средняя | проверить на этапе 0; при проблеме — собрать с `skia` фичами из Slint, не использовать `vendor`-патчи для macOS (условная подмена через `[patch]` невозможна — проверить приоритет) |
| `set_decorations(false)` + `start_move` не работают для мини-плеера | средняя | `winit::Window::drag_window()`; fallback — системный заголовок и у мини-плеера, либо ручной drag через `NSWindow` |
| нотаризация требует Apple Developer Program (99 $/год) | высокая | без сертификата — ad-hoc и инструкция «Открыть в любом случае» в README, как для Windows SmartScreen; полный цикл включается при наличии секретов |
| Gatekeeper блокирует неподписанные сборки | высокая | документировать обход (`xattr -dr com.apple.quarantine` / «Системные настройки → Конфиденциальность и безопасность») |
| самообновление .app требует прав на `/Applications` | средняя | при ошибке — открыть dmg и попросить перенести; MVP — только уведомление |
| `is_minimized`/`is_maximized` недоступны через Slint/winit | средняя | хранить состояние в модуле по событиям окна; для максимизации на macOS считать `false` |
| Keychain в CI/тестах недоступен | низкая | `#[ignore]` для интеграционного теста, ручная проверка |
| размер бандла из-за Skia | низкая | замерить; при необходимости оставить один универсальный/раздельные артефакты, не тянуть лишние фичи |
| macOS 12/13 не поддерживается текущим toolchain/Slint | низкая | зафиксировать `LSMinimumSystemVersion` по результатам проверки |

## 6. Оценка трудозатрат

| Этап | Дни |
| :--- | ---: |
| 0. Сборка «как есть» и каркас | 0.5–1 |
| 1. `sys/macos.rs` | 3–5 |
| 2. Keychain | 1–2 |
| 3. Трей, Now Playing, Discord | 3–4 |
| 4. Окно, ввод, UX | 2–3 |
| 5. Обновления и автозапуск | 1.5–3 |
| 6. Упаковка и подпись | 2–3 |
| 7. CI/CD | 1–2 |
| 8. Тестирование и приёмка | 2–3 |
| **Итого** | **16–26** |

Минимальный объём (MVP без полного самообновления, без подписи/нотаризации, без Now Playing) —
около 8–12 дней.

## 7. Definition of Done

- `cargo build --release` на `aarch64-apple-darwin` и `x86_64-apple-darwin`;
  `cargo clippy --release --all-targets -- -D warnings` и `cargo test --release` проходят.
- `.app` запускается на чистой macOS без установленных инструментов разработки.
- Вход по коду, хранение токена в Keychain, перезапуск сохраняет сессию.
- Воспроизведение, «Моя волна», коллекция, поиск, скачивание, эквалайзер, полноэкранный плеер
  с текстом, мини-плеер работают.
- Трей в меню-баре, Now Playing/медиаклавиши, Discord RPC, автозапуск, уведомление об обновлениях.
- `.dmg` (arm64 и x86_64) собирается в CI, для тегов — подписан и нотаризован, прикреплён к релизу
  вместе с остальными платформами; SHA-256 печатается в логе.
- README (ru/en), `SECURITY.md`, `docs/ARCHITECTURE.md` обновлены.
- Пройден ручной чек-лист из раздела 8 на Apple Silicon и Intel.
