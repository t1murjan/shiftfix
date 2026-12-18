//! Откуда брать выделение (PRIMARY):
//!
//! - Wayland с протоколом data-control (KDE, Hyprland, Sway…) — wl-clipboard;
//! - X11 и Wayland без data-control (GNOME) — через X-сервер или XWayland, xclip.
//!
//! Здесь — выбор источника и поток слежения; чтение и вставка — в `wayland.rs`
//! и `x11.rs`, общее для вставки через буфер обмена — в `clipboard.rs`.
//!
//! Выбор делается на ходу и пересматривается, если сеанс сменился: служба
//! может стартовать раньше сеанса или пережить его перезапуск.

mod accessibility;
mod clipboard;
pub(crate) use clipboard::ClipboardNotPreservable;
mod compat;
pub(crate) mod wayland;
pub mod x11;

pub(crate) use accessibility::{
    warm_word_focus, word_focus, word_focus_cached, word_matches, word_suffix_matches,
};

#[cfg(test)]
pub(crate) use accessibility::unique_occurrence;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::config::Config;
use crate::engine::{Keys, Selection, TerminalInput};
use crate::sys::wayland as compositor;
use crate::sys::{env, paths, proc};
use compat::{ActiveWindow, GuardedKeys, Terminal};
use wayland::WlClipboard;
use x11::XClipboard;

/// Событие слежения за выделением для службы.
pub enum Event {
    /// Слежение: `Ok(чем)` — работает, иначе причина, почему нет.
    Watch(Result<&'static str, String>),
    /// PRIMARY изменился; размер нового выделения в байтах. X11 размера не
    /// знает и шлёт 1 (непустое) или 0. Движку важно только, пустое ли.
    Primary(usize),
}

/// Источник выделения.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Source {
    None,
    Wayland,
    X11,
}

/// Какой источник выделения сейчас работает (его выставляет поток слежения).
#[derive(Clone, Default)]
pub(crate) struct Active {
    source: Arc<AtomicU8>,
    primary_revision: Arc<AtomicU64>,
}

impl Active {
    fn set(&self, source: Source) {
        self.source.store(source as u8, Ordering::Relaxed);
    }

    fn get(&self) -> Source {
        match self.source.load(Ordering::Relaxed) {
            1 => Source::Wayland,
            2 => Source::X11,
            _ => Source::None,
        }
    }
}

/// Чтение PRIMARY и резервное чтение через обычный буфер обмена.
pub(crate) struct AutoSelection {
    active: Active,
    wayland: WlClipboard,
    x11: XClipboard,
    target: Option<FixTarget>,
    before_drag: Option<(Source, u64)>,
    notify: bool,
    protect_clipboard: bool,
}

struct FixTarget {
    source: Source,
    window: Option<ActiveWindow>,
}

impl AutoSelection {
    fn primary(&mut self, source: Source) -> Option<String> {
        match source {
            Source::Wayland => self.wayland.read_primary(),
            Source::X11 => self.x11.read_primary(),
            Source::None => None,
        }
    }

    fn read_with_focus(
        &mut self,
        keys: &mut dyn Keys,
        primary_valid: bool,
        allow_copy: bool,
        window: Option<ActiveWindow>,
    ) -> Result<Option<(String, bool)>> {
        let mut source = self.active.get();
        let terminal = window.as_ref().and_then(|window| window.terminal);
        let mut text = primary_valid
            .then(|| self.primary(source))
            .flatten()
            .filter(|text| !text.is_empty());

        if text.is_none()
            && allow_copy
            && let Some(shortcut) = compat::copy_shortcut(terminal)
        {
            if source == Source::None {
                source = choose_clipboard(&Facts::gather());
            }
            if let Some(window) = &window {
                window.check()?;
            }
            let mut keys = GuardedKeys {
                keys,
                window: window.as_ref(),
            };
            text = match source {
                Source::Wayland => clipboard::copy_selection(&self.wayland, &mut keys, shortcut)?,
                Source::X11 => clipboard::copy_selection(&self.x11, &mut keys, shortcut)?,
                Source::None => None,
            };
        }

        let Some(text) = text else { return Ok(None) };
        self.target = Some(FixTarget { source, window });
        Ok(Some((text, terminal.is_some())))
    }

    fn clipboard_text(&self, source: Source) -> Option<String> {
        match source {
            Source::Wayland => clipboard::plain_text(&self.wayland),
            Source::X11 => clipboard::plain_text(&self.x11),
            Source::None => None,
        }
    }

    fn result_source(&self) -> Source {
        self.target
            .as_ref()
            .map_or_else(|| self.active.get(), |target| target.source)
    }

    fn focused_window(&self) -> Option<&ActiveWindow> {
        self.target
            .as_ref()
            .and_then(|target| target.window.as_ref())
    }
}

fn fingerprint(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

pub(crate) fn focused_terminal_input() -> Option<TerminalInput> {
    ActiveWindow::current()?.terminal_input()
}

impl Selection for AutoSelection {
    fn primary_word_window(&self) -> Option<(u64, u32)> {
        if self.active.get() != Source::Wayland {
            return None;
        }
        compat::primary_word_window()
    }

    fn primary_revision(&self) -> u64 {
        self.active.primary_revision.load(Ordering::Relaxed)
    }

    fn terminal_input(&self) -> Option<TerminalInput> {
        focused_terminal_input()
    }

    fn before_drag(&mut self) {
        // Не храним содержимое прежнего буфера обмена.
        let source = self.active.get();
        self.before_drag = self
            .clipboard_text(source)
            .map(|text| (source, fingerprint(&text)));
    }

    fn auto_copied_text(&mut self) -> Option<String> {
        let (source, previous) = self.before_drag.take()?;
        if source != self.active.get() {
            return None;
        }
        let text = self.clipboard_text(source)?;
        (!text.is_empty() && fingerprint(&text) != previous).then_some(text)
    }

    fn read_primary(&mut self) -> Option<String> {
        self.primary(self.active.get())
    }

    fn read_for_fix(
        &mut self,
        keys: &mut dyn Keys,
        primary_valid: bool,
        allow_copy: bool,
    ) -> Result<Option<(String, bool)>> {
        self.target = None;
        if !primary_valid && !allow_copy {
            return Ok(None);
        }
        self.read_with_focus(keys, primary_valid, allow_copy, ActiveWindow::current())
    }

    fn check_focus(&self) -> Result<()> {
        self.focused_window().map_or(Ok(()), ActiveWindow::check)
    }

    fn copy_result(&mut self, text: &str) -> Result<()> {
        self.check_focus()?;
        match self.result_source() {
            Source::Wayland => clipboard::copy_result(&self.wayland, text, self.protect_clipboard)?,
            Source::X11 => clipboard::copy_result(&self.x11, text, self.protect_clipboard)?,
            Source::None => bail!("буфер обмена сейчас недоступен"),
        }
        if self.notify {
            let message = match self.focused_window().and_then(|window| window.terminal) {
                Some(Terminal::Standard) => {
                    "Исправленный текст в буфере обмена. Вставьте через Ctrl+Shift+V"
                }
                _ => "Исправленный текст в буфере обмена",
            };
            proc::notify(message, &[]);
        }
        Ok(())
    }

    fn check_typing_fallback(&self) -> Result<()> {
        self.focused_window()
            .context("фокус окна не подтверждён")?
            .check()
    }

    fn paste(&mut self, text: &str, keys: &mut dyn Keys) -> Result<()> {
        self.check_focus()?;
        let source = self.result_source();
        let window = self
            .target
            .as_ref()
            .and_then(|target| target.window.as_ref());
        let mut keys = GuardedKeys { keys, window };
        match source {
            Source::Wayland => self.wayland.paste(text, &mut keys),
            Source::X11 => self.x11.paste(text, &mut keys),
            Source::None => bail!("выделение сейчас недоступно"),
        }
    }
}

/// `None`, если исправление выделения выключено в настройках.
pub(crate) fn make(cfg: &Config, active: &Active) -> Option<Box<dyn Selection>> {
    cfg.selection.then(|| {
        Box::new(AutoSelection {
            active: active.clone(),
            wayland: WlClipboard::new(cfg, "wl-paste", "wl-copy"),
            x11: XClipboard::new(cfg, "xclip"),
            target: None,
            before_drag: None,
            notify: cfg.notify,
            protect_clipboard: cfg.restore_clipboard,
        }) as Box<dyn Selection>
    })
}

/// Чем следить за выделением в этом сеансе.
#[derive(Debug, PartialEq, Eq)]
pub enum Choice {
    Wayland,
    X11,
    /// Пока нельзя: причина и через сколько секунд проверить снова.
    Wait(String, u64),
}

/// Что известно о сеансе для выбора.
struct Facts {
    wayland: bool,
    /// Есть ли у композитора Wayland data-control; `None` — он не отвечает.
    data_control: Option<bool>,
    wl_clipboard: bool,
    x11: bool,
    xclip: bool,
}

impl Facts {
    fn gather() -> Facts {
        let wayland = env::wayland_display().is_some();
        Facts {
            wayland,
            data_control: if wayland {
                compositor::data_control()
            } else {
                None
            },
            wl_clipboard: paths::in_path("wl-paste") && paths::in_path("wl-copy"),
            x11: env::x11_display().is_some(),
            xclip: paths::in_path("xclip"),
        }
    }
}

pub fn decide() -> Choice {
    choose(&Facts::gather())
}

fn choose(f: &Facts) -> Choice {
    let (x11, xclip) = (f.x11, f.xclip);
    if f.wayland {
        match f.data_control {
            Some(true) if f.wl_clipboard => return Choice::Wayland,
            Some(true) if x11 && xclip => return Choice::X11,
            Some(true) => return Choice::Wait("не установлен wl-clipboard".into(), 30),
            None => return Choice::Wait("нет связи с композитором Wayland".into(), 5),
            Some(false) => {}
        }
        // GNOME и другие композиторы без data-control: выделение видно через XWayland.
        return match (x11, xclip) {
            (true, true) => Choice::X11,
            (true, false) => Choice::Wait(
                "композитор не даёт следить за выделением — установите xclip, \
                 тогда оно будет браться через XWayland"
                    .into(),
                30,
            ),
            (false, _) => Choice::Wait(
                "композитор не даёт следить за выделением (нет data-control), а XWayland нет"
                    .into(),
                30,
            ),
        };
    }
    match (x11, xclip) {
        (true, true) => Choice::X11,
        (true, false) => Choice::Wait("не установлен xclip".into(), 30),
        (false, _) => Choice::Wait("нет графического сеанса".into(), 5),
    }
}

fn choose_clipboard(f: &Facts) -> Source {
    match choose(f) {
        Choice::Wayland => Source::Wayland,
        Choice::X11 => Source::X11,
        Choice::Wait(_, _) if f.x11 && f.xclip => Source::X11,
        Choice::Wait(_, _) if f.wayland && f.wl_clipboard => Source::Wayland,
        Choice::Wait(_, _) => Source::None,
    }
}

/// Поток слежения за выделением. Когда значение выброшено (исправление
/// выделения выключили), поток останавливается — при следующем изменении
/// выделения или следующей проверке сеанса.
pub(crate) struct Watcher {
    stop: Arc<AtomicBool>,
    active: Active,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.active.set(Source::None);
    }
}

/// `send` — куда отдавать события; `false` от неё — получателя больше нет.
pub(crate) fn spawn_watcher(
    send: impl Fn(Event) -> bool + Send + 'static,
    active: Active,
) -> Option<Watcher> {
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = Watcher {
        stop: Arc::clone(&stop),
        active: active.clone(),
    };
    let spawned = thread::Builder::new()
        .name("selection".into())
        .spawn(move || run(&send, &active, &stop));
    match spawned {
        Ok(_) => Some(watcher),
        Err(err) => {
            log::warn!("поток слежения за выделением не запустился: {err}");
            None
        }
    }
}

fn run(send: &dyn Fn(Event) -> bool, active: &Active, stop: &AtomicBool) {
    let stopped = || stop.load(Ordering::Relaxed);
    let mut failures = 0u32;
    while !stopped() {
        let started = Instant::now();
        let watched = match decide() {
            Choice::Wait(reason, secs) => {
                if stopped() || !send(Event::Watch(Err(reason))) {
                    return;
                }
                thread::sleep(Duration::from_secs(secs));
                continue;
            }
            Choice::Wayland => {
                active.set(Source::Wayland);
                wayland::watch(
                    &|event| {
                        if matches!(event, Event::Primary(n) if n > 0) {
                            active.primary_revision.fetch_add(1, Ordering::Relaxed);
                        }
                        send(event)
                    },
                    stop,
                    "wl-paste",
                )
            }
            Choice::X11 => {
                active.set(Source::X11);
                x11::watch(send, stop).context("X11")
            }
        };
        if stopped() {
            return; // источник уже сброшен, а новый поток мог выставить свой
        }
        active.set(Source::None);
        let Err(err) = watched else {
            return; // служба завершается
        };
        if !send(Event::Watch(Err(format!("{err:#}")))) {
            return;
        }
        // Слежение работало и оборвалось (перезапуск композитора) — пробуем снова,
        // при повторных сбоях всё реже.
        if started.elapsed() > Duration::from_secs(30) {
            failures = 0;
        }
        failures += 1;
        let secs = 2u64.saturating_pow(failures.min(6)).min(60);
        thread::sleep(Duration::from_secs(secs));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use evdev::KeyCode;

    use super::*;
    use crate::keys::Stroke;
    use crate::testutil::{TempDir, write_script};

    struct CopyApp<'a> {
        dir: &'a Path,
        shortcut: Option<Vec<KeyCode>>,
    }

    impl Keys for CopyApp<'_> {
        fn backspace(&mut self, _: usize) -> Result<()> {
            panic!("неожиданный Backspace");
        }

        fn type_strokes(&mut self, _: &[Stroke]) -> Result<()> {
            panic!("неожиданный набор");
        }

        fn combo(&mut self, keys: &[KeyCode]) -> Result<()> {
            assert!(self.shortcut.replace(keys.to_vec()).is_none());
            fs::write(self.dir.join("clip"), "Ghbdtn")?;
            fs::write(self.dir.join("clip.types"), clipboard::UTF8)?;
            Ok(())
        }

        fn chord(&mut self, _: &[KeyCode], _: KeyCode, _: usize) -> Result<()> {
            panic!("неожиданное сочетание клавиш");
        }
    }

    fn selection(dir: &Path) -> AutoSelection {
        let active = Active::default();
        active.set(Source::Wayland);
        AutoSelection {
            active,
            wayland: wayland::tests::clipboard(dir),
            x11: XClipboard::new(&Config::default(), "xclip"),
            target: None,
            before_drag: None,
            notify: false,
            protect_clipboard: true,
        }
    }

    fn focus(dir: &Path, window: &str) -> String {
        fs::write(dir.join("focused"), window).unwrap();
        write_script(
            dir,
            "hyprctl",
            r#"[ "$1 $2" = "-j activewindow" ] && cat "$(dirname "$0")/focused""#,
        )
    }

    #[test]
    fn reads_primary_before_trying_copy() {
        let dir = TempDir::new("selection-primary");
        let mut selection = selection(&dir);
        let hyprctl = focus(
            &dir,
            r#"{"address":"0x11","class":"","initialClass":"Kitty"}"#,
        );
        let mut keys = CopyApp {
            dir: &dir,
            shortcut: None,
        };
        fs::write(dir.join("primary"), "Ghbdtn").unwrap();
        fs::write(dir.join("primary.types"), clipboard::UTF8).unwrap();
        let read =
            selection.read_with_focus(&mut keys, true, true, ActiveWindow::hyprland(&hyprctl));
        assert_eq!(read.unwrap(), Some(("Ghbdtn".into(), true)));
        assert!(keys.shortcut.is_none());
    }

    #[test]
    fn copies_after_selection_gesture_without_focus_metadata() {
        let dir = TempDir::new("selection-copy");
        let mut selection = selection(&dir);
        let mut keys = CopyApp {
            dir: &dir,
            shortcut: None,
        };
        assert!(
            selection
                .read_for_fix(&mut keys, false, false)
                .unwrap()
                .is_none()
        );
        assert!(
            selection
                .read_with_focus(&mut keys, true, false, None)
                .unwrap()
                .is_none()
        );
        assert!(keys.shortcut.is_none());

        fs::write(dir.join("clip"), "прежний текст").unwrap();
        fs::write(dir.join("clip.types"), clipboard::UTF8).unwrap();
        assert_eq!(
            selection
                .read_with_focus(&mut keys, false, true, None)
                .unwrap(),
            Some(("Ghbdtn".into(), false)),
        );
        assert_eq!(
            keys.shortcut.unwrap(),
            [KeyCode::KEY_LEFTCTRL, KeyCode::KEY_INSERT]
        );
        assert_eq!(
            fs::read_to_string(dir.join("clip")).unwrap(),
            "прежний текст"
        );
    }

    #[test]
    fn auto_copy_requires_a_fresh_change_on_the_same_clipboard() {
        let dir = TempDir::new("selection-auto-copy");
        let mut selection = selection(&dir);
        fs::write(dir.join("clip.types"), clipboard::UTF8).unwrap();
        let clip = dir.join("clip");
        fs::write(&clip, "старый").unwrap();
        selection.before_drag();
        assert_eq!(selection.auto_copied_text(), None);
        selection.before_drag();
        fs::write(&clip, "новый").unwrap();
        assert_eq!(selection.auto_copied_text().as_deref(), Some("новый"));
        assert_eq!(selection.auto_copied_text(), None);
        selection.before_drag();
        selection.active.set(Source::None);
        fs::write(&clip, "другой").unwrap();
        assert_eq!(selection.auto_copied_text(), None);
    }

    #[test]
    fn copies_result_only_for_the_focused_terminal() {
        let dir = TempDir::new("selection-terminal");
        let mut selection = selection(&dir);
        let hyprctl = focus(
            &dir,
            r#"{"address":"0x11","class":"com.mitchellh.ghostty"}"#,
        );
        let mut keys = CopyApp {
            dir: &dir,
            shortcut: None,
        };
        assert_eq!(
            selection
                .read_with_focus(&mut keys, false, true, ActiveWindow::hyprland(&hyprctl))
                .unwrap(),
            Some(("Ghbdtn".into(), true)),
        );
        assert_eq!(
            keys.shortcut.take().unwrap(),
            [
                KeyCode::KEY_LEFTCTRL,
                KeyCode::KEY_LEFTSHIFT,
                KeyCode::KEY_C
            ],
        );
        assert!(!dir.join("clip").exists());

        selection.active.set(Source::None);
        selection.copy_result("Привет").unwrap();
        fs::write(
            dir.join("focused"),
            r#"{"address":"0x12","class":"com.mitchellh.ghostty"}"#,
        )
        .unwrap();
        assert!(selection.check_focus().is_err());
        assert!(selection.copy_result("пропустить").is_err());
        assert!(selection.paste("пропустить", &mut keys).is_err());
        assert!(keys.shortcut.is_none());
        assert_eq!(fs::read_to_string(dir.join("clip")).unwrap(), "Привет");
    }

    #[test]
    fn uses_clipboard_without_a_primary_watcher() {
        let wayland = Facts {
            wayland: true,
            data_control: Some(false),
            wl_clipboard: true,
            x11: false,
            xclip: false,
        };
        assert!(matches!(choose(&wayland), Choice::Wait(_, _)));
        assert!(choose_clipboard(&wayland) == Source::Wayland);
        let xwayland = Facts {
            data_control: None,
            x11: true,
            xclip: true,
            ..wayland
        };
        assert!(matches!(choose(&xwayland), Choice::Wait(_, _)));
        assert!(choose_clipboard(&xwayland) == Source::X11);
    }

    #[test]
    fn chooses_source() {
        let kde = Facts {
            wayland: true,
            data_control: Some(true),
            wl_clipboard: true,
            x11: true,
            xclip: true,
        };
        let pick = |change: &dyn Fn(&mut Facts)| {
            let mut f = Facts { ..kde };
            change(&mut f);
            match choose(&f) {
                Choice::Wait(_, secs) => format!("ждать {secs}"),
                choice => format!("{choice:?}"),
            }
        };
        assert_eq!(pick(&|_| {}), "Wayland");
        assert_eq!(pick(&|f| f.wl_clipboard = false), "X11");
        assert_eq!(
            pick(&|f| {
                f.wl_clipboard = false;
                f.xclip = false;
            }),
            "ждать 30"
        );
        assert_eq!(pick(&|f| f.data_control = None), "ждать 5");
        // GNOME: без data-control — через XWayland, если есть xclip.
        assert_eq!(pick(&|f| f.data_control = Some(false)), "X11");
        assert_eq!(
            pick(&|f| {
                f.data_control = Some(false);
                f.xclip = false;
            }),
            "ждать 30"
        );
        assert_eq!(
            pick(&|f| {
                f.data_control = Some(false);
                f.x11 = false;
            }),
            "ждать 30"
        );
        // X11 без Wayland.
        let x11 = |f: &mut Facts| {
            f.wayland = false;
            f.data_control = None;
        };
        assert_eq!(pick(&x11), "X11");
        assert_eq!(
            pick(&|f| {
                x11(f);
                f.xclip = false;
            }),
            "ждать 30"
        );
        assert_eq!(
            pick(&|f| {
                x11(f);
                f.x11 = false;
            }),
            "ждать 5"
        );
    }
}
