//! Логика без ввода-вывода: события клавиатуры и мыши → решения.
//!
//! Буфер хранит нажатые клавиши (скан-коды + Shift), а не символы. Исправить
//! слово — значит переключить раскладку, стереть N символов и нажать те же
//! клавиши ещё раз; таблицы для этого не нужны.
//!
//! Здесь — разбор событий и исправление, остальное — рядом:
//!
//! - `ports.rs` — через что движок нажимает клавиши, переключает раскладку,
//!   читает выделение и спрашивает службу (`Hooks`);
//! - `taps.rs` — двойной Shift и одиночные Ctrl/Alt/Meta;
//! - `buffer.rs` — буфер нажатий и последнее слово в нём;
//! - `report.rs` — что движок сообщает окну;
//! - `tests.rs` — модель поля ввода и тесты на ней.

mod buffer;
mod ports;
mod report;
mod taps;
mod terminal;
#[cfg(test)]
mod tests;
mod words;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::thread;

use anyhow::{Context, Result, bail};
use evdev::KeyCode;
use log::{debug, error, info, warn};

pub(crate) use ports::Hooks;
pub use ports::{Backend, Keys, Selection, TerminalApp, TerminalInput};
pub use report::{Action, ActionKind, LayoutInfo};

use crate::config::{Config, SelectionMethod};
use crate::keymap::{self, Keymap, Layout};
use crate::keys::{Stroke, is_char, is_ctrl, is_modifier, is_nav, is_neutral, is_shift};
use buffer::Buffer;
use taps::Taps;
use terminal::TerminalTracking;
use words::{SavedWord, WordTarget, Words};

/// Вставку длиннее нельзя «прокрутить» повторным ⇧⇧.
pub(crate) const SEGMENT_MAX: usize = 200;
/// Касание тачпада короче этого считаем кликом (тап).
const TOUCH_TAP_MAX: f64 = 0.3;
/// Удержание кнопки мыши при выделении перетаскиванием.
const MOUSE_SELECT_HOLD: f64 = 0.18;
/// Максимальная пауза между кликами, выделяющими слово.
const MOUSE_DOUBLE_CLICK: f64 = 0.35;
/// Столько секунд после нашей вставки события PRIMARY не учитываются.
const SELF_CHANGE_GRACE: f64 = 2.0;

#[derive(Clone, Copy)]
struct Held {
    any: bool,
    shift: bool,
    modifier: bool,
}

#[derive(Default)]
struct MouseSelection {
    pressed_at: Option<f64>,
    last_click_at: Option<f64>,
    dragged: bool,
    /// Во время нового удержания PRIMARY может прийти до отпускания кнопки.
    pending_primary: Option<bool>,
}

pub(crate) struct Engine {
    cfg: Config,
    backend: Box<dyn Backend>,
    keys: Box<dyn Keys>,
    selection: Option<Box<dyn Selection>>,
    hooks: Hooks,
    keymap: Keymap,
    enabled: bool,
    buf: Buffer,
    words: Words,
    /// Зажатые физические клавиши.
    down: HashSet<KeyCode>,
    /// ⇧⇧ и одиночные Ctrl/Alt/Meta.
    taps: Taps,
    touch_down: HashMap<String, f64>,
    /// В PRIMARY актуальное выделение.
    selection_valid: bool,
    /// Пользователь мог выделить текст мышью или сочетанием клавиш.
    selection_attempted: bool,
    mouse_selection: MouseSelection,
    terminal: TerminalTracking,
    /// До этого времени события PRIMARY — эхо нашей вставки.
    selection_ignore_until: f64,
    /// Раскладка, в которой сейчас набираются буквы.
    layout: Option<usize>,
    /// `layout` могла устареть (сочетание с Shift/Alt/Ctrl, CapsLock, клик,
    /// смена переключателя): перед следующей буквой спросить переключатель.
    layout_dirty: bool,
    /// Коды раскладок с последнего обращения к переключателю (для журнала и
    /// сверки с keymap); пусто — список неизвестен.
    codes: Vec<String>,
    actions: VecDeque<Action>,
    /// Последний ответ `layout_info()` и когда он получен.
    info_cache: Option<(f64, LayoutInfo)>,
}

impl Engine {
    pub fn new(
        cfg: Config,
        backend: Box<dyn Backend>,
        keys: Box<dyn Keys>,
        selection: Option<Box<dyn Selection>>,
        hooks: Hooks,
    ) -> Self {
        Engine {
            cfg,
            backend,
            keys,
            selection,
            hooks,
            keymap: Keymap::default(),
            enabled: true,
            buf: Buffer::default(),
            words: Words::default(),
            down: HashSet::new(),
            taps: Taps::default(),
            touch_down: HashMap::new(),
            selection_valid: false,
            selection_attempted: false,
            mouse_selection: MouseSelection::default(),
            terminal: TerminalTracking::default(),
            selection_ignore_until: 0.0,
            layout: None,
            layout_dirty: true,
            codes: Vec::new(),
            actions: VecDeque::new(),
            info_cache: None,
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) fn selection_enabled(&self) -> bool {
        self.selection.is_some()
    }

    pub(crate) fn set_selection(&mut self, selection: Option<Box<dyn Selection>>) {
        self.selection = selection;
        self.terminal.clear();
        self.forget_selection();
    }

    pub(crate) fn set_config(&mut self, cfg: Config) {
        self.keys.configure(&cfg);
        self.cfg = cfg;
    }

    pub(crate) fn set_backend(&mut self, backend: Box<dyn Backend>) {
        self.backend = backend;
        self.codes.clear(); // список прежнего переключателя
        self.info_cache = None;
        self.layout_dirty = true;
        self.terminal.clear();
        self.words = Words::default();
        self.reset("сменился переключатель раскладки");
    }

    pub(crate) fn set_keymap(&mut self, keymap: Keymap) {
        self.keymap = keymap;
        self.info_cache = None;
        self.terminal.clear();
        self.words.clear_saved();
    }

    // Входящие события.

    pub fn key(&mut self, key: KeyCode, value: i32, ts: f64) {
        match value {
            1 => {
                let held = Held {
                    any: !self.down.is_empty(),
                    shift: self.down.iter().any(|&k| is_shift(k)),
                    modifier: self.down.iter().any(|&k| is_modifier(k)),
                };
                self.down.insert(key);
                if self.enabled {
                    self.press(key, held, ts);
                }
            }
            0 => {
                self.down.remove(&key);
                if self.enabled {
                    self.release(key, ts);
                }
            }
            // Автоповтор на Wayland делает само приложение со своей частотой:
            // сколько символов оно напечатало или стёрло — не узнать.
            2 if self.enabled => {
                if self.terminal.selected.is_some() {
                    self.selection_attempted = false;
                }
                self.terminal.clear();
                self.forget_terminal_position();
                if is_char(key) || key == KeyCode::KEY_BACKSPACE {
                    self.invalidate_saved_word();
                    self.selection_attempted = false;
                    self.reset("автоповтор");
                }
            }
            _ => {}
        }
    }

    pub fn button(&mut self, value: i32, ts: f64, left: bool) {
        if !self.enabled {
            return;
        }
        if !left {
            if value == 1 {
                self.invalidate_saved_word();
                self.forget_selection();
                self.forget("клик");
            }
            return;
        }
        match value {
            1 => {
                self.capture_terminal_mouse(ts);
                self.suspend_word();
                self.selection_valid = false;
                self.selection_attempted = false;
                self.mouse_selection.pressed_at = Some(ts);
                self.mouse_selection.dragged = false;
                self.mouse_selection.pending_primary = None;
                self.forget("клик");
            }
            0 => {
                let Some(pressed) = self.mouse_selection.pressed_at.take() else {
                    return;
                };
                let long_press = ts - pressed > MOUSE_SELECT_HOLD;
                let dragged = self.mouse_selection.dragged;
                self.finish_terminal_mouse(ts, dragged);
                let double_click = self
                    .mouse_selection
                    .last_click_at
                    .is_some_and(|last| (0.0..=MOUSE_DOUBLE_CLICK).contains(&(pressed - last)));
                let pending_primary = self.mouse_selection.pending_primary.take();
                if long_press || double_click || dragged {
                    self.note_selection_attempt();
                    if let Some(valid) = pending_primary {
                        self.selection_valid = valid;
                    }
                }
                self.mouse_selection.last_click_at =
                    (!long_press && !dragged && !self.selection_valid).then_some(ts);
            }
            _ => {}
        }
    }

    pub(crate) fn drag(&mut self) {
        if self.mouse_selection.pressed_at.is_some() {
            self.mouse_selection.dragged = true;
        }
    }

    pub(crate) fn touch(&mut self, device: &str, value: i32, ts: f64) {
        match value {
            1 => {
                self.touch_down.insert(device.to_owned(), ts);
            }
            0 => {
                let tapped = self
                    .touch_down
                    .remove(device)
                    .is_some_and(|start| ts - start <= TOUCH_TAP_MAX);
                if tapped && self.enabled {
                    self.suspend_word();
                    self.forget_selection();
                    self.forget("тап по тачпаду");
                }
            }
            _ => {}
        }
    }

    pub(crate) fn primary_changed(&mut self, size: usize) {
        if !self.enabled {
            return;
        }
        if (self.hooks.clock)() >= self.selection_ignore_until {
            self.selection_valid = size > 0;
            if self.selection_valid {
                self.mouse_selection.last_click_at = None;
            }
            self.mouse_selection.pending_primary = None;
        } else if self.mouse_selection.pressed_at.is_some() {
            self.mouse_selection.pending_primary = Some(size > 0);
        }
    }

    /// После потери событий зажатые клавиши берутся у ядра, буфер и выделение забываются.
    pub(crate) fn resync(&mut self, held: HashSet<KeyCode>) {
        self.down = held;
        self.words = Words::default();
        self.forget_selection();
        self.forget("пересинхронизация");
    }

    pub(crate) fn set_enabled(&mut self, flag: bool) {
        self.enabled = flag;
        self.words = Words::default();
        self.forget_selection();
        self.forget(if flag {
            "снова работаю"
        } else {
            "пауза"
        });
    }

    // Разбор нажатий.

    fn press(&mut self, key: KeyCode, held: Held, ts: f64) {
        self.taps.pressed(key, !held.any, ts);
        if is_shift(key) {
            if held.any {
                // Alt+Shift, Ctrl+Shift, Shift+Shift — возможно, смена раскладки.
                self.layout_dirty = true;
            }
            return;
        }
        if is_modifier(key) {
            self.terminal.clear();
            self.layout_dirty = true;
            return;
        }
        if is_neutral(key) {
            self.terminal.clear();
            self.layout_dirty |= key == KeyCode::KEY_CAPSLOCK;
            if key == KeyCode::KEY_CAPSLOCK {
                self.words.disable_active_saving();
            }
            return;
        }
        let enter = matches!(key, KeyCode::KEY_ENTER | KeyCode::KEY_KPENTER);
        if enter {
            self.commit_word_field();
        }
        let extends_selection = held.shift && is_nav(key);
        if held.modifier {
            self.terminal.selected = None;
            self.forget_terminal_position();
            // Сохраняем выделение при копировании и Ctrl+Shift+стрелках.
            // Alt/Meta могут менять фокус; Ctrl+A пришлёт новое событие PRIMARY.
            let meta = self.down.contains(&KeyCode::KEY_LEFTMETA)
                || self.down.contains(&KeyCode::KEY_RIGHTMETA);
            let alt_or_meta = meta
                || self.down.contains(&KeyCode::KEY_LEFTALT)
                || self.down.contains(&KeyCode::KEY_RIGHTALT);
            let focus_shortcut = alt_or_meta
                && (is_nav(key)
                    || matches!(key, KeyCode::KEY_TAB | KeyCode::KEY_ESC)
                    || (meta && is_char(key)));
            if focus_shortcut {
                self.suspend_word();
            } else if !enter {
                self.invalidate_saved_word();
            }
            let keeps_selection = !alt_or_meta
                && (key == KeyCode::KEY_C || key == KeyCode::KEY_INSERT || extends_selection);
            if !keeps_selection {
                self.forget_selection();
            }
            if !alt_or_meta && (extends_selection || (key == KeyCode::KEY_A && !held.shift)) {
                self.note_selection_attempt();
            }
            self.reset("сочетание клавиш");
            self.layout_dirty = true;
            return;
        }
        if is_char(key) {
            self.typed(key, held.shift, ts);
        } else if key == KeyCode::KEY_BACKSPACE {
            self.refresh_word_focus();
            self.invalidate_saved_word();
            self.forget_selection();
            self.buf.pop();
        } else {
            // Стрелки, Home/End, Enter, Tab, Esc, Delete, F1…
            if extends_selection {
                self.capture_terminal_navigation(key, ts);
                self.note_selection_attempt();
            } else {
                self.forget_selection();
            }
            if is_nav(key) || matches!(key, KeyCode::KEY_TAB | KeyCode::KEY_ESC) {
                self.suspend_word();
            } else if !enter {
                self.invalidate_saved_word();
            }
            self.reset("курсор сдвинулся");
            self.note_terminal_cursor_key(key, !held.any);
            self.layout_dirty = true;
        }
    }

    fn release(&mut self, key: KeyCode, ts: f64) {
        if self.terminal.navigation_released(key, ts) {
            self.selection_attempted = false;
        }
        if is_shift(key) {
            if self.taps.shift_released(ts, &self.cfg) {
                self.trigger(ts);
            }
        } else if self.taps.lone_mod_released(key) && !is_ctrl(key) {
            // Одиночный Alt открывает меню, Meta — лаунчер: фокус ушёл.
            self.suspend_word();
            self.forget_selection();
            self.reset("одиночный Alt/Meta");
            self.forget_terminal_position();
        }
    }

    fn typed(&mut self, key: KeyCode, shift: bool, ts: f64) {
        self.forget_selection();
        self.refresh_word_focus();
        self.track_word_typing();
        if key != KeyCode::KEY_SPACE && (self.layout_dirty || self.buf.at_word_start()) {
            self.layout = self.current_layout();
            self.layout_dirty = false;
        }
        // Мёртвая клавиша (´, ¨ в раскладках с акцентами) печатает не символ, а
        // часть следующего: сколько символов стирать — уже не узнать. Пока
        // список переключателя неизвестен, сверить keymap не с чем — она как есть.
        let layouts = if self.codes.is_empty() {
            Some(self.keymap.layouts.as_slice())
        } else {
            self.keymap_layouts(&self.codes)
        };
        let dead = self
            .layout
            .and_then(|i| layouts?.get(i))
            .is_some_and(|l| l.is_dead(key, shift));
        if dead {
            self.reset("мёртвая клавиша");
            return;
        }
        self.track_terminal_typing(ts);
        self.buf.push(Stroke {
            key,
            shift,
            layout: self.layout,
        });
    }

    /// Набор шёл мимо или курсор ушёл: забыть начатый ⇧⇧, раскладку, в
    /// которой набирали, и буфер.
    fn forget(&mut self, why: &str) {
        self.taps.clear();
        self.layout_dirty = true;
        self.forget_terminal_position();
        self.reset(why);
    }

    fn forget_selection(&mut self) {
        self.selection_valid = false;
        self.selection_attempted = false;
        self.mouse_selection = MouseSelection::default();
        self.terminal.selected = None;
    }

    fn note_selection_attempt(&mut self) {
        self.selection_attempted = true;
        self.selection_ignore_until = 0.0;
    }

    /// Забыть только буфер. В отличие от `forget`, начатый ⇧⇧ и раскладка
    /// остаются: клик прерывает ⇧⇧ (`forget`), а автоповтор — нет (`reset`).
    fn reset(&mut self, why: &str) {
        if !self.buf.is_empty() {
            debug!("буфер сброшен: {why}");
        }
        self.buf.clear();
        self.words.clear_active();
        self.terminal.clear_typed();
    }

    /// Дальше набор идёт в раскладке `layout`; `None` — какая включена,
    /// неизвестно: спросить у переключателя перед следующей буквой.
    fn switched_to(&mut self, layout: Option<usize>) {
        self.layout = layout;
        self.layout_dirty = layout.is_none();
    }

    fn current_layout(&mut self) -> Option<usize> {
        self.backend.current().unwrap_or_else(|err| {
            debug!("текущая раскладка неизвестна: {err:#}");
            None
        })
    }

    // Исправление.

    pub(crate) fn trigger(&mut self, ts: f64) {
        self.mouse_selection.last_click_at = None;
        if let Some(reason) = (self.hooks.guard)() {
            info!("⇧⇧ пропущен: {reason}");
            self.words = Words::default();
            self.forget_selection();
            self.reset("исправлять нельзя");
            return;
        }
        let allow_copy = self.cfg.selection && self.selection_attempted && self.buf.is_empty();
        let result = if (self.selection_valid || allow_copy) && self.selection.is_some() {
            self.invalidate_saved_word();
            self.fix_selection(allow_copy, ts)
        } else {
            self.fix_focused_word()
        };
        if let Err(err) = result {
            error!("{err:#}");
            self.reset("ошибка");
        }
    }

    fn fix_focused_word(&mut self) -> Result<()> {
        if self.buf.is_empty() && !self.has_saved_words() {
            debug!("⇧⇧: исправлять нечего");
            return Ok(());
        }
        let target = self.current_word_target();
        if !self.buf.is_empty() {
            if let Some(target) = &target
                && self.words.target() == Some(target)
                && (matches!(target, WordTarget::Editable(_)) || self.active_word_is_recent())
            {
                return self.fix_word(target.clone());
            }
            self.suspend_word();
            self.reset("фокус сменился или не подтверждён");
        }
        if let Some(WordTarget::Editable(focus)) = target
            && let Some(word) = self.take_matching_word(&focus)
        {
            self.fix_saved_word(word)?;
        }
        Ok(())
    }

    fn fix_word(&mut self, focus: WordTarget) -> Result<()> {
        let undo = self.buf.is_segment();
        let start = match self.buf.fix_start(self.cfg.max_word_len) {
            Ok(start) => start,
            Err(why) => {
                debug!("⇧⇧: {why}");
                return Ok(());
            }
        };
        // Слово вместе с пробелами после него.
        let count = self.buf.strokes().len() - start;
        let source = self.buf.strokes()[start].layout;
        let target = self.next_layout(source)?;
        if let Some(t) = target
            && self.has_dead_key(t, &self.buf.strokes()[start..])
        {
            // Мёртвая клавиша напечатает не символ, а часть следующего: слово
            // вышло бы другим, а повторный ⇧⇧ стёр бы лишнее.
            info!(
                "⇧⇧: в раскладке {} среди этих клавиш есть мёртвая — слово не исправить",
                self.label(Some(t))
            );
            return Ok(());
        }
        self.check_word_focus(&focus)?;
        let expected = match &focus {
            WordTarget::Editable(focus) => {
                // У переключателя через хоткей текущая раскладка может быть
                // неизвестна. Проверяем, во что эти клавиши могли превратиться
                // в настроенных раскладках, но доверяем только тексту поля.
                let Some(expected) = self
                    .active_word_texts(start, source)
                    .into_iter()
                    .find(|text| (self.hooks.word_suffix_matches)(focus, text))
                else {
                    self.reset("текст у курсора не подтверждён");
                    return Ok(());
                };
                Some(expected)
            }
            WordTarget::Shell(_) => None,
            WordTarget::Primary(_) => {
                if undo {
                    self.reset("нет подтверждения поля вставленного фрагмента");
                    return Ok(());
                }
                let Some(text) = self.select_primary_word(&focus, start, source, target)? else {
                    self.reset("нет подтверждения слова через PRIMARY");
                    return Ok(());
                };
                Some(text)
            }
        };
        self.switch(target)?;
        self.check_word_focus(&focus)?;
        if let (WordTarget::Editable(focus), Some(expected)) = (&focus, &expected)
            && !(self.hooks.word_suffix_matches)(focus, expected)
        {
            self.layout_dirty = true;
            self.reset("текст у курсора изменился при переключении");
            return Ok(());
        }
        self.terminal.clear_typed();
        if matches!(focus, WordTarget::Primary(_)) {
            let text = self.selection.as_mut().and_then(|s| s.read_primary());
            if text != expected {
                self.layout_dirty = true;
                self.reset("выделение изменилось при переключении");
                return Ok(());
            }
        } else {
            self.keys.backspace(count)?;
        }
        self.check_word_focus(&focus)?;
        self.keys.type_strokes(&self.buf.strokes()[start..])?;
        if matches!(focus, WordTarget::Primary(_)) {
            self.selection_ignore_until = (self.hooks.clock)() + SELF_CHANGE_GRACE;
        }
        self.buf.retyped(start, target);
        self.resume_word(focus);
        self.switched_to(target);
        let kind = if undo {
            ActionKind::Undo
        } else {
            ActionKind::Word
        };
        self.record(kind, count, source, target);
        info!(
            "слово: {count} нажатий, {} → {}",
            self.label(source),
            self.label(target)
        );
        Ok(())
    }

    fn fix_saved_word(&mut self, word: SavedWord) -> Result<()> {
        let Some(source) = word.strokes[0].layout else {
            return Ok(());
        };
        let Some(target) = self.next_layout(Some(source))? else {
            return Ok(());
        };
        if self.codes.get(source) != Some(&word.layout_code)
            || self.word_caps_on()
            || !self.can_retype_word(target, &word.strokes)
        {
            return Ok(());
        }
        let Some(current) = self.backend.current()? else {
            return Ok(());
        };
        let focus = WordTarget::Editable(word.focus.clone());
        self.check_word_focus(&focus)?;
        self.switch_from(Some(current), target)?;
        self.layout_dirty = true;
        if !word.is_fresh((self.hooks.clock)())
            || !(self.hooks.word_matches)(&word.focus, &word.expected)
            || !word.is_fresh((self.hooks.clock)())
        {
            return Ok(());
        }
        let count = word.strokes.len();
        self.keys.backspace(count)?;
        self.check_word_focus(&focus)?;
        self.keys.type_strokes(&word.strokes)?;
        for stroke in word.strokes {
            self.buf.push(Stroke {
                layout: Some(target),
                ..stroke
            });
        }
        self.resume_word(focus);
        self.switched_to(Some(target));
        self.record(ActionKind::Word, count, Some(source), Some(target));
        info!(
            "слово: {count} нажатий, {} → {}",
            self.label(Some(source)),
            self.label(Some(target))
        );
        Ok(())
    }

    fn check_word_focus(&mut self, target: &WordTarget) -> Result<()> {
        if self.current_word_target().as_ref() != Some(target) {
            self.layout_dirty = true;
            bail!("фокус сменился во время исправления слова");
        }
        Ok(())
    }

    /// Раскладка после `src`; `None` — текущая неизвестна (переключение хоткеем).
    fn next_layout(&mut self, src: Option<usize>) -> Result<Option<usize>> {
        self.codes = self.backend.layouts()?;
        let count = self.codes.len();
        let src = match src {
            Some(s) if s < count => Some(s),
            _ => self.backend.current()?,
        };
        match src {
            None => Ok(None),
            Some(_) if count < 2 => bail!("настроена только одна раскладка"),
            Some(s) => Ok(Some((s + 1) % count)),
        }
    }

    /// Переключить на `target`; `None` — просто на следующую.
    fn switch(&mut self, target: Option<usize>) -> Result<()> {
        self.info_cache = None;
        match target {
            None => self.backend.toggle(self.keys.as_mut())?,
            Some(t) => self.backend.set(t, self.keys.as_mut())?,
        }
        thread::sleep(self.cfg.switch_delay);
        Ok(())
    }

    /// Переключить с `current` на `target`: текущая неизвестна — просто на
    /// следующую, `target` уже включена — ничего не делать.
    fn switch_from(&mut self, current: Option<usize>, target: usize) -> Result<()> {
        if current == Some(target) {
            return Ok(());
        }
        self.switch(current.map(|_| target))
    }

    /// Есть ли среди `strokes` мёртвая клавиша раскладки `layout`.
    fn has_dead_key(&self, layout: usize, strokes: &[Stroke]) -> bool {
        self.keymap_layouts(&self.codes)
            .and_then(|l| l.get(layout))
            .is_some_and(|l| strokes.iter().any(|s| l.is_dead(s.key, s.shift)))
    }

    /// Раскладки keymap, если их столько же, сколько у переключателя (`codes`).
    /// Иначе один и тот же номер в keymap и у переключателя может означать
    /// разные раскладки.
    fn keymap_layouts(&self, codes: &[String]) -> Option<&[Arc<Layout>]> {
        let layouts = &self.keymap.layouts;
        (!layouts.is_empty() && layouts.len() == codes.len()).then_some(layouts.as_slice())
    }

    /// Таблицы по индексам раскладок: из keymap, если она совпадает со списком
    /// переключателя, иначе встроенные по кодам.
    fn tables(&self, codes: &[String]) -> Vec<Option<Arc<Layout>>> {
        match self.keymap_layouts(codes) {
            Some(layouts) => layouts.iter().cloned().map(Some).collect(),
            None => codes.iter().map(|c| keymap::builtin(c)).collect(),
        }
    }

    fn fix_selection(&mut self, allow_copy: bool, ts: f64) -> Result<()> {
        let primary_valid = self.selection_valid;
        let terminal = self
            .mouse_selection
            .pressed_at
            .is_none()
            .then(|| self.terminal.take_selection(ts))
            .flatten();
        self.forget_selection();
        if !primary_valid
            && let Some(candidate) = terminal.as_ref()
            && candidate.input.app == TerminalApp::OpenCode
        {
            self.fix_opencode_selection(candidate)?;
            return Ok(());
        }
        let Some((text, copy_only)) = self.read_selection(primary_valid, allow_copy)? else {
            return Ok(());
        };
        if copy_only
            && let Some(candidate) = terminal.as_ref()
            && candidate.input.app == TerminalApp::Shell
            && self.fix_shell_selection(candidate, &text)?
        {
            return Ok(());
        }
        self.codes = self.backend.layouts()?;
        let current = self.backend.current()?;
        let Some([(src, from), (tgt, to)]) = self.choose_layouts(&text, current) else {
            warn!(
                "нет таблиц для раскладок {:?} — выделение не исправить",
                self.codes
            );
            return Ok(());
        };
        let how = if copy_only {
            let converted = keymap::convert_text(&text, &from, &to);
            let selection = self
                .selection
                .as_mut()
                .context("нечем скопировать выделение")?;
            self.selection_ignore_until = (self.hooks.clock)() + SELF_CHANGE_GRACE;
            selection.copy_result(&converted)?;
            self.selection_ignore_until = (self.hooks.clock)() + SELF_CHANGE_GRACE;
            self.reset("исправленное выделение скопировано");
            "копирование"
        } else {
            let how = self.replace_selection(&text, &from, &to, tgt, current)?;
            self.switched_to(current.map(|_| tgt));
            how
        };
        let length = text.chars().count();
        self.record(ActionKind::Selection, length, Some(src), Some(tgt));
        info!(
            "выделение: {length} символов, {} → {} ({how})",
            self.label(Some(src)),
            self.label(Some(tgt))
        );
        Ok(())
    }

    /// Текст выделения, если его можно исправить.
    fn read_selection(
        &mut self,
        primary_valid: bool,
        allow_copy: bool,
    ) -> Result<Option<(String, bool)>> {
        let selection = self
            .selection
            .as_mut()
            .context("нечем прочитать выделение")?;
        let Some((text, copy_only)) = selection
            .read_for_fix(self.keys.as_mut(), primary_valid, allow_copy)?
            .filter(|(t, _)| !t.is_empty())
        else {
            debug!("⇧⇧: выделение пустое");
            return Ok(None);
        };
        let length = text.chars().count();
        if length > self.cfg.max_selection {
            info!("выделение длиннее max_selection ({length}), пропускаю");
            return Ok(None);
        }
        Ok(Some((text, copy_only)))
    }

    /// В какой раскладке набран `text` и в какую его перевести: номера
    /// раскладок и их таблицы. `None` — таблиц для этого нет.
    fn choose_layouts(
        &self,
        text: &str,
        current: Option<usize>,
    ) -> Option<[(usize, Arc<Layout>); 2]> {
        let tables = self.tables(&self.codes);
        let src = keymap::detect_source(text, &tables, current)?;
        let tgt = keymap::next_with_table(src, &tables)?;
        Some([(src, tables[src].clone()?), (tgt, tables[tgt].clone()?)])
    }

    fn check_selection_focus(&self) -> Result<()> {
        self.selection
            .as_ref()
            .context("нечем заменить выделение")?
            .check_focus()
    }

    /// Заменить выделенный `text` тем, что дали бы те же клавиши в раскладке
    /// `tgt` (таблицы `from` и `to`), и переключиться на неё. Возвращает, как
    /// заменено: набором или вставкой.
    fn replace_selection(
        &mut self,
        text: &str,
        from: &Layout,
        to: &Layout,
        tgt: usize,
        current: Option<usize>,
    ) -> Result<&'static str> {
        // CapsLock, переключающий раскладку, регистр не меняет.
        let caps = !self.keymap.caps_switches_group && (self.hooks.caps_on)();
        let plan = keymap::plan_strokes(text, from, to, caps, tgt);
        self.check_selection_focus()?;
        let origin = self.current_word_target();
        // Наша вставка сама меняет PRIMARY и буфер обмена. Отсчёт — и до неё:
        // если она оборвётся ошибкой, второй установки ниже не будет.
        self.selection_ignore_until = (self.hooks.clock)() + SELF_CHANGE_GRACE;

        let how = match &plan {
            Some(strokes) if self.cfg.selection_method == SelectionMethod::Type => {
                self.switch_from(current, tgt)?;
                self.check_selection_focus()?;
                self.keys.type_strokes(strokes)?; // набор поверх выделения заменяет его
                "набор"
            }
            _ => {
                if self.cfg.selection_method == SelectionMethod::Type {
                    info!(
                        "выделение не набрать клавишами (переводы строк или символы вне \
                         раскладки) — вставляю через буфер обмена"
                    );
                }
                let converted = keymap::convert_text(text, from, to);
                // Выделение прочитано из этого же источника, так что он есть.
                let selection = self
                    .selection
                    .as_mut()
                    .context("нечем вставить выделение")?;
                match selection.paste(&converted, self.keys.as_mut()) {
                    Ok(()) => {
                        self.switch_from(current, tgt)?;
                        "вставка"
                    }
                    Err(err)
                        if err.is::<crate::selection::ClipboardNotPreservable>()
                            && plan.is_some() =>
                    {
                        selection.check_typing_fallback()?;
                        let strokes = plan.as_ref().expect("план набора");
                        info!("буфер не трогаю, заменяю выделение набором");
                        self.switch_from(current, tgt)?;
                        self.selection
                            .as_ref()
                            .expect("источник")
                            .check_typing_fallback()?;
                        self.keys.type_strokes(strokes)?;
                        "набор"
                    }
                    Err(err) => return Err(err),
                }
            }
        };
        // Вставка и набор бывают долгими (до нескольких секунд), а события
        // PRIMARY за это время движок разберёт только теперь: отсчёт заново.
        self.selection_ignore_until = (self.hooks.clock)() + SELF_CHANGE_GRACE;
        match (plan, origin) {
            (Some(strokes), Some(focus))
                if !matches!(focus, WordTarget::Primary(_))
                    && strokes.len() <= SEGMENT_MAX
                    && self.current_word_target().as_ref() == Some(&focus) =>
            {
                // Повторный ⇧⇧ переведёт фрагмент в следующую раскладку.
                // Без подтверждённого поля не сохраняем нажатия: подтверждённый
                // позднее фокус не должен принять их за своё непрерывное слово.
                self.buf.set_segment(strokes);
                self.resume_word(focus);
            }
            _ => self.reset("выделение заменено"),
        }
        Ok(how)
    }
}
