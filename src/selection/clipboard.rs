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
use log::warn;

use crate::config::Config;
use crate::engine::Keys;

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
fn data_types(types: &[String]) -> impl Iterator<Item = &str> {
    types.iter().map(String::as_str).filter(|mime| {
        // Протокольные цели X11 — не полезная нагрузка владельца.
        !matches!(
            *mime,
            "TARGETS" | "TIMESTAMP" | "MULTIPLE" | "SAVE_TARGETS" | "DELETE" | "INSERT_SELECTION"
        )
    })
}

fn text_type(types: &[String]) -> Option<&str> {
    TEXT_TYPES
        .iter()
        .find_map(|mime| types.iter().find(|t| t.eq_ignore_ascii_case(mime)))
        .map(String::as_str)
}

#[derive(Debug)]
pub(crate) struct ClipboardNotPreservable;

impl std::fmt::Display for ClipboardNotPreservable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("не могу сохранить все форматы буфера обмена, буфер не изменён")
    }
}

impl std::error::Error for ClipboardNotPreservable {}

/// В wl-copy одинаковые байты могут подаваться под несколькими именами
/// обычного текста. Для xclip это один формат, даже если исходный владелец
/// отдаёт те же байты под другими именами.
enum Snapshot {
    Empty,
    Data {
        mime: String,
        data: Vec<u8>,
        types: Vec<String>,
    },
}

impl Snapshot {
    fn capture<C: Clipboard>(clip: &C) -> Option<Self> {
        let types = clip.types()?;
        if types.is_empty() {
            return clip.types()?.is_empty().then_some(Self::Empty);
        }
        let mut formats = data_types(&types).collect::<Vec<_>>();
        formats.sort_unstable();
        formats.dedup();
        let mime = match formats.as_slice() {
            [mime] if !mime.eq_ignore_ascii_case(SECRET) => *mime,
            list if clips_plain_aliases::<C>(list) => text_type(&types)?,
            _ => return None,
        };
        let data = clip.read(mime)?;
        if !formats
            .iter()
            .all(|other| *other == mime || clip.read(other).as_deref() == Some(&data))
        {
            return None;
        }
        let current = clip.types()?;
        let mut current = data_types(&current).collect::<Vec<_>>();
        current.sort_unstable();
        current.dedup();
        if current != formats || clip.read(mime).as_deref() != Some(&data) {
            return None;
        }
        Some(Self::Data {
            mime: if formats.len() > 1 { UTF8 } else { mime }.to_owned(),
            data,
            types: formats.into_iter().map(str::to_owned).collect(),
        })
    }

    fn plain_text(&self) -> Option<&str> {
        match self {
            Self::Empty => Some(""),
            Self::Data { mime, data, .. }
                if TEXT_TYPES.iter().any(|t| mime.eq_ignore_ascii_case(t)) =>
            {
                std::str::from_utf8(data).ok()
            }
            Self::Data { .. } => None,
        }
    }

    fn restore<C: Clipboard>(&self, clip: &C) -> Result<()> {
        match self {
            Self::Empty => clip.clear()?,
            Self::Data { mime, data, .. } => clip.copy(data, mime)?,
        }
        ensure!(
            wait_until(|| match self {
                Self::Empty => {
                    // xclip восстанавливает пустоту пустой строкой, wl-copy — без владельца.
                    clip.types().is_some_and(|types| types.is_empty()) || published_text(clip, b"")
                }
                Self::Data { types, data, .. } => {
                    clip.types()
                        .is_some_and(|current| types.iter().all(|fmt| current.contains(fmt)))
                        && types
                            .iter()
                            .all(|fmt| clip.read(fmt).as_deref() == Some(data))
                }
            }),
            "прежний буфер обмена не вернулся вовремя"
        );
        Ok(())
    }
}

fn clips_plain_aliases<C: Clipboard>(formats: &[&str]) -> bool {
    C::PLAIN_ALIASES
        && !formats.is_empty()
        && formats.iter().all(|mime| {
            // Ровно те имена, которые wl-copy действительно заново предлагает.
            matches!(
                *mime,
                UTF8 | "text/plain" | "TEXT" | "STRING" | "UTF8_STRING"
            )
        })
}

/// Буфер обмена через внешнюю программу: wl-clipboard или xclip.
pub(super) trait Clipboard {
    /// Тип, в котором кладётся вставляемый текст.
    const TEXT: &str;
    const PLAIN_ALIASES: bool = false;
    /// Типы содержимого. Пустой список подтверждает пустой буфер, `None` —
    /// состояние буфера неизвестно.
    fn types(&self) -> Option<Vec<String>>;
    fn read(&self, mime: &str) -> Option<Vec<u8>>;
    fn copy(&self, data: &[u8], mime: &str) -> Result<()>;
    /// Очистить после вставки (буфер был пуст).
    fn clear(&self) -> Result<()>;
}

/// Скопировать выделение штатным сочетанием приложения и вернуть прежний буфер.
pub(super) fn copy_selection<C: Clipboard>(
    clip: &C,
    keys: &mut dyn Keys,
    shortcut: &[KeyCode],
) -> Result<Option<String>> {
    let Some(restore) = Snapshot::capture(clip) else {
        return Ok(None);
    };
    let Some(original) = restore.plain_text() else {
        return Ok(None);
    };
    keys.combo(shortcut)?;
    let deadline = Instant::now() + Duration::from_millis(350);
    while Instant::now() < deadline {
        if let Some((kind, copied)) = read_text(clip)
            && copied != original
        {
            // Если приложение очистило буфер, не занимаем его снова.
            if kind.is_none() || !read_text(clip).is_some_and(|(k, t)| k == kind && t == copied) {
                return Ok(None);
            }
            restore
                .restore(clip)
                .context("не удалось вернуть прежний буфер обмена")?;
            return Ok((!copied.is_empty()).then_some(copied));
        }
        thread::sleep(
            Duration::from_millis(20).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
    Ok(None)
}

/// Чтение текста для сравнения, не для последующего возврата. Остальные
/// форматы не мешают сравнению, но данные с признаком пароля не читаются.
pub(super) fn plain_text<C: Clipboard>(clip: &C) -> Option<String> {
    read_text(clip).map(|(_, text)| text)
}

fn read_text<C: Clipboard>(clip: &C) -> Option<(Option<String>, String)> {
    let types = clip.types()?;
    if types.is_empty() {
        return Some((None, String::new()));
    }
    if types.iter().any(|mime| {
        mime.eq_ignore_ascii_case(SECRET)
            || [
                "x-special/gnome-copied-files",
                "application/x-kde4-urilist",
                "application/x-kde-cutselection",
            ]
            .iter()
            .any(|marker| mime.eq_ignore_ascii_case(marker))
    }) {
        return None;
    }
    let mime = text_type(&types)?;
    Some((
        Some(mime.to_owned()),
        String::from_utf8(clip.read(mime)?).ok()?,
    ))
}

/// Положить исправленный текст в буфер обмена и дождаться его готовности.
pub(super) fn copy_result<C: Clipboard>(clip: &C, text: &str, protect: bool) -> Result<()> {
    // Здесь пользователь получает результат в буфере, а не временную вставку.
    // Но не заменяем прежний богатый формат или пароль при включённой защите.
    if protect && Snapshot::capture(clip).is_none_or(|saved| saved.plain_text().is_none()) {
        return Err(ClipboardNotPreservable.into());
    }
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
        let saved = if self.restore {
            Some(Snapshot::capture(clip).ok_or(ClipboardNotPreservable)?)
        } else {
            None
        };
        let data = text.as_bytes();
        clip.copy(data, C::TEXT)?;
        let pasted = (|| {
            ensure!(
                wait_until(|| published_text(clip, data)),
                "буфер обмена не обновился вовремя"
            );
            let pasted = keys.combo(&self.keys);
            // Приложение забирает данные асинхронно.
            thread::sleep(self.restore_delay);
            pasted
        })();
        // Если за это время что-то снова скопировали, не трогаем новый буфер.
        if let Some(saved) = saved
            && published_text(clip, data)
            && let Err(err) = saved.restore(clip)
        {
            // Вставку уже нельзя отменить. Ошибка возврата не должна
            // заставлять движок повторно заменять тот же текст.
            warn!("прежний буфер обмена не вернулся: {err:#}");
        }
        pasted
    }
}

fn published_text<C: Clipboard>(clip: &C, data: &[u8]) -> bool {
    let own_types = || {
        clip.types().is_some_and(|types| {
            let formats: Vec<_> = data_types(&types).collect();
            matches!(formats.as_slice(), [mime] if *mime == C::TEXT)
                || (formats.contains(&C::TEXT) && clips_plain_aliases::<C>(&formats))
        })
    };
    own_types() && clip.read(C::TEXT).as_deref() == Some(data) && own_types()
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
        copy_result(&clip, "готово", true).unwrap();
        assert_eq!(clip.read(UTF8).unwrap(), "готово".as_bytes());

        clip.publish_writes = false;
        let error = copy_result(&clip, "другой текст", true).unwrap_err();
        assert!(error.to_string().contains("не обновился вовремя"));
        assert_eq!(clip.read(UTF8).unwrap(), "готово".as_bytes());
    }

    #[test]
    fn protected_rich_or_unreadable_clipboard_is_never_overwritten() {
        for (mimes, text) in [
            (Some(&[UTF8, "text/html", "text/rtf"][..]), Some("plain")),
            (
                Some(&[UTF8, "x-special/gnome-copied-files"][..]),
                Some("files"),
            ),
            (Some(&[UTF8][..]), None),
            (None, None),
        ] {
            let clip = FakeClipboard::new(mimes, text);
            let mut keys = ShortcutKeys(PASTE_SHORTCUT, || {
                panic!("вставлять нечего, весь исходный буфер нужно сохранить")
            });
            assert!(
                paste()
                    .run(&clip, "новое", &mut keys)
                    .unwrap_err()
                    .is::<ClipboardNotPreservable>()
            );
            assert!(copy_result(&clip, "новое", true).is_err());
            assert_eq!(clip.types(), mimes.map(types));
            assert!(clip.writes.borrow().is_empty());
            assert_eq!(clip.clears.get(), 0);
        }
    }

    #[test]
    fn copy_selection_does_not_clobber_plain_plus_html_and_rtf() {
        let formats = [UTF8, "text/html", "text/rtf"];
        let clip = FakeClipboard::new(Some(&formats), Some("plain"));
        let mut keys = ShortcutKeys(COPY_SHORTCUT, || {
            panic!("не копировать поверх форматированного текста")
        });
        assert_eq!(
            copy_selection(&clip, &mut keys, &COPY_SHORTCUT).unwrap(),
            None
        );
        assert_eq!(clip.types(), Some(types(&formats)));
        assert!(clip.writes.borrow().is_empty());
    }

    #[test]
    fn explicit_no_restore_setting_still_allows_paste() {
        let clip = FakeClipboard::new(Some(&[UTF8, "text/html", "text/rtf"]), Some("plain"));
        let paste = Paste::new(&Config {
            restore_clipboard: false,
            paste_restore: Duration::ZERO,
            ..Config::default()
        });
        let mut keys = ShortcutKeys(PASTE_SHORTCUT, || {
            assert_eq!(clip.read(UTF8).as_deref(), Some(b"new".as_slice()));
            Ok(())
        });
        paste.run(&clip, "new", &mut keys).unwrap();
        assert_eq!(clip.writes.borrow().len(), 1);
    }

    #[test]
    fn new_rich_clipboard_with_the_same_plain_text_is_not_rolled_back() {
        let clip = FakeClipboard::new(Some(&[UTF8]), Some("before"));
        let mut keys = ShortcutKeys(PASTE_SHORTCUT, || {
            clip.contents.borrow_mut().types = Some(types(&[UTF8, "text/html", "text/rtf"]));
            Ok(())
        });
        paste().run(&clip, "new", &mut keys).unwrap();
        assert_eq!(clip.types(), Some(types(&[UTF8, "text/html", "text/rtf"])));
        assert_eq!(clip.writes.borrow().len(), 1);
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
