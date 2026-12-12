//! Общее для вставки через буфер обмена — и через wl-clipboard, и через xclip.
//!
//! Перед вставкой буфер обмена сохраняется и потом возвращается. Вернуть
//! можно только один формат, поэтому он выбирается с умом: пароли из
//! менеджера паролей не возвращаются вовсе (иначе они попадут в историю
//! Klipper и подобных), скопированные файлы возвращаются как файлы.

use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use evdev::KeyCode;
use log::{debug, warn};

use crate::config::Config;
use crate::engine::Keys;
use crate::sys::env;

pub(super) const TEXT_TYPES: [&str; 5] = [
    "text/plain;charset=utf-8",
    "utf8_string",
    "text/plain",
    "string",
    "text",
];
pub(super) const UTF8: &str = "text/plain;charset=utf-8";
/// Отметка менеджеров паролей (KeePassXC, Bitwarden…): не сохранять в истории.
const SECRET: &str = "x-kde-passwordmanagerhint";
/// Признаки скопированных файлов (Dolphin, Nautilus, Thunar…).
const FILE_MARKERS: [&str; 3] = [
    "x-special/gnome-copied-files",
    "application/x-kde4-urilist",
    "application/x-kde-cutselection",
];

/// Что вернуть в буфер обмена после вставки.
#[derive(Debug, PartialEq, Eq)]
enum Restore {
    /// Буфер был пуст или в нём пароль — очистить.
    Clear,
    /// Вернуть данные этого типа.
    Type(String),
}

/// Выбрать тип для возврата по списку типов буфера обмена.
fn restore_plan(types: &[String], gnome: bool) -> Restore {
    let find = |wanted: &str| types.iter().find(|t| t.eq_ignore_ascii_case(wanted));
    if find(SECRET).is_some() {
        return Restore::Clear;
    }
    if FILE_MARKERS.iter().any(|m| find(m).is_some()) {
        let preferred = if gnome {
            ["x-special/gnome-copied-files", "text/uri-list"]
        } else {
            ["text/uri-list", "x-special/gnome-copied-files"]
        };
        if let Some(t) = preferred.iter().find_map(|m| find(m)) {
            return Restore::Type(t.clone());
        }
    }
    let useful = |t: &&String| {
        let t = t.to_ascii_lowercase();
        // Служебные цели X11 — не данные.
        !matches!(
            t.as_str(),
            "targets" | "timestamp" | "multiple" | "save_targets" | "delete" | "insert_selection"
        )
    };
    TEXT_TYPES
        .iter()
        .find_map(|m| find(m))
        .or_else(|| find("image/png"))
        .or_else(|| types.iter().find(useful))
        .map_or(Restore::Clear, |t| Restore::Type(t.clone()))
}

/// Буфер обмена через внешнюю программу: wl-clipboard или xclip.
pub(super) trait Clipboard {
    /// Тип, в котором кладётся вставляемый текст.
    const TEXT: &str;
    /// Типы содержимого. Пустой список подтверждает пустой буфер, `None` —
    /// состояние буфера неизвестно.
    fn types(&self) -> Option<Vec<String>>;
    fn read(&self, mime: &str) -> Option<Vec<u8>>;
    fn copy(&self, data: &[u8], mime: &str) -> Result<()>;
    /// Очистить после вставки (буфер был пуст или в нём был пароль).
    fn clear(&self) -> Result<()>;
}

/// Скопировать выделение штатным сочетанием приложения и вернуть прежний буфер.
pub(super) fn copy_selection<C: Clipboard>(
    clip: &C,
    keys: &mut dyn Keys,
    shortcut: &[KeyCode],
) -> Result<Option<String>> {
    let Some((restore, original)) = read_copyable_text(clip) else {
        return Ok(None);
    };

    keys.combo(shortcut)?;
    let deadline = Instant::now() + Duration::from_millis(350);
    while Instant::now() < deadline {
        if let Some((copied_kind, copied)) = read_copyable_text(clip)
            && copied != original
        {
            // Некоторые приложения при отсутствии выделения копируют пустую строку.
            // Вернуть прежний текст можно, пока буфер всё ещё содержит эту строку.
            if copied.is_empty()
                && (copied_kind == Restore::Clear
                    || !read_copyable_text(clip)
                        .is_some_and(|(kind, text)| kind == copied_kind && text.is_empty()))
            {
                return Ok(None);
            }
            let data = original.as_bytes();
            restore_clipboard(clip, &restore, data)
                .context("не удалось вернуть прежний буфер обмена")?;
            // Следующая вставка должна сохранить исходный буфер, а не только что
            // скопированное выделение. wl-copy и xclip публикуют данные асинхронно.
            ensure!(
                wait_until(|| match &restore {
                    Restore::Clear => {
                        clip.types().is_some_and(|types| types.is_empty())
                            || clip.read(C::TEXT).is_some_and(|data| data.is_empty())
                    }
                    Restore::Type(mime) => clip.read(mime).as_deref() == Some(data),
                }),
                "прежний буфер обмена не вернулся вовремя"
            );
            return Ok((!copied.is_empty()).then_some(copied));
        }
        thread::sleep(
            Duration::from_millis(20).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
    Ok(None)
}

/// Обычный текст из буфера или пустая строка, если буфер заведомо пуст.
pub(super) fn plain_text<C: Clipboard>(clip: &C) -> Option<String> {
    read_copyable_text(clip).map(|(_, text)| text)
}

/// Запомнить формат и данные, только если буфер можно безопасно восстановить.
fn read_copyable_text<C: Clipboard>(clip: &C) -> Option<(Restore, String)> {
    let types = clip.types()?;
    if types.iter().any(|mime| {
        mime.eq_ignore_ascii_case(SECRET)
            || FILE_MARKERS
                .iter()
                .any(|marker| mime.eq_ignore_ascii_case(marker))
    }) {
        return None;
    }
    let plan = restore_plan(&types, false);
    let data = match &plan {
        Restore::Clear if types.is_empty() => String::new(),
        Restore::Type(mime)
            if TEXT_TYPES
                .iter()
                .any(|text| mime.eq_ignore_ascii_case(text)) =>
        {
            String::from_utf8(clip.read(mime)?).ok()?
        }
        Restore::Clear | Restore::Type(_) => return None,
    };
    Some((plan, data))
}

/// Положить исправленный текст в буфер обмена и дождаться его готовности.
pub(super) fn copy_result<C: Clipboard>(clip: &C, text: &str) -> Result<()> {
    let data = text.as_bytes();
    clip.copy(data, C::TEXT)?;
    wait_for_text(clip, data)
}

fn wait_for_text<C: Clipboard>(clip: &C, data: &[u8]) -> Result<()> {
    ensure!(
        wait_until(|| clip.read(C::TEXT).as_deref() == Some(data)),
        "буфер обмена не обновился вовремя"
    );
    Ok(())
}

/// Как вставлять: настройки из конфига.
pub(super) struct Paste {
    keys: Vec<KeyCode>,
    restore: bool,
    restore_delay: Duration,
}

impl Paste {
    pub fn new(cfg: &Config) -> Self {
        Paste {
            keys: cfg.paste_keys.clone(),
            restore: cfg.restore_clipboard,
            restore_delay: cfg.paste_restore,
        }
    }

    /// Положить текст в буфер обмена, нажать «вставить» и вернуть прежнее
    /// содержимое буфера.
    pub fn run<C: Clipboard>(&self, clip: &C, text: &str, keys: &mut dyn Keys) -> Result<()> {
        let saved = self.restore.then(|| {
            let plan = match clip.types() {
                None => Restore::Clear,
                Some(types) => restore_plan(&types, is_gnome()),
            };
            match plan {
                Restore::Type(mime) => match clip.read(&mime) {
                    Some(data) => (Restore::Type(mime), data),
                    None => (Restore::Clear, Vec::new()),
                },
                Restore::Clear => (Restore::Clear, Vec::new()),
            }
        });
        let data = text.as_bytes();
        clip.copy(data, C::TEXT)?;
        let pasted = wait_for_text(clip, data).and_then(|()| {
            let pasted = keys.combo(&self.keys);
            // Приложение забирает данные асинхронно.
            thread::sleep(self.restore_delay);
            pasted
        });
        // Вернуть буфер даже при ошибке нажатия, пока в нём ещё наш текст.
        // Ошибка возврата не отменяет уже выполненную вставку.
        if let Some((plan, original)) = saved
            && clip.read(C::TEXT).as_deref() == Some(data)
            && let Err(err) = restore_clipboard(clip, &plan, &original)
        {
            warn!("прежний буфер обмена не вернулся: {err:#}");
        }
        pasted
    }
}

fn restore_clipboard<C: Clipboard>(clip: &C, plan: &Restore, data: &[u8]) -> Result<()> {
    match plan {
        Restore::Clear => {
            debug!("возвращаю пустой буфер обмена");
            clip.clear()
        }
        Restore::Type(mime) => clip.copy(data, mime),
    }
}

fn is_gnome() -> bool {
    env::desktop().contains("gnome")
}

/// Подождать, пока буфер обмена действительно обновится: копирующая
/// программа уходит в фон раньше, чем композитор объявит новое содержимое.
fn wait_until(ready: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if ready() {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    false
}

#[cfg(test)]
pub(super) mod testing {
    use anyhow::Result;
    use evdev::KeyCode;

    use crate::engine::Keys;
    use crate::keys::Stroke;

    /// «Приложение»: на Ctrl+V читает буфер обмена — файл `clip` фальшивых
    /// wl-clipboard и xclip.
    pub struct App {
        pub dir: std::path::PathBuf,
        pub pasted: Vec<String>,
        /// Нажатие не проходит (uinput отказал).
        pub broken: bool,
    }

    impl App {
        pub fn new(dir: &std::path::Path) -> App {
            App {
                dir: dir.to_path_buf(),
                pasted: Vec::new(),
                broken: false,
            }
        }
    }

    impl Keys for App {
        fn backspace(&mut self, _: usize) -> Result<()> {
            Ok(())
        }
        fn type_strokes(&mut self, _: &[Stroke]) -> Result<()> {
            Ok(())
        }
        fn combo(&mut self, keys: &[KeyCode]) -> Result<()> {
            assert_eq!(keys, [KeyCode::KEY_LEFTCTRL, KeyCode::KEY_V]);
            anyhow::ensure!(!self.broken, "нажатие не прошло");
            self.pasted
                .push(std::fs::read_to_string(self.dir.join("clip"))?);
            Ok(())
        }
        fn chord(&mut self, _: &[KeyCode], _: KeyCode, _: usize) -> Result<()> {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;
    use crate::keys::Stroke;

    const COPY_SHORTCUT: [KeyCode; 2] = [KeyCode::KEY_LEFTCTRL, KeyCode::KEY_C];
    const PASTE_SHORTCUT: [KeyCode; 2] = [KeyCode::KEY_LEFTCTRL, KeyCode::KEY_V];

    struct Contents {
        types: Option<Vec<String>>,
        data: Option<Vec<u8>>,
    }

    struct FakeClipboard {
        contents: RefCell<Contents>,
        writes: RefCell<Vec<(String, Vec<u8>)>>,
        clears: Cell<usize>,
        publish_writes: bool,
        delay_next_write: Cell<bool>,
        pending: RefCell<Option<(String, Vec<u8>)>>,
    }

    impl FakeClipboard {
        fn new(mimes: Option<&[&str]>, text: Option<&str>) -> Self {
            Self {
                contents: RefCell::new(Contents {
                    types: mimes.map(types),
                    data: text.map(|text| text.as_bytes().to_vec()),
                }),
                writes: RefCell::default(),
                clears: Cell::default(),
                publish_writes: true,
                delay_next_write: Cell::default(),
                pending: RefCell::default(),
            }
        }

        fn publish(&self, mime: &str, data: &[u8]) {
            *self.contents.borrow_mut() = Contents {
                types: Some(types(&[mime])),
                data: Some(data.to_vec()),
            };
        }
    }

    impl Clipboard for FakeClipboard {
        const TEXT: &str = UTF8;

        fn types(&self) -> Option<Vec<String>> {
            self.contents.borrow().types.clone()
        }

        fn read(&self, mime: &str) -> Option<Vec<u8>> {
            let data = {
                let contents = self.contents.borrow();
                contents
                    .types
                    .as_ref()
                    .filter(|types| types.iter().any(|t| t == mime))
                    .and(contents.data.clone())
            };
            if let Some((mime, data)) = self.pending.borrow_mut().take() {
                self.publish(&mime, &data);
            }
            data
        }

        fn copy(&self, data: &[u8], mime: &str) -> Result<()> {
            self.writes.borrow_mut().push((mime.into(), data.to_vec()));
            if self.publish_writes {
                if self.delay_next_write.replace(false) {
                    *self.pending.borrow_mut() = Some((mime.into(), data.to_vec()));
                } else {
                    self.publish(mime, data);
                }
            }
            Ok(())
        }

        fn clear(&self) -> Result<()> {
            self.clears.set(self.clears.get() + 1);
            *self.contents.borrow_mut() = Contents {
                types: Some(Vec::new()),
                data: None,
            };
            Ok(())
        }
    }

    struct ShortcutKeys<F>([KeyCode; 2], F);

    impl<F: FnMut() -> Result<()>> Keys for ShortcutKeys<F> {
        fn backspace(&mut self, _: usize) -> Result<()> {
            unreachable!()
        }

        fn type_strokes(&mut self, _: &[Stroke]) -> Result<()> {
            unreachable!()
        }

        fn combo(&mut self, keys: &[KeyCode]) -> Result<()> {
            assert_eq!(keys, self.0);
            (self.1)()
        }

        fn chord(&mut self, _: &[KeyCode], _: KeyCode, _: usize) -> Result<()> {
            unreachable!()
        }
    }

    fn types(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn paste() -> Paste {
        Paste::new(&Config {
            paste_restore: Duration::ZERO,
            ..Config::default()
        })
    }

    #[test]
    fn chooses_what_to_restore() {
        // KeePassXC: пароль не возвращаем.
        let secret = types(&[UTF8, "text/plain", "x-kde-passwordManagerHint"]);
        assert_eq!(restore_plan(&secret, false), Restore::Clear);
        // Файлы из Dolphin — как файлы, а не как текст с путями.
        let dolphin = types(&[
            "application/x-kde4-urilist",
            "text/uri-list",
            UTF8,
            "text/plain",
        ]);
        assert_eq!(
            restore_plan(&dolphin, false),
            Restore::Type("text/uri-list".into())
        );
        let nautilus = types(&["x-special/gnome-copied-files", "text/uri-list", UTF8]);
        assert_eq!(
            restore_plan(&nautilus, true),
            Restore::Type("x-special/gnome-copied-files".into())
        );
        // Ссылка из браузера — это текст.
        let link = types(&["text/x-moz-url", "text/uri-list", "text/html", UTF8]);
        assert_eq!(restore_plan(&link, false), Restore::Type(UTF8.into()));
        // X11: служебные цели пропускаются.
        let x11 = types(&["TIMESTAMP", "TARGETS", "MULTIPLE", "UTF8_STRING", "STRING"]);
        assert_eq!(
            restore_plan(&x11, false),
            Restore::Type("UTF8_STRING".into())
        );
        let image = types(&["TARGETS", "image/bmp", "image/png"]);
        assert_eq!(
            restore_plan(&image, false),
            Restore::Type("image/png".into())
        );
        assert_eq!(restore_plan(&types(&["TARGETS"]), false), Restore::Clear);
        assert_eq!(restore_plan(&[], false), Restore::Clear);
    }

    #[test]
    fn plain_text_reads_text_and_confirmed_empty_clipboard() {
        let clip = FakeClipboard::new(Some(&["TARGETS", "UTF8_STRING"]), Some("оригинал"));
        assert_eq!(plain_text(&clip).as_deref(), Some("оригинал"));
        clip.publish(UTF8, b"");
        assert_eq!(plain_text(&clip).as_deref(), Some(""));
        clip.clear().unwrap();
        assert_eq!(plain_text(&clip).as_deref(), Some(""));
    }

    #[test]
    fn plain_text_ignores_protected_unsupported_and_unknown_data() {
        for mimes in [
            Some(&[UTF8, "X-KDE-PasswordManagerHint"][..]),
            Some(&[UTF8, "x-special/gnome-copied-files"]),
            Some(&["image/png"]),
            Some(&["TARGETS"]),
            None,
        ] {
            let clip = FakeClipboard::new(mimes, Some("данные"));
            assert_eq!(plain_text(&clip), None);
        }
        let clip = FakeClipboard::new(Some(&[UTF8]), None);
        assert_eq!(plain_text(&clip), None);
        clip.publish(UTF8, &[0xff]);
        assert_eq!(plain_text(&clip), None);
    }

    #[test]
    fn copy_selection_reads_changed_text_then_restores_original_format() {
        let clip = FakeClipboard::new(Some(&["UTF8_STRING"]), Some("оригинал"));
        let mut keys = ShortcutKeys(COPY_SHORTCUT, || {
            clip.publish(UTF8, b"Ghbdtn");
            Ok(())
        });

        let text = copy_selection(&clip, &mut keys, &COPY_SHORTCUT).unwrap();
        assert_eq!(text.as_deref(), Some("Ghbdtn"));
        assert_eq!(
            &*clip.writes.borrow(),
            &[("UTF8_STRING".into(), "оригинал".as_bytes().to_vec())]
        );
        assert_eq!(clip.clears.get(), 0);
    }

    #[test]
    fn copy_selection_restores_an_empty_clipboard() {
        let clip = FakeClipboard::new(Some(&[]), None);
        let mut keys = ShortcutKeys(COPY_SHORTCUT, || {
            clip.publish(UTF8, b"Ghbdtn");
            Ok(())
        });

        let text = copy_selection(&clip, &mut keys, &COPY_SHORTCUT).unwrap();
        assert_eq!(text.as_deref(), Some("Ghbdtn"));
        assert_eq!(clip.clears.get(), 1);
        assert!(clip.writes.borrow().is_empty());
    }

    #[test]
    fn copy_selection_restores_original_when_application_copies_empty_text() {
        let clip = FakeClipboard::new(Some(&["UTF8_STRING"]), Some("оригинал"));
        let mut keys = ShortcutKeys(COPY_SHORTCUT, || {
            clip.publish(UTF8, b"");
            Ok(())
        });

        assert_eq!(
            copy_selection(&clip, &mut keys, &COPY_SHORTCUT).unwrap(),
            None
        );
        assert_eq!(clip.read("UTF8_STRING").unwrap(), "оригинал".as_bytes());
        assert_eq!(clip.writes.borrow().len(), 1);
    }

    #[test]
    fn copy_selection_preserves_a_replacement_of_the_empty_text() {
        let clip = FakeClipboard::new(Some(&[UTF8]), Some("original"));
        let mut keys = ShortcutKeys(COPY_SHORTCUT, || {
            clip.publish(UTF8, b"");
            *clip.pending.borrow_mut() = Some((UTF8.into(), b"unrelated".to_vec()));
            Ok(())
        });

        assert_eq!(
            copy_selection(&clip, &mut keys, &COPY_SHORTCUT).unwrap(),
            None
        );
        assert_eq!(clip.read(UTF8).unwrap(), b"unrelated");
        assert!(clip.writes.borrow().is_empty());
    }

    #[test]
    fn copy_selection_preserves_an_externally_cleared_clipboard() {
        let clip = FakeClipboard::new(Some(&[UTF8]), Some("original"));
        let mut keys = ShortcutKeys(COPY_SHORTCUT, || clip.clear());

        assert_eq!(
            copy_selection(&clip, &mut keys, &COPY_SHORTCUT).unwrap(),
            None
        );
        assert_eq!(clip.types(), Some(Vec::new()));
        assert!(clip.writes.borrow().is_empty());
    }

    #[test]
    fn copy_selection_ignores_unchanged_text_even_with_a_new_format() {
        let clip = FakeClipboard::new(Some(&["UTF8_STRING"]), Some("original"));
        let mut keys = ShortcutKeys(COPY_SHORTCUT, || {
            clip.publish(UTF8, b"original");
            Ok(())
        });

        let text = copy_selection(&clip, &mut keys, &COPY_SHORTCUT).unwrap();
        assert_eq!(text, None);
        assert_eq!(clip.types(), Some(types(&[UTF8])));
        assert!(clip.writes.borrow().is_empty());
        assert_eq!(clip.clears.get(), 0);
    }

    #[test]
    fn copy_selection_leaves_protected_or_unreadable_data_alone() {
        for (mimes, text) in [
            (
                Some(&[UTF8, "X-KDE-PasswordManagerHint"][..]),
                Some("secret"),
            ),
            (Some(&[UTF8, "x-special/gnome-copied-files"]), Some("files")),
            (Some(&["image/png"]), Some("image")),
            (Some(&[UTF8]), None),
            (None, None),
        ] {
            let clip = FakeClipboard::new(mimes, text);
            let mut keys = ShortcutKeys(COPY_SHORTCUT, || {
                panic!("сочетание не должно быть нажато: {mimes:?}")
            });
            assert_eq!(
                copy_selection(&clip, &mut keys, &COPY_SHORTCUT).unwrap(),
                None
            );
            assert!(clip.writes.borrow().is_empty());
            assert_eq!(clip.clears.get(), 0);
        }
    }

    #[test]
    fn copy_selection_leaves_an_unrelated_change_after_shortcut_error() {
        let clip = FakeClipboard::new(Some(&[UTF8]), Some("original"));
        let mut keys = ShortcutKeys(COPY_SHORTCUT, || {
            clip.publish(UTF8, b"unrelated");
            anyhow::bail!("окно сменилось")
        });

        let error = copy_selection(&clip, &mut keys, &COPY_SHORTCUT).unwrap_err();
        assert!(error.to_string().contains("окно сменилось"));
        assert_eq!(clip.read(UTF8).as_deref(), Some(b"unrelated".as_slice()));
        assert!(clip.writes.borrow().is_empty());
    }

    #[test]
    fn copy_selection_waits_for_restoration_before_paste_saves_clipboard() {
        let clip = FakeClipboard::new(Some(&[UTF8]), Some("original"));
        let mut copy_keys = ShortcutKeys(COPY_SHORTCUT, || {
            clip.publish(UTF8, b"Ghbdtn");
            clip.delay_next_write.set(true);
            Ok(())
        });
        let mut paste_keys = ShortcutKeys(PASTE_SHORTCUT, || {
            assert_eq!(clip.read(UTF8).unwrap(), "Привет".as_bytes());
            Ok(())
        });

        let copied = copy_selection(&clip, &mut copy_keys, &COPY_SHORTCUT).unwrap();
        assert_eq!(copied.as_deref(), Some("Ghbdtn"));
        paste().run(&clip, "Привет", &mut paste_keys).unwrap();
        assert_eq!(clip.read(UTF8).unwrap(), b"original");
    }

    #[test]
    fn copy_result_requires_readable_clipboard() {
        let mut clip = FakeClipboard::new(Some(&[UTF8]), Some("original"));
        copy_result(&clip, "готово").unwrap();
        assert_eq!(clip.read(UTF8).unwrap(), "готово".as_bytes());

        clip.publish_writes = false;
        let error = copy_result(&clip, "другой текст").unwrap_err();
        assert!(error.to_string().contains("не обновился вовремя"));
        assert_eq!(clip.read(UTF8).unwrap(), "готово".as_bytes());
    }

    #[test]
    fn paste_does_not_press_shortcut_when_clipboard_is_not_ready() {
        let mut clip = FakeClipboard::new(Some(&[UTF8]), Some("original"));
        clip.publish_writes = false;
        let mut keys = ShortcutKeys(PASTE_SHORTCUT, || panic!("текст ещё не готов"));

        let error = paste().run(&clip, "Привет", &mut keys).unwrap_err();
        assert!(error.to_string().contains("не обновился вовремя"));
        assert_eq!(clip.read(UTF8).unwrap(), b"original");
        assert_eq!(clip.writes.borrow().len(), 1);
    }

    #[test]
    fn paste_does_not_overwrite_a_new_clipboard_value() {
        let clip = FakeClipboard::new(Some(&[UTF8]), Some("original"));
        let mut keys = ShortcutKeys(PASTE_SHORTCUT, || {
            assert_eq!(clip.read(UTF8).unwrap(), "Привет".as_bytes());
            clip.publish(UTF8, b"unrelated");
            Ok(())
        });

        paste().run(&clip, "Привет", &mut keys).unwrap();
        assert_eq!(clip.read(UTF8).unwrap(), b"unrelated");
        assert_eq!(clip.writes.borrow().len(), 1);
    }
}
