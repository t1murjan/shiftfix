use std::cell::{Cell, RefCell, RefMut};
use std::rc::Rc;

use super::buffer::BUF_MAX;
use super::report::LAYOUT_INFO_TTL;
use super::*;
use crate::keys::ROW_KEYS;

const LS: KeyCode = KeyCode::KEY_LEFTSHIFT;

/// Модель поля ввода: текст, курсор, выделение, текущая раскладка.
struct World {
    layouts: Vec<String>,
    render: HashMap<String, &'static str>,
    cur: usize,
    text: Vec<char>,
    cursor: usize,
    sel: Option<(usize, usize)>,
    primary: Option<String>,
    clipboard: String,
    selection_reads: Vec<(bool, bool)>,
    copy_only: bool,
    focus_changed: bool,
    locked_clipboard: bool,
    known_fallback_window: bool,
    primary_window: Option<(u64, u32)>,
    primary_revision: u64,
    freeze_primary: bool,
    clear_primary_on_switch: bool,
    word_focus: Option<String>,
    word_focus_queries: Cell<usize>,
    word_terminal: Option<TerminalInput>,
    lose_word_focus_on_switch: bool,
    lose_word_focus_on_backspace: bool,
    replace_word_while_toggling: Option<&'static str>,
    terminal: Option<TerminalInput>,
    terminal_queries: Cell<usize>,
    lose_terminal_on_switch: bool,
    terminal_copy: Option<String>,
    before_drag: Option<String>,
    caps: bool,
    known_layout: bool,
    /// Переключатель раскладки не отвечает.
    backend_down: bool,
    /// Сеанс неактивен: вошёл другой пользователь, открыта консоль.
    inactive: bool,
    /// Сколько секунд идёт вставка через буфер обмена.
    paste_secs: f64,
    paste_keys: Vec<KeyCode>,
    log: Vec<String>,
}

impl World {
    fn word_matches(&self, focus: &str, expected: &str, boundary: bool) -> bool {
        let before: String = self.text[..self.cursor].iter().collect();
        self.word_focus.as_deref() == Some(focus)
            && self.sel.is_none()
            && before.strip_suffix(expected).is_some_and(|prefix| {
                !boundary
                    || crate::selection::unique_occurrence(
                        &self.text(),
                        expected,
                        prefix.chars().count(),
                    )
            })
    }

    fn text(&self) -> String {
        self.text.iter().collect()
    }

    fn set_text(&mut self, text: &str) {
        self.text = text.chars().collect();
        self.cursor = self.text.len();
        self.sel = None;
    }

    fn delete_selection(&mut self) {
        if let Some((a, b)) = self.sel.take() {
            self.text.drain(a..b);
            self.cursor = a;
        }
    }

    fn insert(&mut self, s: &str) {
        self.delete_selection();
        for ch in s.chars() {
            self.text.insert(self.cursor, ch);
            self.cursor += 1;
        }
    }

    fn backspace(&mut self) {
        if self.sel.is_some() {
            self.delete_selection();
        } else if self.cursor > 0 {
            self.cursor -= 1;
            self.text.remove(self.cursor);
        }
    }

    /// Приложение получило нажатие и печатает символ текущей раскладки.
    fn key(&mut self, key: KeyCode, shift: bool) {
        if key == KeyCode::KEY_BACKSPACE {
            return self.backspace();
        }
        let name = &self.layouts[self.cur];
        let layout = keymap::builtin(self.render.get(name).copied().unwrap_or(name)).unwrap();
        let letter = layout.char_at(key, false).unwrap().is_alphabetic();
        let ch = layout.char_at(key, shift ^ (self.caps && letter)).unwrap();
        self.insert(&ch.to_string());
    }
}

struct FakeKeys(Rc<RefCell<World>>);

impl Keys for FakeKeys {
    fn backspace(&mut self, count: usize) -> Result<()> {
        let mut w = self.0.borrow_mut();
        w.log.push(format!("bs {count}"));
        (0..count).for_each(|_| w.backspace());
        if w.lose_word_focus_on_backspace {
            w.word_focus = Some("чужое поле".into());
        }
        Ok(())
    }
    fn type_strokes(&mut self, strokes: &[Stroke]) -> Result<()> {
        let mut w = self.0.borrow_mut();
        w.log.push(format!("type {}", strokes.len()));
        strokes.iter().for_each(|s| w.key(s.key, s.shift));
        Ok(())
    }
    fn combo(&mut self, keys: &[KeyCode]) -> Result<()> {
        let mut w = self.0.borrow_mut();
        if keys == [KeyCode::KEY_RIGHT]
            && let Some((_, end)) = w.sel.take()
        {
            w.cursor = end;
            w.log.push("collapse".into());
            return Ok(());
        }
        if keys == [KeyCode::KEY_END] {
            w.cursor = w.text.len();
            w.sel = None;
            w.log.push("end".into());
            return Ok(());
        }
        w.log.push("combo".into());
        if keys == w.paste_keys.as_slice() {
            let clip = w.clipboard.clone();
            w.insert(&clip);
        }
        Ok(())
    }
    fn chord(&mut self, hold: &[KeyCode], key: KeyCode, times: usize) -> Result<()> {
        let mut w = self.0.borrow_mut();
        if hold == [LS] && key == KeyCode::KEY_LEFT {
            let end = w.cursor;
            w.cursor = end.saturating_sub(times);
            // OpenCode 1.19.6 захватывает символ справа при выделении влево
            // из середины строки.
            let end = end
                + usize::from(
                    end < w.text.len()
                        && w.terminal.is_some_and(|t| t.app == TerminalApp::OpenCode),
                );
            w.sel = Some((w.cursor, end));
            if w.primary_window.is_some() && !w.freeze_primary {
                w.primary = Some(w.text[w.cursor..end].iter().collect());
                w.primary_revision += 1;
            }
            w.log.push(format!("select {times}"));
        } else if hold == [LS] && key == KeyCode::KEY_RIGHT {
            let start = w.cursor;
            w.cursor = (start + times).min(w.text.len());
            w.sel = Some((start, w.cursor));
            w.log.push(format!("select right {times}"));
        } else if hold.is_empty() && key == KeyCode::KEY_LEFT {
            w.cursor = w.cursor.saturating_sub(times);
            w.log.push(format!("left {times}"));
        } else if hold.is_empty() && key == KeyCode::KEY_RIGHT {
            w.cursor = (w.cursor + times).min(w.text.len());
            w.log.push(format!("right {times}"));
        } else {
            w.log.push("chord".into());
        }
        Ok(())
    }
}

struct FakeBackend(Rc<RefCell<World>>);

impl FakeBackend {
    fn world(&self) -> Result<RefMut<'_, World>> {
        let w = self.0.borrow_mut();
        if w.backend_down {
            bail!("переключатель не отвечает");
        }
        Ok(w)
    }
}

impl Backend for FakeBackend {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn layouts(&mut self) -> Result<Vec<String>> {
        Ok(self.world()?.layouts.clone())
    }
    fn current(&mut self) -> Result<Option<usize>> {
        let w = self.world()?;
        Ok(w.known_layout.then_some(w.cur))
    }
    fn set(&mut self, index: usize, _keys: &mut dyn Keys) -> Result<()> {
        let mut w = self.world()?;
        w.cur = index;
        if w.clear_primary_on_switch {
            w.primary = None;
            w.sel = None;
        }
        if w.lose_terminal_on_switch {
            w.terminal = None;
        }
        if w.lose_word_focus_on_switch {
            w.word_focus = Some("чужое поле".into());
        }
        Ok(())
    }
    fn toggle(&mut self, _keys: &mut dyn Keys) -> Result<()> {
        let mut w = self.world()?;
        w.cur = (w.cur + 1) % w.layouts.len();
        if let Some(text) = w.replace_word_while_toggling.take() {
            w.set_text(text);
        }
        Ok(())
    }
}

struct FakeSelection(Rc<RefCell<World>>, Rc<Cell<f64>>);

impl Selection for FakeSelection {
    fn primary_word_window(&self) -> Option<(u64, u32)> {
        self.0.borrow().primary_window
    }
    fn primary_revision(&self) -> u64 {
        self.0.borrow().primary_revision
    }
    fn read_primary(&mut self) -> Option<String> {
        self.0.borrow().primary.clone()
    }

    fn read_for_fix(
        &mut self,
        _keys: &mut dyn Keys,
        primary_valid: bool,
        allow_copy: bool,
    ) -> Result<Option<(String, bool)>> {
        let mut w = self.0.borrow_mut();
        w.selection_reads.push((primary_valid, allow_copy));
        let text = if primary_valid {
            w.primary.clone()
        } else {
            None
        };
        let text = text.or_else(|| {
            if allow_copy {
                w.terminal_copy.clone().or_else(|| {
                    w.sel
                        .map(|(start, end)| w.text[start..end].iter().collect())
                })
            } else {
                None
            }
        });
        Ok(text.map(|text| (text, w.copy_only)))
    }

    fn copy_result(&mut self, text: &str) -> Result<()> {
        self.0.borrow_mut().clipboard = text.to_owned();
        Ok(())
    }

    fn check_focus(&self) -> Result<()> {
        if self.0.borrow().focus_changed {
            bail!("фокус сменился");
        }
        Ok(())
    }

    fn check_typing_fallback(&self) -> Result<()> {
        anyhow::ensure!(self.0.borrow().known_fallback_window, "неизвестное окно");
        self.check_focus()
    }

    fn terminal_input(&self) -> Option<TerminalInput> {
        let w = self.0.borrow();
        w.terminal_queries.set(w.terminal_queries.get() + 1);
        w.terminal
    }

    fn before_drag(&mut self) {
        let mut w = self.0.borrow_mut();
        w.before_drag = Some(w.clipboard.clone());
    }

    fn auto_copied_text(&mut self) -> Option<String> {
        let mut w = self.0.borrow_mut();
        let before = w.before_drag.take()?;
        (before != w.clipboard).then(|| w.clipboard.clone())
    }

    fn paste(&mut self, text: &str, keys: &mut dyn Keys) -> Result<()> {
        if self.0.borrow().locked_clipboard {
            return Err(crate::selection::ClipboardNotPreservable.into());
        }
        let (old, paste_keys) = {
            let mut w = self.0.borrow_mut();
            (
                std::mem::replace(&mut w.clipboard, text.to_owned()),
                w.paste_keys.clone(),
            )
        };
        keys.combo(&paste_keys)?;
        let mut w = self.0.borrow_mut();
        w.clipboard = old;
        self.1.set(self.1.get() + w.paste_secs);
        Ok(())
    }
}

struct Rig {
    w: Rc<RefCell<World>>,
    eng: Engine,
    t: f64,
    clock: Rc<Cell<f64>>,
}

impl Rig {
    fn new() -> Rig {
        Rig::build(&["us", "ru"], SelectionMethod::Paste, true)
    }

    fn build(layouts: &[&str], method: SelectionMethod, known_layout: bool) -> Rig {
        let cfg = Config {
            switch_delay: std::time::Duration::ZERO,
            selection_method: method,
            ..Config::default()
        };
        let w = Rc::new(RefCell::new(World {
            layouts: layouts.iter().map(|s| s.to_string()).collect(),
            render: HashMap::from([("us2".to_string(), "us")]),
            cur: 0,
            text: Vec::new(),
            cursor: 0,
            sel: None,
            primary: None,
            clipboard: "OLD".into(),
            selection_reads: Vec::new(),
            copy_only: false,
            focus_changed: false,
            locked_clipboard: false,
            known_fallback_window: true,
            primary_window: None,
            primary_revision: 0,
            freeze_primary: false,
            clear_primary_on_switch: false,
            word_focus: None,
            word_focus_queries: Cell::new(0),
            word_terminal: Some(TerminalInput {
                window: 10,
                pid: 20,
                app: TerminalApp::Shell,
            }),
            lose_word_focus_on_switch: false,
            lose_word_focus_on_backspace: false,
            replace_word_while_toggling: None,
            terminal: None,
            terminal_queries: Cell::new(0),
            lose_terminal_on_switch: false,
            terminal_copy: None,
            before_drag: None,
            caps: false,
            known_layout,
            backend_down: false,
            inactive: false,
            paste_secs: 0.0,
            paste_keys: cfg.paste_keys.clone(),
            log: Vec::new(),
        }));
        let clock = Rc::new(Cell::new(100.0));
        let (cw, ck, gw) = (w.clone(), clock.clone(), w.clone());
        let (focus, cached, matches, suffix) = (w.clone(), w.clone(), w.clone(), w.clone());
        let word_terminal = w.clone();
        let eng = Engine::new(
            cfg,
            Box::new(FakeBackend(w.clone())),
            Box::new(FakeKeys(w.clone())),
            Some(Box::new(FakeSelection(w.clone(), clock.clone()))),
            Hooks {
                caps_on: Box::new(move || cw.borrow().caps),
                clock: Box::new(move || ck.get()),
                guard: Box::new(move || gw.borrow().inactive.then(|| "сеанс неактивен".into())),
                word_focus: Box::new(move || {
                    let w = focus.borrow();
                    w.word_focus_queries.set(w.word_focus_queries.get() + 1);
                    w.word_focus.clone()
                }),
                word_focus_cached: Box::new(move || cached.borrow().word_focus.clone()),
                word_terminal: Box::new(move || word_terminal.borrow().word_terminal),
                word_matches: Box::new(move |focus, expected| {
                    matches.borrow().word_matches(focus, expected, true)
                }),
                word_suffix_matches: Box::new(move |focus, expected| {
                    suffix.borrow().word_matches(focus, expected, false)
                }),
            },
        );
        let mut r = Rig {
            w,
            eng,
            t: 1000.0,
            clock,
        };
        // Как служба при запуске: список раскладок известен до первого нажатия.
        r.eng.layout_info();
        r
    }

    fn ev(&mut self, key: KeyCode, value: i32, dt: f64) {
        self.t += dt;
        self.eng.key(key, value, self.t);
    }

    /// Нажатие, которое доходит и до приложения.
    fn tap(&mut self, key: KeyCode, shift: bool) {
        if shift {
            self.ev(LS, 1, 0.04);
        }
        self.ev(key, 1, 0.04);
        self.w.borrow_mut().key(key, shift);
        self.ev(key, 0, 0.04);
        if shift {
            self.ev(LS, 0, 0.04);
        }
    }

    /// Клавиша без символа (стрелки, модификаторы): только события.
    fn press(&mut self, key: KeyCode) {
        self.ev(key, 1, 0.04);
        self.ev(key, 0, 0.04);
    }

    /// Сочетание: зажать `hold`, нажать `key`, отпустить в обратном порядке.
    fn press_with(&mut self, hold: &[KeyCode], key: KeyCode) {
        hold.iter().for_each(|&k| self.ev(k, 1, 0.04));
        self.press(key);
        hold.iter().rev().for_each(|&k| self.ev(k, 0, 0.04));
    }

    /// Пальцы печатают `text` так, будто включена раскладка `layout`.
    fn type_as(&mut self, text: &str, layout: &str) {
        for ch in text.chars() {
            let (key, shift) = keymap::builtin(layout).unwrap().key_for(ch).unwrap();
            self.tap(key, shift);
        }
    }

    fn type_text(&mut self, text: &str) {
        let name = {
            let w = self.w.borrow();
            let name = w.layouts[w.cur].clone();
            w.render.get(&name).map(|s| s.to_string()).unwrap_or(name)
        };
        self.type_as(text, &name);
    }

    fn focus_word_field(&mut self, name: &str, text: &str) {
        let mut w = self.w.borrow_mut();
        w.word_focus = Some(name.into());
        w.set_text(text);
    }

    fn alt_tab(&mut self) {
        self.press_with(&[KeyCode::KEY_LEFTALT], KeyCode::KEY_TAB);
    }

    fn shift2_timed(&mut self, hold: f64, gap: f64) {
        self.ev(LS, 1, 0.1);
        self.ev(LS, 0, hold);
        self.ev(LS, 1, gap);
        self.ev(LS, 0, hold);
    }

    fn shift2(&mut self) {
        self.shift2_timed(0.05, 0.1);
    }

    fn click(&mut self) {
        self.t += 0.1;
        self.eng.button(1, self.t, true);
        self.eng.button(0, self.t + 0.05, true);
    }

    /// В поле `text`, его выделили мышью: клик, приложение публикует PRIMARY.
    fn select_text(&mut self, text: &str) {
        self.w.borrow_mut().set_text(text);
        self.click();
        {
            let mut w = self.w.borrow_mut();
            let len = w.text.len();
            w.sel = Some((0, len));
            w.cursor = len;
            w.primary = Some(w.text());
        }
        // Выделяют не сразу после прошлой вставки: это не её эхо.
        self.clock.set(self.clock.get() + SELF_CHANGE_GRACE + 1.0);
        self.eng.primary_changed(text.len());
    }

    fn select_without_primary(&mut self, text: &str) {
        let mut w = self.w.borrow_mut();
        w.set_text(text);
        w.sel = Some((0, w.text.len()));
        w.primary = None;
    }

    fn hold_mouse_button(&mut self) {
        self.t += 0.1;
        self.eng.button(1, self.t, true);
        self.t += 0.2;
        self.eng.button(0, self.t, true);
    }

    fn drag_mouse(&mut self) {
        self.t += 0.1;
        self.eng.button(1, self.t, true);
        self.eng.drag();
        self.t += 0.05;
        self.eng.button(0, self.t, true);
    }

    fn terminal(&mut self, app: TerminalApp) {
        self.w.borrow_mut().terminal = Some(TerminalInput {
            window: 4,
            pid: 12,
            app,
        });
    }

    fn text(&self) -> String {
        self.w.borrow().text()
    }

    fn layout(&self) -> usize {
        self.w.borrow().cur
    }

    /// Сколько раз движок что-то нажал: Backspace, набор, сочетание.
    fn emitted(&self) -> usize {
        self.w.borrow().log.len()
    }

    /// В поле `text`, включена раскладка `layout`.
    #[track_caller]
    fn assert_shows(&self, text: &str, layout: usize) {
        assert_eq!((self.text().as_str(), self.layout()), (text, layout));
    }
}

/// Встроенная таблица, но с мёртвыми клавишами (как us(intl) или de).
fn with_dead(name: &str, dead: &[(KeyCode, bool)]) -> Arc<Layout> {
    let base = keymap::builtin(name).unwrap();
    let pairs = ROW_KEYS
        .iter()
        .map(|&k| (k, [base.char_at(k, false), base.char_at(k, true)]));
    Arc::new(Layout::from_pairs(name, pairs).with_dead(dead.iter().copied()))
}

#[test]
fn layout_info_names_backend_after_asking_it() {
    /// Как Auto: переключатель выбирается при первом обращении.
    struct Lazy(bool);
    impl Backend for Lazy {
        fn name(&self) -> &'static str {
            if self.0 { "KDE" } else { "хоткей" }
        }
        fn layouts(&mut self) -> Result<Vec<String>> {
            self.0 = true;
            Ok(vec!["us".into(), "ru".into()])
        }
        fn current(&mut self) -> Result<Option<usize>> {
            Ok(Some(0))
        }
        fn set(&mut self, _: usize, _: &mut dyn Keys) -> Result<()> {
            Ok(())
        }
        fn toggle(&mut self, _: &mut dyn Keys) -> Result<()> {
            Ok(())
        }
    }
    let mut r = Rig::new();
    r.eng.set_backend(Box::new(Lazy(false)));
    assert_eq!(r.eng.layout_info().backend, "KDE");
}

#[test]
fn layout_info_is_cached_until_switch() {
    let mut r = Rig::new();
    assert_eq!(r.eng.layout_info().current, Some(0));
    // Раскладку переключили снаружи — GUI узнает об этом не сразу…
    r.w.borrow_mut().cur = 1;
    assert_eq!(r.eng.layout_info().current, Some(0));
    r.clock.set(r.clock.get() + LAYOUT_INFO_TTL);
    assert_eq!(r.eng.layout_info().current, Some(1));
    // …а после своего переключения — сразу.
    r.type_as("ghbdtn", "us");
    r.shift2();
    assert_eq!(r.eng.layout_info().current, Some(0));
}

#[test]
fn layout_info_reports_backend_error() {
    let mut r = Rig::new();
    r.w.borrow_mut().backend_down = true;
    r.clock.set(r.clock.get() + LAYOUT_INFO_TTL);
    let info = r.eng.layout_info();
    assert_eq!(info.error.as_deref(), Some("переключатель не отвечает"));
    assert!(info.codes.is_empty() && info.current.is_none());
}

#[test]
fn dead_key_in_target_layout_blocks_fix() {
    let mut r = Rig::new();
    r.eng.set_keymap(Keymap {
        layouts: vec![
            with_dead("us", &[(KeyCode::KEY_APOSTROPHE, false)]),
            keymap::builtin("ru").unwrap(),
        ],
        caps_switches_group: false,
    });
    // Включена ru, а пальцы набрали «it's».
    r.w.borrow_mut().cur = 1;
    r.type_as("it's", "us");
    assert_eq!(r.text(), "шеэы");
    let before = r.emitted();
    r.shift2();
    // В us(intl) апостроф мёртвый: «itś» и Backspace×4 на повторном ⇧⇧ — не надо.
    r.assert_shows("шеэы", 1);
    assert_eq!(r.emitted(), before, "ни переключения, ни нажатий");

    // Слово без мёртвых клавиш исправляется как обычно.
    r.tap(KeyCode::KEY_SPACE, false);
    r.type_as("ok", "us");
    r.shift2();
    r.assert_shows("шеэы ok", 0);
}

#[test]
fn keymap_for_other_layout_list_is_ignored() {
    // В keymap две раскладки, у переключателя три: номера не совпадают, и
    // мёртвый апостроф us(intl) под №1 в keymap — не про ru под №1.
    let mut r = Rig::build(&["us", "ru", "us2"], SelectionMethod::Paste, true);
    r.eng.set_keymap(Keymap {
        layouts: vec![
            keymap::builtin("ru").unwrap(),
            with_dead("us", &[(KeyCode::KEY_APOSTROPHE, false)]),
        ],
        caps_switches_group: false,
    });
    // Исправление на ru: «э» на клавише апострофа.
    r.type_as("это", "ru");
    r.shift2();
    r.assert_shows("это", 1);
    // Набор в ru.
    r.type_text(" это");
    r.shift2();
    r.assert_shows("это 'nj", 2);
}

#[test]
fn dead_key_while_typing_forgets_word() {
    let mut r = Rig::new();
    r.eng.set_keymap(Keymap {
        layouts: vec![
            with_dead("us", &[(KeyCode::KEY_APOSTROPHE, false)]),
            keymap::builtin("ru").unwrap(),
        ],
        caps_switches_group: false,
    });
    // В us(intl) апостроф мёртвый: с ним и следующей буквой приложение
    // напечатает один символ — сколько стирать, уже не узнать.
    r.type_text("it'");
    r.shift2();
    r.assert_shows("it'", 0);
    assert_eq!(r.emitted(), 0);
}

#[test]
fn dead_key_while_typing_without_layout_list() {
    // Список раскладок переключателя неизвестен: сверить keymap не с чем, и
    // мёртвые клавиши берутся из неё как есть.
    let keymap = Keymap {
        layouts: vec![
            with_dead("us", &[(KeyCode::KEY_APOSTROPHE, false)]),
            keymap::builtin("ru").unwrap(),
        ],
        caps_switches_group: false,
    };
    // Служба запустилась раньше переключателя: на её вопрос он не ответил.
    let mut r = Rig::new();
    r.eng.codes.clear();
    r.eng.set_keymap(keymap.clone());
    r.type_text("it'");
    r.shift2();
    r.assert_shows("it'", 0);
    assert_eq!(r.emitted(), 0);

    // Сменился переключатель: прежний список из трёх раскладок — уже не его.
    let mut r = Rig::build(&["us", "ru", "us2"], SelectionMethod::Paste, true);
    r.eng.set_keymap(keymap);
    r.w.borrow_mut().layouts.pop();
    r.eng.set_backend(Box::new(FakeBackend(r.w.clone())));
    r.type_text("it'");
    r.shift2();
    r.assert_shows("it'", 0);
    assert_eq!(r.emitted(), 0);
}

#[test]
fn fixes_last_word_and_toggles_back() {
    let mut r = Rig::new();
    r.type_as("привет", "ru");
    assert_eq!(r.text(), "ghbdtn");
    r.shift2();
    r.assert_shows("привет", 1);
    r.shift2();
    r.assert_shows("ghbdtn", 0);
}

#[test]
fn keeps_capitals_and_trailing_space() {
    let mut r = Rig::new();
    r.type_as("Привет ", "ru");
    assert_eq!(r.text(), "Ghbdtn ");
    r.shift2();
    assert_eq!(r.text(), "Привет ");
}

#[test]
fn only_last_word_with_punctuation() {
    let mut r = Rig::new();
    r.type_as("привет как дела?", "ru");
    assert_eq!(r.text(), "ghbdtn rfr ltkf&");
    r.shift2();
    assert_eq!(r.text(), "ghbdtn rfr дела?");
}

#[test]
fn follows_backspace() {
    let mut r = Rig::new();
    r.type_text("ghbdtx");
    r.tap(KeyCode::KEY_BACKSPACE, false);
    r.type_text("n");
    r.shift2();
    assert_eq!(r.text(), "привет");
}

#[test]
fn continues_in_new_layout() {
    let mut r = Rig::new();
    r.type_text("ghbdtn");
    r.shift2();
    r.type_text(" мир");
    assert_eq!(r.text(), "привет мир");
    r.shift2();
    r.assert_shows("привет vbh", 0);
}

#[test]
fn uses_layout_of_typing_not_current() {
    let mut r = Rig::new();
    r.type_text("ghbdtn");
    // Пользователь сам переключил раскладку (Alt+Shift) уже после набора.
    r.ev(KeyCode::KEY_LEFTALT, 1, 0.1);
    r.ev(LS, 1, 0.05);
    r.w.borrow_mut().cur = 1;
    r.ev(LS, 0, 0.05);
    r.ev(KeyCode::KEY_LEFTALT, 0, 0.05);
    r.shift2();
    r.assert_shows("привет", 1);
}

#[test]
fn tap_timing() {
    let mut r = Rig::new();
    r.type_text("ghbdtn");
    r.shift2_timed(0.5, 0.1); // держали слишком долго
    r.shift2_timed(0.05, 0.6); // слишком медленно
    assert_eq!(r.text(), "ghbdtn");
    // Shift, буква, Shift — не двойное нажатие.
    r.ev(LS, 1, 0.5);
    r.ev(LS, 0, 0.05);
    r.type_text("x");
    r.ev(LS, 1, 0.05);
    r.ev(LS, 0, 0.05);
    assert_eq!(r.text(), "ghbdtnx");
    // Левый, затем правый — считается.
    r.ev(LS, 1, 0.5);
    r.ev(LS, 0, 0.05);
    r.ev(KeyCode::KEY_RIGHTSHIFT, 1, 0.1);
    r.ev(KeyCode::KEY_RIGHTSHIFT, 0, 0.05);
    assert_eq!(r.text(), "приветч");
}

#[test]
fn shift_as_modifier_is_not_a_tap() {
    let mut r = Rig::new();
    r.type_text("ghbdtn");
    r.ev(LS, 1, 0.1);
    r.ev(LS, 0, 0.05);
    r.tap(KeyCode::KEY_G, true); // Shift+G — заглавная, а не второй тап
    assert_eq!(r.text(), "ghbdtnG");
    r.shift2();
    assert_eq!(r.text(), "приветП");
}

#[test]
fn resync_uses_keys_held_by_kernel() {
    let mut r = Rig::new();
    r.eng.resync(HashSet::from([KeyCode::KEY_LEFTCTRL])); // Ctrl зажат, пока события терялись
    r.type_text("x"); // значит, это Ctrl+X, а не буква
    r.shift2();
    assert_eq!(r.emitted(), 0);
}

#[test]
fn resync_forgets_stale_primary() {
    let mut r = Rig::new();
    r.select_text("ghbdtn");
    r.w.borrow_mut().sel = None; // Пока события терялись, приложение сняло выделение.
    r.eng.resync(HashSet::new());

    r.shift2();
    r.assert_shows("ghbdtn", 0);
    assert_eq!(r.emitted(), 0);
}

#[test]
fn inactive_session_blocks_fix_and_forgets() {
    let mut r = Rig::new();
    r.type_text("ghbdtn");
    r.w.borrow_mut().inactive = true;
    r.shift2();
    r.assert_shows("ghbdtn", 0);
    assert_eq!(r.emitted(), 0, "ни Backspace, ни букв в чужой сеанс");
    // Сеанс вернулся, но слово набиралось до ухода — его уже не исправить.
    r.w.borrow_mut().inactive = false;
    r.shift2();
    assert_eq!(r.emitted(), 0);

    // Выделение тоже забывается.
    r.select_text("ghbdtn");
    r.w.borrow_mut().inactive = true;
    r.shift2();
    r.w.borrow_mut().inactive = false;
    r.shift2();
    assert_eq!((r.text().as_str(), r.emitted()), ("ghbdtn", 0));
}

#[test]
fn backend_error_forgets_word_and_types_nothing() {
    for layouts in [&["us"][..], &["us", "ru"]] {
        let mut r = Rig::build(layouts, SelectionMethod::Paste, true);
        r.type_text("ghbdtn");
        // Одна раскладка — переключать некуда; две — переключатель не отвечает.
        r.w.borrow_mut().backend_down = layouts.len() == 2;
        r.shift2();
        r.assert_shows("ghbdtn", 0);
        assert_eq!(r.emitted(), 0, "{layouts:?}");
        // Всё починилось, но слово уже забыто.
        {
            let mut w = r.w.borrow_mut();
            w.backend_down = false;
            w.layouts = vec!["us".into(), "ru".into()];
        }
        r.shift2();
        assert_eq!(
            (r.text().as_str(), r.emitted()),
            ("ghbdtn", 0),
            "{layouts:?}"
        );
    }
}

#[test]
fn cursor_moves_and_shortcuts_reset_buffer() {
    for action in [0, 1, 2, 3, 4] {
        let mut r = Rig::new();
        r.type_text("ghbdtn");
        match action {
            0 => r.click(),
            1 => r.press(KeyCode::KEY_LEFT),
            2 => {
                r.ev(KeyCode::KEY_LEFTCTRL, 1, 0.05);
                r.press(KeyCode::KEY_Z);
                r.ev(KeyCode::KEY_LEFTCTRL, 0, 0.05);
            }
            3 => r.press(KeyCode::KEY_LEFTMETA), // лаунчер
            _ => {
                r.ev(KeyCode::KEY_BACKSPACE, 1, 0.05);
                r.ev(KeyCode::KEY_BACKSPACE, 2, 0.5); // автоповтор
                r.ev(KeyCode::KEY_BACKSPACE, 0, 0.05);
            }
        }
        r.shift2();
        assert_eq!(r.emitted(), 0, "действие {action}");
    }
}

#[test]
fn remembers_only_last_word_per_field_after_alt_tab() {
    let mut r = Rig::new();
    r.eng.cfg.selection = false;
    r.eng.set_selection(None);
    r.focus_word_field("first", "");
    r.type_text("previous Ghbdtn  ");
    assert_eq!(r.w.borrow().word_focus_queries.get(), 1);

    // Событие Alt+Tab может прийти уже после фактической смены фокуса.
    r.focus_word_field("second", "");
    r.alt_tab();
    r.type_text("vbh");
    let second = r.text();
    r.focus_word_field("first", "previous Ghbdtn  ");
    r.alt_tab();
    // Менеджер окон мог уже вернуть русскую раскладку.
    r.w.borrow_mut().cur = 1;
    r.shift2();
    r.assert_shows("previous Привет  ", 1);
    assert_eq!(r.w.borrow().log, ["bs 8", "type 8"]);

    r.alt_tab();
    r.focus_word_field("second", &second);
    r.shift2();
    r.assert_shows("мир", 1);
}

#[test]
fn enter_only_discards_the_committed_fields_word() {
    let mut r = Rig::new();
    r.focus_word_field("first", "");
    r.type_text("ghbdtn");
    r.alt_tab();
    r.focus_word_field("second", "");
    r.type_text("vbh");
    r.focus_word_field("first", "ghbdtn");
    r.press(KeyCode::KEY_ENTER);
    r.shift2();
    r.assert_shows("привет", 1);
}

#[test]
fn super_shortcuts_preserve_words_when_workspaces_change() {
    for (out, back) in [
        (KeyCode::KEY_2, KeyCode::KEY_1),
        (KeyCode::KEY_L, KeyCode::KEY_H),
    ] {
        let mut r = Rig::new();
        let meta = [KeyCode::KEY_LEFTMETA];
        r.focus_word_field("first", "");
        r.type_text("ghbdtn");
        r.focus_word_field("second", "");
        r.press_with(&meta, out);
        r.type_text("vbh");
        r.focus_word_field("first", "ghbdtn");
        r.press_with(&meta, back);
        r.shift2();
        r.assert_shows("привет", 1);
    }
}

#[test]
fn cursor_must_return_to_saved_word_with_no_selection() {
    let mut r = Rig::new();
    r.focus_word_field("first", "old ");
    r.type_text("ghbdtn");
    r.press(KeyCode::KEY_LEFT);
    r.w.borrow_mut().cursor -= 1;
    r.shift2();
    assert_eq!(r.emitted(), 0);

    r.press(KeyCode::KEY_RIGHT);
    r.w.borrow_mut().cursor += 1;
    r.w.borrow_mut().sel = Some((4, 10));
    r.shift2();
    assert_eq!(r.emitted(), 0);

    r.w.borrow_mut().sel = None;
    r.shift2();
    r.assert_shows("old привет", 1);
}

#[test]
fn click_escape_and_lone_modifiers_require_word_confirmation() {
    let pauses: [fn(&mut Rig); 4] = [
        Rig::click,
        |r| r.press(KeyCode::KEY_ESC),
        |r| r.press(KeyCode::KEY_LEFTALT),
        |r| r.press(KeyCode::KEY_LEFTMETA),
    ];
    for pause in pauses {
        let mut r = Rig::new();
        r.focus_word_field("first", "");
        r.type_text("ghbdtn");
        pause(&mut r);
        r.focus_word_field("other", "ghbdtn");
        r.shift2();
        assert_eq!(r.emitted(), 0);

        r.focus_word_field("first", "xghbdtn");
        r.shift2();
        assert_eq!(r.emitted(), 0, "совпала только часть другого слова");

        r.focus_word_field("first", "ghbdtn");
        r.shift2();
        r.assert_shows("привет", 1);
    }
}

#[test]
fn checks_continuous_word_before_touching_text_in_focused_field() {
    let mut r = Rig::new();
    r.focus_word_field("first", "");
    r.type_text("ghbdtn");
    r.w.borrow_mut().cursor = 1;
    r.shift2();
    assert_eq!(r.emitted(), 0);

    r.focus_word_field("first", "prefix");
    r.type_text("ghbdtn");
    r.shift2();
    r.assert_shows("prefixпривет", 1);

    r.focus_word_field("second", "");
    r.w.borrow_mut().cur = 0;
    r.type_text("ghbdtn");
    r.w.borrow_mut().set_text("xxxxxx");
    r.shift2();
    r.assert_shows("xxxxxx", 0);
    assert_eq!(r.emitted(), 2);
}

#[test]
fn focus_change_during_typing_keeps_fields_separate() {
    let mut r = Rig::new();
    r.focus_word_field("first", "");
    r.type_text("ghbdtn");
    r.focus_word_field("second", "");
    r.type_text("vbh");
    r.shift2();
    r.assert_shows("мир", 1);
    r.focus_word_field("first", "ghbdtn");
    r.shift2();
    r.assert_shows("привет", 1);
}

#[test]
fn remembered_word_is_forgotten_on_edits_pause_resync_and_session_loss() {
    let invalidations: [fn(&mut Rig); 8] = [
        |r| r.press(KeyCode::KEY_ENTER),
        |r| r.press(KeyCode::KEY_KPENTER),
        |r| r.tap(KeyCode::KEY_BACKSPACE, false),
        |r| r.press_with(&[KeyCode::KEY_LEFTCTRL], KeyCode::KEY_V),
        |r| r.type_text(" "),
        |r| {
            r.eng.set_enabled(false);
            r.eng.set_enabled(true);
        },
        |r| r.eng.resync(HashSet::new()),
        |r| {
            r.w.borrow_mut().inactive = true;
            r.clock.set(r.clock.get() + 2.0);
            assert!(r.eng.maintain_words().is_none());
            r.w.borrow_mut().inactive = false;
        },
    ];
    for (index, invalidate) in invalidations.into_iter().enumerate() {
        let mut r = Rig::new();
        r.focus_word_field("first", "");
        r.type_text("ghbdtn");
        r.alt_tab();
        assert!(r.eng.has_saved_words());
        invalidate(&mut r);
        assert!(!r.eng.has_saved_words(), "событие {index}");
        r.w.borrow_mut().set_text("ghbdtn");
        r.shift2();
        assert_eq!(r.emitted(), 0, "событие {index}");
    }
}

#[test]
fn remembered_words_expire_while_idle_and_evict_oldest_field() {
    let mut r = Rig::new();
    let start = r.clock.get();
    for index in 0..11 {
        r.clock.set(start + f64::from(index));
        r.focus_word_field(&index.to_string(), "");
        r.type_text("ghbdtn");
        r.alt_tab();
    }
    r.focus_word_field("0", "ghbdtn");
    r.shift2();
    assert_eq!(r.emitted(), 0);
    r.focus_word_field("1", "ghbdtn");
    r.shift2();
    r.assert_shows("привет", 1);

    r.clock.set(start + 39.9);
    assert!(r.eng.maintain_words().is_some());
    r.clock.set(start + 40.0);
    assert!(r.eng.maintain_words().is_none());
    assert!(!r.eng.has_saved_words());
}

#[test]
fn losing_focus_during_word_fix_stops_before_next_edit() {
    for saved in [false, true] {
        for lose_on_switch in [true, false] {
            let mut r = Rig::new();
            r.focus_word_field("first", "");
            r.type_text("ghbdtn");
            if saved {
                r.alt_tab();
            }
            r.w.borrow_mut().lose_word_focus_on_switch = lose_on_switch;
            r.w.borrow_mut().lose_word_focus_on_backspace = !lose_on_switch;
            r.shift2();
            assert_eq!(r.emitted(), usize::from(!lose_on_switch));
            assert!(r.eng.actions().is_empty());
        }
    }
}

#[test]
fn actual_selection_has_priority_over_saved_word() {
    let mut r = Rig::new();
    r.focus_word_field("first", "");
    r.type_text("ghbdtn");
    r.alt_tab();
    r.select_text("vbh ghbdtn");
    r.shift2();
    r.assert_shows("мир привет", 1);
    assert_eq!(r.eng.actions()[0].kind, ActionKind::Selection);
    assert!(!r.eng.has_saved_words());
}

#[test]
fn lone_ctrl_and_capslock_keep_buffer() {
    let mut r = Rig::new();
    r.type_text("ghbdtn");
    r.press(KeyCode::KEY_LEFTCTRL);
    r.press(KeyCode::KEY_CAPSLOCK);
    r.press(KeyCode::KEY_VOLUMEUP);
    r.shift2();
    assert_eq!(r.text(), "привет");
}

#[test]
fn touchpad_tap_is_a_click_but_drag_is_not() {
    let mut r = Rig::new();
    r.type_text("ghbdtn");
    r.eng.touch("pad", 1, r.t + 0.1);
    r.eng.touch("pad", 0, r.t + 1.5); // долгое касание — просто движение
    r.shift2();
    assert_eq!(r.text(), "привет");
    r.eng.touch("pad", 1, r.t + 0.1);
    r.eng.touch("pad", 0, r.t + 0.2); // тап
    r.shift2();
    assert_eq!(r.text(), "привет");
}

#[test]
fn ignores_long_words_and_spaces_only() {
    let mut r = Rig::new();
    r.type_text(&"w".repeat(r.eng.cfg.max_word_len + 1));
    r.shift2();
    r.click();
    r.type_text("   ");
    r.shift2();
    assert_eq!(r.emitted(), 0);
}

#[test]
fn word_cut_by_buffer_limit_is_not_fixed() {
    // Начало слова вытеснено из буфера: исправился бы только хвост. Backspace
    // буфер укорачивает, но начала слова не возвращает.
    for backspace in [false, true] {
        // Длинное слово, за ним столько пробелов, что хвост короче max_word_len.
        let mut r = Rig::new();
        r.type_text(&"g".repeat(r.eng.cfg.max_word_len + 10));
        r.type_text(&" ".repeat(BUF_MAX - 20));
        if backspace {
            r.tap(KeyCode::KEY_BACKSPACE, false);
        }
        r.shift2();
        assert_eq!(r.emitted(), 0, "Backspace: {backspace}");
        // После сброса буфера слово с его начала — целое.
        r.click();
        r.type_text("ghbdtn");
        r.shift2();
        assert!(r.text().ends_with(" привет"), "{}", r.text());

        // Слово длиннее буфера — при обычном max_word_len и при max_word_len
        // больше BUF_MAX.
        for max in [Config::default().max_word_len, BUF_MAX * 2] {
            let mut r = Rig::new();
            r.eng.cfg.max_word_len = max;
            r.type_text(&"g".repeat(BUF_MAX + 10));
            if backspace {
                r.tap(KeyCode::KEY_BACKSPACE, false);
            }
            r.shift2();
            assert_eq!(
                r.emitted(),
                0,
                "max_word_len = {max}, Backspace: {backspace}"
            );
            // Следующее слово — целое.
            r.type_text(" ghbdtn");
            r.shift2();
            assert!(r.text().ends_with("g привет"), "{}", r.text());
        }
    }
}

#[test]
fn selection_is_pasted_and_cycles_back() {
    let mut r = Rig::new();
    r.select_text("Ghbdtn vbh");
    r.shift2();
    r.assert_shows("Привет мир", 1);
    assert_eq!(r.w.borrow().clipboard, "OLD");
    r.shift2();
    r.assert_shows("Ghbdtn vbh", 0);
}

#[test]
fn selection_without_primary_uses_copy_after_selection_gesture() {
    const CTRL: KeyCode = KeyCode::KEY_LEFTCTRL;
    let gestures: [fn(&mut Rig); 6] = [
        Rig::drag_mouse,
        Rig::hold_mouse_button,
        |r| {
            r.click();
            r.click();
        },
        |r| r.press_with(&[CTRL], KeyCode::KEY_A),
        |r| r.press_with(&[LS], KeyCode::KEY_LEFT),
        |r| r.press_with(&[CTRL, LS], KeyCode::KEY_RIGHT),
    ];
    for (index, gesture) in gestures.into_iter().enumerate() {
        let mut r = Rig::new();
        r.select_without_primary("ghbdtn");
        gesture(&mut r);
        r.shift2();

        assert_eq!(r.text(), "привет", "жест {index}");
        assert_eq!(
            r.w.borrow().selection_reads,
            [(false, true)],
            "жест {index}"
        );
        assert_eq!(r.w.borrow().clipboard, "OLD");
    }
}

#[test]
fn selection_without_primary_skips_copy_after_click_shortcut_or_resync() {
    let clear: [fn(&mut Rig); 5] = [
        Rig::click,
        |r| {
            r.eng.button(1, r.t + 0.1, false);
            r.eng.button(0, r.t + 0.4, false);
        },
        |r| r.press_with(&[KeyCode::KEY_LEFTALT], KeyCode::KEY_TAB),
        |r| r.press_with(&[KeyCode::KEY_LEFTCTRL, LS], KeyCode::KEY_A),
        |r| r.eng.resync(HashSet::new()),
    ];
    for after_gesture in clear {
        let mut r = Rig::new();
        r.select_without_primary("ghbdtn");
        r.hold_mouse_button();
        after_gesture(&mut r);
        r.shift2();

        r.assert_shows("ghbdtn", 0);
        assert!(r.w.borrow().selection_reads.is_empty());
    }
}

#[test]
fn selection_without_primary_yields_to_buffered_word() {
    let mut r = Rig::new();
    r.type_text("ghbdtn");
    r.eng.selection_attempted = true;
    r.shift2();

    r.assert_shows("привет", 1);
    assert!(r.w.borrow().selection_reads.is_empty());
    assert_eq!(r.eng.actions()[0].kind, ActionKind::Word);
}

#[test]
fn selection_copy_only_skips_replacement_layout_switch_and_undo() {
    let mut r = Rig::build(&["us", "ru"], SelectionMethod::Type, true);
    r.select_text("Ghbdtn");
    r.w.borrow_mut().copy_only = true;
    r.eng.cfg.max_selection = 5;
    r.shift2();
    assert_eq!(r.w.borrow().clipboard, "OLD");

    r.select_text("Ghbdtn");
    r.eng.cfg.max_selection = 6;
    r.shift2();
    r.assert_shows("Ghbdtn", 0);
    assert_eq!(r.w.borrow().clipboard, "Привет");
    assert_eq!(r.emitted(), 0);
    assert_eq!(r.eng.actions()[0].kind, ActionKind::Selection);

    r.eng.primary_changed(6); // Эхо копирования не запускает повторную обработку.
    r.shift2();
    r.assert_shows("Ghbdtn", 0);
    assert_eq!(r.eng.actions().len(), 1);
    assert_eq!(r.emitted(), 0);
}

#[test]
fn shell_retypes_only_matching_recent_input_from_primary_or_copy() {
    for primary in [true, false] {
        let mut r = Rig::new();
        r.terminal(TerminalApp::Shell);
        r.type_text("echo ghbdtn");
        r.drag_mouse();
        {
            let mut w = r.w.borrow_mut();
            w.copy_only = true;
            if primary {
                w.primary = Some("ghbdtn".into());
            } else {
                w.terminal_copy = Some("ghbdtn".into());
            }
        }
        if primary {
            r.eng.primary_changed(6);
        }
        r.shift2();

        r.assert_shows("echo привет", 1);
        assert_eq!(r.w.borrow().log, ["bs 6", "type 6"]);
        assert_eq!(r.w.borrow().clipboard, "OLD");
    }
}

#[test]
fn shell_keeps_copy_only_for_output_or_old_input() {
    for (text, delay, converted) in [("vbh", 0.0, "мир"), ("ghbdtn", 8.0, "привет")] {
        let mut r = Rig::new();
        r.terminal(TerminalApp::Shell);
        r.type_text("echo ghbdtn");
        r.t += delay;
        r.drag_mouse();
        r.w.borrow_mut().primary = Some(text.into());
        r.w.borrow_mut().copy_only = true;
        r.eng.primary_changed(text.len());
        r.shift2();

        r.assert_shows("echo ghbdtn", 0);
        assert_eq!(r.w.borrow().clipboard, converted);
        assert_eq!(r.emitted(), 0);
    }
}

#[test]
fn shell_accepts_path_punctuation_and_russian_letter_on_comma_key() {
    let mut r = Rig::new();
    r.terminal(TerminalApp::Shell);
    r.w.borrow_mut().cur = 1;
    r.type_text("./б");
    r.drag_mouse();
    r.w.borrow_mut().copy_only = true;
    r.w.borrow_mut().primary = Some("б".into());
    r.eng.primary_changed("б".len());
    r.shift2();

    r.assert_shows("./,", 0);
    assert_eq!(r.w.borrow().log, ["bs 1", "type 1"]);
}

#[test]
fn opencode_retypes_keyboard_selection_without_copying() {
    let mut r = Rig::new();
    r.terminal(TerminalApp::OpenCode);
    r.type_text("abc ghbdtn");
    for _ in 0..6 {
        r.press_with(&[LS], KeyCode::KEY_LEFT);
    }
    r.w.borrow_mut().sel = Some((4, 10));
    r.shift2();

    r.assert_shows("abc привет", 1);
    assert_eq!(r.w.borrow().log, ["type 6"]);
    assert!(r.w.borrow().selection_reads.is_empty());

    r.type_text(" руддщ");
    for _ in 0..5 {
        r.press_with(&[LS], KeyCode::KEY_LEFT);
    }
    let end = r.w.borrow().text.len();
    r.w.borrow_mut().sel = Some((end - 5, end));
    r.shift2();

    r.assert_shows("abc привет hello", 0);
    assert_eq!(r.w.borrow().log, ["type 6", "type 5"]);
    assert!(r.w.borrow().selection_reads.is_empty());
}

#[test]
fn opencode_does_not_replace_native_left_selection_from_inside_line() {
    let mut r = Rig::new();
    r.terminal(TerminalApp::OpenCode);
    r.w.borrow_mut().set_text("keep");
    r.press(KeyCode::KEY_HOME);
    r.w.borrow_mut().cursor = 0;
    r.type_text("ghbdtn");
    r.press_with(&[LS], KeyCode::KEY_LEFT);
    r.w.borrow_mut().sel = Some((5, 7)); // OpenCode захватил и первый символ справа.
    r.shift2();

    r.assert_shows("ghbdtnkeep", 0);
    assert_eq!(r.emitted(), 0);
    assert!(r.w.borrow().selection_reads.is_empty());
}

#[test]
fn opencode_shift_home_reselects_only_known_input() {
    let mut r = Rig::new();
    r.terminal(TerminalApp::OpenCode);
    r.press(KeyCode::KEY_ENTER);
    r.w.borrow_mut().set_text("keep ");
    r.type_text("ghbdtn");
    r.press_with(&[LS], KeyCode::KEY_HOME);
    r.w.borrow_mut().sel = Some((0, 11));
    r.shift2();

    r.assert_shows("keep привет", 1);
    assert_eq!(r.w.borrow().log, ["end", "select 6", "type 6"]);
    assert!(r.w.borrow().selection_reads.is_empty());
}

#[test]
fn opencode_reselects_dragged_suffix_only_when_autocopy_matches() {
    for (copied, matches) in [("ghbdtn", true), ("vbh", false), ("OLD", false)] {
        let mut r = Rig::new();
        r.terminal(TerminalApp::OpenCode);
        r.type_text("abc ghbdtn");
        r.drag_mouse();
        r.w.borrow_mut().clipboard = copied.into();
        r.w.borrow_mut().cursor = 1;
        r.shift2();

        if matches {
            r.assert_shows("abc привет", 1);
            assert_eq!(r.w.borrow().log, ["end", "select 6", "type 6"]);
        } else {
            r.assert_shows("abc ghbdtn", 0);
            assert_eq!(r.emitted(), 0);
        }
        assert_eq!(r.w.borrow().clipboard, copied);
        assert!(r.w.borrow().selection_reads.is_empty());
    }
}

#[test]
fn opencode_mouse_accepts_new_process_launched_from_shell() {
    let mut r = Rig::new();
    r.terminal(TerminalApp::Shell);
    r.type_text("opencode");
    r.press(KeyCode::KEY_ENTER);
    {
        let mut w = r.w.borrow_mut();
        w.terminal = Some(TerminalInput {
            window: 4,
            pid: 13,
            app: TerminalApp::OpenCode,
        });
        w.set_text("");
    }
    r.type_text("ghbdtn");
    r.drag_mouse();
    r.w.borrow_mut().clipboard = "ghbdtn".into();
    r.shift2();

    r.assert_shows("привет", 1);
    assert_eq!(r.w.borrow().log, ["end", "select 6", "type 6"]);
}

#[test]
fn opencode_mouse_ignores_navigation_in_other_apps() {
    let mut r = Rig::new();
    r.click();
    r.press_with(&[KeyCode::KEY_LEFTCTRL], KeyCode::KEY_A);
    r.click();
    r.press(KeyCode::KEY_HOME);
    assert_eq!(r.w.borrow().terminal_queries.get(), 1);

    r.terminal(TerminalApp::OpenCode);
    r.type_text("ghbdtn");
    r.drag_mouse();
    r.w.borrow_mut().clipboard = "ghbdtn".into();
    r.shift2();

    r.assert_shows("привет", 1);
}

#[test]
fn terminal_mouse_corrects_unique_inner_span_and_restores_cursor() {
    for app in [TerminalApp::Shell, TerminalApp::OpenCode] {
        let mut r = Rig::new();
        r.terminal(app);
        r.type_text("aa ghbdtn");
        r.drag_mouse();
        match app {
            TerminalApp::Shell => {
                r.w.borrow_mut().copy_only = true;
                r.w.borrow_mut().primary = Some("ghbdt".into());
                r.eng.primary_changed(5);
            }
            TerminalApp::OpenCode => {
                r.w.borrow_mut().clipboard = "ghbdt".into();
                r.w.borrow_mut().cursor = 0;
            }
        }
        r.shift2();

        r.assert_shows("aa привеn", 1);
        assert_eq!(r.w.borrow().cursor, 9);
        let expected: &[&str] = match app {
            TerminalApp::Shell => &["left 1", "bs 5", "type 5", "right 1"],
            TerminalApp::OpenCode => &["end", "left 6", "select right 5", "type 5", "right 1"],
        };
        assert_eq!(r.w.borrow().log, expected);
    }
}

#[test]
fn terminal_mouse_skips_ambiguous_match_and_unknown_opencode_cursor() {
    let mut r = Rig::new();
    r.terminal(TerminalApp::Shell);
    r.type_text("ghbdt ghbdtn");
    r.drag_mouse();
    r.w.borrow_mut().copy_only = true;
    r.w.borrow_mut().primary = Some("ghbdt".into());
    r.eng.primary_changed(5);
    r.shift2();
    r.assert_shows("ghbdt ghbdtn", 0);
    assert_eq!(r.w.borrow().clipboard, "приве");
    assert_eq!(r.emitted(), 0);

    let mut r = Rig::new();
    r.terminal(TerminalApp::OpenCode);
    r.w.borrow_mut().set_text("other");
    r.press(KeyCode::KEY_HOME);
    r.w.borrow_mut().cursor = 0;
    r.type_text("ghbdtn ");
    r.drag_mouse();
    r.w.borrow_mut().clipboard = "ghbdt".into();
    r.shift2();
    r.assert_shows("ghbdtn other", 0);
    assert_eq!(r.emitted(), 0);
}

#[test]
fn opencode_skips_repeated_navigation_and_changed_terminal() {
    for scenario in 0..4 {
        let mut r = Rig::new();
        r.terminal(TerminalApp::OpenCode);
        r.type_text("ghbdtn");
        r.ev(LS, 1, 0.04);
        r.ev(KeyCode::KEY_LEFT, 1, 0.04);
        if scenario == 0 {
            r.ev(KeyCode::KEY_LEFT, 2, 0.04);
        }
        r.ev(KeyCode::KEY_LEFT, 0, if scenario == 1 { 0.3 } else { 0.04 });
        r.ev(LS, 0, 0.04);
        if scenario == 2 {
            r.w.borrow_mut().terminal.as_mut().unwrap().pid += 1;
        }
        if scenario == 3 {
            r.w.borrow_mut().lose_terminal_on_switch = true;
        }
        r.w.borrow_mut().sel = Some((5, 6));
        r.shift2();

        assert_eq!(r.text(), "ghbdtn", "сценарий {scenario}");
        assert_eq!(r.emitted(), 0, "сценарий {scenario}");
        assert!(
            r.w.borrow().selection_reads.is_empty(),
            "сценарий {scenario}"
        );
    }
}

#[test]
fn selection_replacement_requires_unchanged_focus() {
    for method in [SelectionMethod::Paste, SelectionMethod::Type] {
        let mut r = Rig::build(&["us", "ru"], method, true);
        r.select_text("ghbdtn");
        r.w.borrow_mut().focus_changed = true;
        r.shift2();

        r.assert_shows("ghbdtn", 0);
        assert_eq!(r.emitted(), 0);
        assert!(r.eng.actions().is_empty());
    }
}

#[test]
fn new_mouse_selection_is_read_during_paste_echo_grace() {
    let mut r = Rig::new();
    r.select_text("ghbdtn");
    r.shift2();
    r.assert_shows("привет", 1);
    r.eng.primary_changed(6); // эхо вставки

    r.t += 0.1;
    r.eng.button(1, r.t, true);
    r.eng.drag();
    r.select_without_primary("руддщ");
    r.w.borrow_mut().primary = Some("руддщ".into());
    r.eng.primary_changed(10); // новое выделение пришло до отпускания кнопки
    r.t += 0.05;
    r.eng.button(0, r.t, true);
    r.shift2();

    r.assert_shows("hello", 0);
    assert_eq!(r.w.borrow().selection_reads, [(true, false), (true, true)]);
}

#[test]
fn selection_mixed_and_reverse() {
    let mut r = Rig::new();
    r.select_text("ghbdtn мир");
    r.shift2();
    assert_eq!(r.text(), "привет мир");

    let mut r = Rig::new();
    r.w.borrow_mut().cur = 1;
    r.select_text("руддщ цщкдв");
    r.shift2();
    r.assert_shows("hello world", 0);
}

#[test]
fn multiline_selection_is_pasted_without_cycle() {
    let mut r = Rig::new();
    r.select_text("ghbdtn\nvbh");
    r.shift2();
    assert_eq!(r.text(), "привет\nмир");
    let before = r.emitted();
    r.shift2();
    assert_eq!(r.emitted(), before);
}

#[test]
fn selection_by_typing_handles_capslock() {
    let mut r = Rig::build(&["us", "ru"], SelectionMethod::Type, true);
    r.w.borrow_mut().caps = true;
    r.select_text("Ghbdtn");
    r.shift2();
    assert_eq!(r.text(), "Привет");
    assert!(!r.w.borrow().log.contains(&"combo".to_string()));
}

#[test]
fn copying_and_extending_keep_selection() {
    const CTRL: KeyCode = KeyCode::KEY_LEFTCTRL;
    let keep: [(&[KeyCode], KeyCode); 5] = [
        (&[CTRL], KeyCode::KEY_C),
        (&[CTRL, LS], KeyCode::KEY_C),
        (&[CTRL], KeyCode::KEY_INSERT),
        (&[LS], KeyCode::KEY_LEFT),
        (&[CTRL, LS], KeyCode::KEY_RIGHT),
    ];
    for (hold, key) in keep {
        let mut r = Rig::new();
        r.select_text("ghbdtn");
        r.press_with(hold, key);
        r.shift2();
        assert_eq!(r.text(), "привет", "{hold:?}+{key:?}");
    }
    // Вставка, стрелка без Shift, Shift+Enter — выделения больше нет.
    let drop: [(&[KeyCode], KeyCode); 3] = [
        (&[CTRL], KeyCode::KEY_V),
        (&[], KeyCode::KEY_LEFT),
        (&[LS], KeyCode::KEY_ENTER),
    ];
    for (hold, key) in drop {
        let mut r = Rig::new();
        r.select_text("ghbdtn");
        r.press_with(hold, key);
        r.shift2();
        assert_eq!(r.emitted(), 0, "{hold:?}+{key:?}");
    }
}

#[test]
fn alt_and_meta_shortcuts_forget_stale_primary() {
    const ALT: KeyCode = KeyCode::KEY_LEFTALT;
    const META: KeyCode = KeyCode::KEY_RIGHTMETA;
    const CTRL: KeyCode = KeyCode::KEY_LEFTCTRL;
    let shortcuts: [(&[KeyCode], KeyCode); 4] = [
        (&[ALT], KeyCode::KEY_INSERT),
        (&[META], KeyCode::KEY_C),
        (&[CTRL, ALT], KeyCode::KEY_C),
        (&[CTRL, META, LS], KeyCode::KEY_RIGHT),
    ];
    for (hold, key) in shortcuts {
        let mut r = Rig::new();
        r.select_text("ghbdtn");
        r.press_with(hold, key);
        r.w.borrow_mut().sel = None; // Приложение сняло выделение, а PRIMARY остался.

        r.shift2();
        assert_eq!(r.text(), "ghbdtn", "{hold:?}+{key:?}");
        assert_eq!(r.emitted(), 0, "{hold:?}+{key:?}");
    }
}

#[test]
fn selection_length_limits() {
    // Длиннее max_selection — не трогается.
    let mut r = Rig::new();
    let long = "g".repeat(r.eng.cfg.max_selection + 1);
    r.select_text(&long);
    r.shift2();
    assert_eq!((r.text(), r.emitted()), (long, 0));

    // Замену длиннее SEGMENT_MAX повторный ⇧⇧ уже не возвращает.
    for (len, back) in [(SEGMENT_MAX, "g"), (SEGMENT_MAX + 1, "п")] {
        let mut r = Rig::new();
        r.select_text(&"g".repeat(len));
        r.shift2();
        assert_eq!(r.text(), "п".repeat(len));
        r.shift2();
        assert_eq!(r.text(), back.repeat(len), "{len} символов");
    }
}

#[test]
fn stale_primary_after_click_is_ignored() {
    let mut r = Rig::new();
    r.select_text("ghbdtn");
    r.click(); // выделение снято, но PRIMARY ещё хранит старый текст
    r.w.borrow_mut().sel = None;
    r.shift2();
    assert_eq!((r.text().as_str(), r.emitted()), ("ghbdtn", 0));
    assert!(r.w.borrow().selection_reads.is_empty());
}

#[test]
fn own_paste_does_not_revalidate_selection() {
    let mut r = Rig::new();
    r.select_text("ghbdtn");
    r.shift2();
    r.eng.primary_changed(6); // эхо нашей же вставки
    r.shift2(); // значит, это повтор по буферу, а не новое выделение
    assert_eq!(r.text(), "ghbdtn");
}

#[test]
fn echo_of_slow_paste_is_ignored() {
    let mut r = Rig::new();
    // Буфер обмена отвечает не сразу: вставка дольше SELF_CHANGE_GRACE.
    r.w.borrow_mut().paste_secs = SELF_CHANGE_GRACE + 1.0;
    r.select_text("ghbdtn");
    r.shift2();
    assert_eq!(r.text(), "привет");
    r.eng.primary_changed(6); // эхо вставки, пришедшее сразу после неё
    r.shift2(); // повтор по буферу, а не новое выделение
    assert_eq!(r.text(), "ghbdtn");
}

#[test]
fn typing_over_selection_switches_to_word_mode() {
    let mut r = Rig::new();
    r.select_text("abc");
    r.type_text("x");
    r.shift2();
    assert_eq!(r.text(), "ч");
}

#[test]
fn records_what_was_fixed() {
    let mut r = Rig::new();
    r.type_text("ghbdtn ");
    r.shift2();
    r.shift2(); // повтор по слову — тоже слово
    r.select_text("Ghbdtn vbh");
    r.shift2();
    r.shift2(); // повтор по выделению — возврат
    let actions = r.eng.actions();
    let got: Vec<_> = actions
        .iter()
        .map(|a| (a.kind, a.chars, a.from.as_str(), a.to.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            (ActionKind::Word, 7, "us", "ru"),
            (ActionKind::Word, 7, "ru", "us"),
            (ActionKind::Selection, 10, "us", "ru"),
            (ActionKind::Undo, 10, "ru", "us"),
        ]
    );

    // Раскладка неизвестна (переключение хоткеем) — «?».
    let mut r = Rig::build(&["us", "ru"], SelectionMethod::Paste, false);
    r.type_text("ghbdtn");
    r.shift2();
    let actions = r.eng.actions();
    assert_eq!(
        (actions[0].from.as_str(), actions[0].to.as_str()),
        ("?", "?")
    );
}

#[test]
fn three_layouts_cycle() {
    let mut r = Rig::build(&["us", "ru", "us2"], SelectionMethod::Paste, true);
    r.type_text("ghbdtn");
    r.shift2();
    r.assert_shows("привет", 1);
    r.shift2();
    r.assert_shows("ghbdtn", 2);
    r.shift2();
    r.assert_shows("ghbdtn", 0);
}

#[test]
fn unknown_layout_just_toggles() {
    let mut r = Rig::build(&["us", "ru"], SelectionMethod::Paste, false);
    r.type_text("ghbdtn");
    r.shift2();
    assert_eq!(r.text(), "привет");
    r.shift2();
    assert_eq!(r.text(), "ghbdtn");
}

#[test]
fn paused_engine_does_nothing() {
    let mut r = Rig::new();
    r.eng.set_enabled(false);
    r.type_text("ghbdtn");
    r.shift2();
    assert_eq!(r.emitted(), 0);
    r.eng.set_enabled(true);
    r.type_text(" ntcn");
    r.shift2();
    assert_eq!(r.text(), "ghbdtn тест");
}

fn chat_editor() -> Rig {
    let r = Rig::new();
    r.w.borrow_mut().word_terminal = None;
    r.w.borrow_mut().primary_window = Some((11, 42));
    r
}

#[test]
fn primary_word_round_trip_does_not_use_backspace_or_clipboard() {
    let mut r = chat_editor();
    r.type_text("old Ghbdtn ");
    r.shift2();
    r.assert_shows("old Привет ", 1);
    r.eng.primary_changed(7);
    r.shift2();
    r.assert_shows("old Ghbdtn ", 0);
    let w = r.w.borrow();
    assert_eq!(w.clipboard, "OLD");
    assert_eq!(w.log, ["select 7", "type 7", "select 7", "type 7"]);
}

#[test]
fn primary_word_requires_new_matching_selection() {
    for stale in [false, true] {
        let mut r = chat_editor();
        r.type_text("ghbdtn");
        {
            let mut w = r.w.borrow_mut();
            w.set_text("KEEPZZ");
            w.primary = Some("ghbdtn".into());
            w.freeze_primary = stale;
        }
        r.shift2();
        r.assert_shows("KEEPZZ", 0);
        let w = r.w.borrow();
        assert_eq!(w.sel, None);
        assert_eq!(w.cursor, 6);
        assert_eq!(w.log, ["select 6", "collapse"]);
        assert!(r.eng.actions().is_empty());
    }
}

#[test]
fn primary_word_rechecks_after_switching_layout() {
    let mut r = chat_editor();
    r.type_text("ghbdtn");
    r.w.borrow_mut().clear_primary_on_switch = true;
    r.shift2();
    assert_eq!(r.text(), "ghbdtn");
    assert_eq!(r.w.borrow().log, ["select 6"]);
    assert!(r.eng.actions().is_empty());
}

#[test]
fn primary_word_requires_recent_continuous_input_in_same_window() {
    for change in ["window", "pid", "gone", "click", "stale", "switch"] {
        let mut r = chat_editor();
        r.type_text("ghbdtn");
        match change {
            "window" => r.w.borrow_mut().primary_window = Some((22, 42)),
            "pid" => r.w.borrow_mut().primary_window = Some((11, 23)),
            "gone" => r.w.borrow_mut().primary_window = None,
            "click" => r.click(),
            "stale" => r.clock.set(r.clock.get() + 31.0),
            "switch" => r.w.borrow_mut().lose_word_focus_on_switch = true,
            _ => unreachable!(),
        }
        r.shift2();
        assert_eq!(r.text(), "ghbdtn");
        assert!(r.eng.actions().is_empty());
        if change != "switch" {
            assert_eq!(r.emitted(), 0, "{change}");
        }
    }
}

#[test]
fn no_word_keys_without_confirmed_origin() {
    for confirmed_later in [false, true] {
        let mut r = Rig::new();
        r.w.borrow_mut().word_terminal = None;
        r.type_text("ghbdtn");
        r.w.borrow_mut().set_text("KEEPZZ");
        if confirmed_later {
            r.w.borrow_mut().word_focus = Some("newly visible".into());
        }
        r.shift2();
        r.assert_shows("KEEPZZ", 0);
        assert!(r.eng.actions().is_empty());
        assert_eq!(r.w.borrow().cur, 0);
    }
}

#[test]
fn terminal_word_needs_same_verified_shell_and_pty() {
    for change in ["none", "window", "pid", "opencode", "stale", "unchanged"] {
        let mut r = Rig::new();
        r.type_text("ghbdtn");
        let initial = r.w.borrow().word_terminal.unwrap();
        {
            let mut w = r.w.borrow_mut();
            w.word_terminal = match change {
                "none" => None,
                "window" => Some(TerminalInput {
                    window: initial.window + 1,
                    ..initial
                }),
                "pid" => Some(TerminalInput {
                    pid: initial.pid + 1,
                    ..initial
                }),
                "opencode" => Some(TerminalInput {
                    app: TerminalApp::OpenCode,
                    ..initial
                }),
                _ => Some(initial),
            };
            if !matches!(change, "unchanged" | "stale") {
                w.set_text("KEEPZZ");
            }
        }
        if change == "stale" {
            r.clock.set(r.clock.get() + 31.0);
        }
        r.shift2();
        match change {
            "unchanged" => r.assert_shows("привет", 1),
            "stale" => r.assert_shows("ghbdtn", 0),
            _ => r.assert_shows("KEEPZZ", 0),
        }
    }
}

#[test]
fn an_unfocused_shell_cannot_supply_strokes_to_the_original_shell() {
    let mut r = Rig::new();
    r.type_text("ghb");
    let origin = r.w.borrow().word_terminal.unwrap();
    {
        let mut w = r.w.borrow_mut();
        w.word_terminal = Some(TerminalInput {
            window: origin.window + 1,
            ..origin
        });
        w.set_text("");
    }
    r.type_text("dtn");
    {
        let mut w = r.w.borrow_mut();
        w.word_terminal = Some(origin);
        w.set_text("ghb");
    }
    r.shift2();
    r.assert_shows("ghb", 0);
}

#[test]
fn returning_to_either_identical_occurrence_does_not_replace_it() {
    for caret in [6, 13] {
        let mut r = Rig::new();
        r.focus_word_field("first", "ghbdtn ");
        r.type_text("ghbdtn");
        r.alt_tab();
        r.focus_word_field("second", "");
        r.focus_word_field("first", "ghbdtn ghbdtn");
        r.w.borrow_mut().cursor = caret;
        r.shift2();
        r.assert_shows("ghbdtn ghbdtn", 0);
        assert!(r.eng.actions().is_empty());
    }
}

#[test]
fn protected_clipboard_allows_only_a_verified_keyboard_replacement() {
    for (known_window, selected, expected) in [
        (true, "ghbdtn", "привет"),
        (false, "ghbdtn", "ghbdtn"),
        (true, "ghbdtn\nvbh", "ghbdtn\nvbh"),
    ] {
        let mut r = Rig::new();
        {
            let mut w = r.w.borrow_mut();
            w.locked_clipboard = true;
            w.known_fallback_window = known_window;
        }
        r.select_text(selected);
        r.shift2();
        r.assert_shows(expected, usize::from(expected != selected));
        assert_eq!(r.w.borrow().clipboard, "OLD");
    }
}

#[test]
fn an_unverified_selection_does_not_seed_the_confirmed_word_buffer() {
    let mut r = Rig::new();
    r.w.borrow_mut().word_terminal = None;
    r.select_text("ghbdtn");
    r.shift2();
    r.assert_shows("привет", 1);

    // Далее подтверждена оболочка, но не известен владелец прежнего текста.
    {
        let mut w = r.w.borrow_mut();
        w.word_terminal = Some(TerminalInput {
            window: 10,
            pid: 20,
            app: TerminalApp::Shell,
        });
        w.set_text("KEEP");
    }
    r.type_as("vbh", "us");
    r.shift2();
    assert!(r.text().starts_with("KEEP"), "{}", r.text());
    assert_eq!(
        r.w.borrow()
            .log
            .iter()
            .filter(|line| line.starts_with("bs"))
            .cloned()
            .collect::<Vec<_>>(),
        ["bs 3"]
    );
}

#[test]
fn hotkey_layout_still_corrects_a_verified_word_with_no_selection() {
    for (initial, typed, expected) in [(0, "ghbdtn", "привет"), (1, "руддщ", "hello")] {
        let mut r = Rig::build(&["us", "ru"], SelectionMethod::Paste, false);
        r.focus_word_field("editor field", "aa  zz");
        {
            let mut w = r.w.borrow_mut();
            w.cur = initial;
            w.cursor = 3;
        }
        r.type_text(typed);
        assert!(r.w.borrow().sel.is_none());
        r.shift2();
        r.assert_shows(&format!("aa {expected} zz"), 1 - initial);
        assert_eq!(r.eng.actions()[0].kind, ActionKind::Word);
    }
}

#[test]
fn hotkey_layout_does_not_correct_an_unverified_suffix() {
    let mut r = Rig::build(&["us", "ru"], SelectionMethod::Paste, false);
    r.focus_word_field("editor field", "");
    r.type_text("ghbdtn");
    r.w.borrow_mut().set_text("KEEPZZ");
    r.shift2();
    r.assert_shows("KEEPZZ", 0);
    assert_eq!(r.w.borrow().cur, 0);
}

#[test]
fn selecting_still_works_with_an_unknown_current_layout() {
    let mut r = Rig::build(&["us", "ru"], SelectionMethod::Type, false);
    r.focus_word_field("editor field", "");
    r.select_text("ghbdtn");
    r.shift2();
    r.assert_shows("привет", 1);
    assert_eq!(r.eng.actions()[0].kind, ActionKind::Selection);
}

#[test]
fn hotkey_word_rechecks_the_same_suffix_after_switching() {
    let mut r = Rig::build(&["us", "ru"], SelectionMethod::Paste, false);
    r.focus_word_field("editor field", "");
    r.type_text("ghbdtn");
    r.w.borrow_mut().replace_word_while_toggling = Some("KEEPZZ");
    r.shift2();
    r.assert_shows("KEEPZZ", 1);
    assert_eq!(r.emitted(), 0);
    assert!(r.eng.actions().is_empty());
}

#[test]
fn a_shell_without_atspi_can_retype_a_word_but_opencode_needs_a_selection() {
    for app in [TerminalApp::Shell, TerminalApp::OpenCode] {
        let mut r = Rig::new();
        r.terminal(app);
        let input = r.w.borrow().terminal;
        r.w.borrow_mut().word_terminal = input;
        r.type_text("aa ghbdtn");
        r.shift2();
        if app == TerminalApp::Shell {
            r.assert_shows("aa привет", 1);
            assert_eq!(r.w.borrow().log, ["bs 6", "type 6"]);
        } else {
            r.assert_shows("aa ghbdtn", 0);
            assert_eq!(r.emitted(), 0);
            // The TUI PID proves the active PTY, not which widget owns its
            // input. Explicit input selection still uses the separate path.
            r.press(KeyCode::KEY_ENTER);
            r.w.borrow_mut().set_text("");
            r.type_text("aa ghbdtn");
            for _ in 0..6 {
                r.press_with(&[LS], KeyCode::KEY_LEFT);
            }
            r.w.borrow_mut().sel = Some((3, 9));
            r.shift2();
            r.assert_shows("aa привет", 1);
            assert_eq!(r.w.borrow().log, ["type 6"]);
        }
    }
}
