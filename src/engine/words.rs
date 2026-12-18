//! Последнее слово поля, оставленного после смены фокуса или движения курсора.

use super::*;
use std::time::Duration;

const MAX_FIELDS: usize = 10;
const RETENTION: f64 = 30.0;
const SESSION_CHECK_INTERVAL: f64 = 1.0;

struct ActiveWord {
    target: Option<WordTarget>,
    typed_at: f64,
    can_save: bool,
    caps: bool,
}

/// Окна недостаточно для идентификации поля. Исключение — подтверждённая
/// интерактивная оболочка, куда выбранное окно направляет ввод через один PTY.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WordTarget {
    Editable(String),
    Shell(TerminalInput),
    /// Только непрерывный набор. Окно разрешает сверить PRIMARY, но не Backspace.
    Primary((u64, u32)),
}

pub(super) struct SavedWord {
    pub(super) focus: String,
    pub(super) strokes: Vec<Stroke>,
    pub(super) expected: String,
    pub(super) layout_code: String,
    expires_at: f64,
}

impl SavedWord {
    pub(super) fn is_fresh(&self, now: f64) -> bool {
        now < self.expires_at
    }
}

#[derive(Default)]
pub(super) struct Words {
    active: Option<ActiveWord>,
    saved: VecDeque<SavedWord>,
    next_session_check: f64,
}

impl Words {
    pub(super) fn focus(&self) -> Option<&str> {
        match self.target()? {
            WordTarget::Editable(focus) => Some(focus),
            WordTarget::Shell(_) | WordTarget::Primary(_) => None,
        }
    }

    pub(super) fn target(&self) -> Option<&WordTarget> {
        self.active.as_ref()?.target.as_ref()
    }

    pub(super) fn clear_active(&mut self) {
        self.active = None;
    }

    pub(super) fn clear_saved(&mut self) {
        self.saved.clear();
        self.disable_active_saving();
    }

    pub(super) fn disable_active_saving(&mut self) {
        if let Some(active) = &mut self.active {
            active.can_save = false;
        }
    }

    fn remove(&mut self, focus: &str) -> Option<SavedWord> {
        let index = self.saved.iter().position(|word| word.focus == focus)?;
        self.saved.remove(index)
    }

    fn expire(&mut self, now: f64) {
        self.saved.retain(|word| word.is_fresh(now));
    }
}

impl Engine {
    pub(super) fn refresh_word_focus(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        let current = (self.hooks.word_focus_cached)().or_else(|| {
            self.words.focus()?;
            (self.hooks.word_focus)()
        });
        let changed = match self.words.target() {
            Some(WordTarget::Shell(input)) => {
                current.is_some() || (self.hooks.word_terminal)() != Some(*input)
            }
            Some(WordTarget::Primary(id)) => {
                current.is_some()
                    || self
                        .selection
                        .as_ref()
                        .and_then(|s| s.primary_word_window())
                        != Some(*id)
            }
            _ => self.words.focus() != current.as_deref(),
        };
        if changed {
            self.suspend_word();
            self.layout_dirty = true;
            self.reset("фокус сменился");
        }
    }

    pub(super) fn track_word_typing(&mut self) {
        let now = (self.hooks.clock)();
        if self.buf.is_empty() || self.words.active.is_none() {
            let focus = (self.hooks.word_focus)();
            if let Some(focus) = &focus {
                self.words.remove(focus);
            }
            let target = focus
                .map(WordTarget::Editable)
                .or_else(|| self.fallback_target());
            let caps = matches!(
                target,
                Some(WordTarget::Editable(_) | WordTarget::Primary(_))
            ) && self.word_caps_on();
            let can_save = matches!(target, Some(WordTarget::Editable(_))) && !caps;
            self.words.active = Some(ActiveWord {
                target,
                typed_at: now,
                can_save,
                caps,
            });
        } else if let Some(active) = &mut self.words.active {
            active.typed_at = now;
        }
    }

    /// Текст мог измениться: старое слово этого поля больше не кандидат.
    pub(super) fn invalidate_saved_word(&mut self) {
        if self.words.saved.is_empty() {
            return;
        }
        if let Some(focus) = self.words.focus().map(str::to_owned) {
            self.words.remove(&focus);
        }
        if let Some(focus) = (self.hooks.word_focus)() {
            self.words.remove(&focus);
        }
    }

    pub(super) fn commit_word_field(&mut self) {
        if self.words.saved.is_empty() {
            return;
        }
        // Enter мог уже перевести фокус. Когда набор привязан к полю,
        // это поле известно независимо от нового снимка фокуса.
        let origin = self
            .words
            .focus()
            .map(str::to_owned)
            .or_else(|| (self.hooks.word_focus)());
        if let Some(focus) = origin {
            self.words.remove(&focus);
        } else {
            self.words.clear_saved();
        }
    }

    pub(super) fn suspend_word(&mut self) {
        let Some(ActiveWord {
            target: Some(WordTarget::Editable(focus)),
            typed_at,
            can_save: true,
            ..
        }) = self.words.active.take()
        else {
            return;
        };
        let now = (self.hooks.clock)();
        self.words.expire(now);
        self.words.remove(&focus);
        let expires_at = typed_at + RETENTION;
        if now >= expires_at || self.buf.is_segment() || self.word_caps_on() {
            return;
        }
        let Ok(start) = self.buf.fix_start(self.cfg.max_word_len) else {
            return;
        };
        let strokes = &self.buf.strokes()[start..];
        let Some(layout) = strokes[0].layout else {
            return;
        };
        let Some(layout_code) = self.codes.get(layout) else {
            return;
        };
        if strokes
            .iter()
            .any(|stroke| stroke.key != KeyCode::KEY_SPACE && stroke.layout != Some(layout))
        {
            return;
        }
        let Some(expected) = self.render_word(strokes, Some(layout), false) else {
            return;
        };
        if (self.hooks.guard)().is_some() {
            self.words = Words::default();
            return;
        }
        if self.words.saved.is_empty() {
            self.words.next_session_check = now + SESSION_CHECK_INTERVAL;
        }
        if self.words.saved.len() == MAX_FIELDS {
            self.words.saved.pop_front();
        }
        self.words.saved.push_back(SavedWord {
            focus,
            strokes: strokes.to_vec(),
            expected,
            layout_code: layout_code.clone(),
            expires_at,
        });
    }

    pub(super) fn take_matching_word(&mut self, focus: &str) -> Option<SavedWord> {
        self.words.expire((self.hooks.clock)());
        let word = self.words.saved.iter().find(|word| word.focus == focus)?;
        if !(self.hooks.word_matches)(&word.focus, &word.expected) {
            return None;
        }
        self.words.remove(focus)
    }

    pub(super) fn has_saved_words(&self) -> bool {
        !self.words.saved.is_empty()
    }

    pub(super) fn resume_word(&mut self, target: WordTarget) {
        let caps = self.word_caps_on();
        let can_save = matches!(target, WordTarget::Editable(_)) && !caps;
        self.words.active = Some(ActiveWord {
            target: Some(target),
            typed_at: (self.hooks.clock)(),
            can_save,
            caps,
        });
    }

    pub(super) fn current_word_target(&self) -> Option<WordTarget> {
        (self.hooks.word_focus)()
            .map(WordTarget::Editable)
            .or_else(|| self.fallback_target())
    }

    fn fallback_target(&self) -> Option<WordTarget> {
        if let Some(input) = (self.hooks.word_terminal)() {
            return (input.app == TerminalApp::Shell).then_some(WordTarget::Shell(input));
        }
        self.selection
            .as_ref()?
            .primary_word_window()
            .map(WordTarget::Primary)
    }

    /// Без AT-SPI запрашиваем подтверждение у самого редактора. Старое
    /// содержимое PRIMARY без нового события не даёт права на замену.
    pub(super) fn select_primary_word(
        &mut self,
        focus: &WordTarget,
        start: usize,
        source: Option<usize>,
        target: Option<usize>,
    ) -> Result<Option<String>> {
        let strokes = &self.buf.strokes()[start..];
        if source.is_none() || !target.is_some_and(|i| self.can_retype_word(i, strokes)) {
            return Ok(None);
        }
        let Some(expected) = self.active_word_texts(start, source).pop() else {
            return Ok(None);
        };
        let count = strokes.len();
        let selection = self.selection.as_ref().context("нет источника PRIMARY")?;
        let revision = selection.primary_revision();
        self.selection_ignore_until = (self.hooks.clock)() + SELF_CHANGE_GRACE;
        self.keys
            .chord(&[KeyCode::KEY_LEFTSHIFT], KeyCode::KEY_LEFT, count)?;
        let selection = self.selection.as_mut().context("нет источника PRIMARY")?;
        // Chromium публикует промежуточные выделения и может отстать от uinput.
        for _ in 0..8 {
            thread::sleep(Duration::from_millis(12));
            if selection.primary_revision() != revision
                && selection.read_primary().as_deref() == Some(&expected)
            {
                self.check_word_focus(focus)?;
                return Ok(Some(expected));
            }
        }
        self.check_word_focus(focus)?;
        self.keys.combo(&[KeyCode::KEY_RIGHT])?;
        info!("⇧⇧: редактор не подтвердил последнее слово через PRIMARY");
        Ok(None)
    }

    pub(super) fn active_word_is_recent(&self) -> bool {
        self.words
            .active
            .as_ref()
            .is_some_and(|word| (self.hooks.clock)() < word.typed_at + RETENTION)
    }

    pub(super) fn can_retype_word(&self, target: usize, strokes: &[Stroke]) -> bool {
        self.tables(&self.codes)
            .get(target)
            .and_then(Option::as_ref)
            .is_some_and(|layout| {
                strokes
                    .iter()
                    .all(|stroke| terminal::terminal_char(layout, stroke).is_some())
            })
    }

    pub(super) fn active_word_texts(&self, start: usize, source: Option<usize>) -> Vec<String> {
        let Some(active) = &self.words.active else {
            return Vec::new();
        };
        let strokes = &self.buf.strokes()[start..];
        if source.is_some() {
            return self
                .render_word(strokes, source, active.caps)
                .into_iter()
                .collect();
        }
        let mut texts = Vec::new();
        // Поиск лишь при неизвестной раскладке. Не блокируем обработку на
        // произвольно длинном списке из пользовательского конфига.
        for layout in 0..self.codes.len().min(8) {
            if let Some(text) = self.render_word(strokes, Some(layout), active.caps)
                && !texts.contains(&text)
            {
                texts.push(text);
            }
        }
        texts
    }

    fn render_word(&self, strokes: &[Stroke], source: Option<usize>, caps: bool) -> Option<String> {
        let tables = self.tables(&self.codes);
        strokes
            .iter()
            .map(|stroke| {
                let layout = tables.get(stroke.layout.or(source)?)?.as_ref()?;
                let letter = layout
                    .char_at(stroke.key, false)
                    .is_some_and(char::is_alphabetic);
                let shift = stroke.shift ^ (caps && letter);
                terminal::terminal_char(layout, &Stroke { shift, ..*stroke })
            })
            .collect()
    }

    pub(super) fn word_caps_on(&mut self) -> bool {
        !self.keymap.caps_switches_group && (self.hooks.caps_on)()
    }

    /// Таймер службы освобождает память даже без новых событий ввода.
    pub(crate) fn maintain_words(&mut self) -> Option<Duration> {
        let now = (self.hooks.clock)();
        self.words.expire(now);
        if self.words.saved.is_empty() {
            return None;
        }
        if now >= self.words.next_session_check {
            if (self.hooks.guard)().is_some() {
                self.words = Words::default();
                self.forget_selection();
                self.forget("сеанс сменился");
                return None;
            }
            self.words.next_session_check = now + SESSION_CHECK_INTERVAL;
        }
        let wake = self
            .words
            .saved
            .iter()
            .map(|word| word.expires_at)
            .fold(self.words.next_session_check, f64::min);
        Some(Duration::from_secs_f64(wake - now))
    }
}
