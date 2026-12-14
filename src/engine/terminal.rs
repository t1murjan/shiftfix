//! Исправление выделенного фрагмента недавнего ввода терминала.

use std::ops::Range;

use super::*;

/// Между набором, выделением и исправлением не должно быть долгой паузы.
const FRESH_SECONDS: f64 = 5.0;
/// Долгое нажатие стрелки приложение могло повторить само.
const NAV_HOLD_MAX: f64 = 0.18;

#[derive(Default)]
pub(super) struct TerminalTracking {
    typed: Option<RecentInput>,
    line_start: Option<TerminalInput>,
    cursor: Cursor,
    uncertain: HashSet<TerminalInput>,
    pub(super) selected: Option<Candidate>,
}

#[derive(Default)]
enum Cursor {
    #[default]
    Unobserved,
    Other,
    OpenCode(TerminalInput),
}

struct RecentInput {
    input: TerminalInput,
    at: f64,
    whole_line: bool,
    at_end: bool,
}

pub(super) struct Candidate {
    pub(super) input: TerminalInput,
    strokes: Vec<Stroke>,
    at: f64,
    at_end: bool,
    gesture: Gesture,
}

enum Gesture {
    Mouse {
        dragged: bool,
    },
    Navigation {
        count: usize,
        home: bool,
        pressed: Option<(KeyCode, f64)>,
    },
}

#[derive(Clone, Copy)]
enum Replace {
    Backspace,
    Selected,
    Reselect,
}

impl TerminalTracking {
    pub(super) fn clear(&mut self) {
        self.clear_typed();
        self.selected = None;
    }

    pub(super) fn clear_typed(&mut self) {
        self.typed = None;
        self.line_start = None;
    }

    fn observe_cursor(&mut self, input: Option<TerminalInput>) {
        self.cursor = input
            .filter(|input| input.app == TerminalApp::OpenCode)
            .map_or(Cursor::Other, Cursor::OpenCode);
    }

    pub(super) fn take_selection(&mut self, ts: f64) -> Option<Candidate> {
        self.selected
            .take()
            .filter(|candidate| recent(candidate.at, ts))
    }

    /// Возвращает `true`, если это был слишком долгий нажим для подсчёта стрелок.
    pub(super) fn navigation_released(&mut self, key: KeyCode, ts: f64) -> bool {
        let Some(Candidate {
            gesture: Gesture::Navigation { pressed, .. },
            ..
        }) = &mut self.selected
        else {
            return false;
        };
        let too_long = pressed
            .take_if(|(code, _)| *code == key)
            .is_some_and(|(_, at)| !(0.0..=NAV_HOLD_MAX).contains(&(ts - at)));
        if too_long {
            self.selected = None;
        }
        too_long
    }
}

impl Engine {
    pub(super) fn terminal_input(&self) -> Option<TerminalInput> {
        self.selection.as_ref()?.terminal_input()
    }

    pub(super) fn forget_terminal_position(&mut self) {
        // Между попытками набора используем последнее известное окно.
        // Только при первом событии может ещё не быть снимка процесса.
        if matches!(self.terminal.cursor, Cursor::Unobserved) {
            let input = self.terminal_input();
            self.terminal.observe_cursor(input);
        }
        if let Cursor::OpenCode(input) = self.terminal.cursor {
            self.terminal.uncertain.insert(input);
        }
    }

    pub(super) fn note_terminal_cursor_key(&mut self, key: KeyCode, alone: bool) {
        let enter = matches!(key, KeyCode::KEY_ENTER | KeyCode::KEY_KPENTER);
        if alone && (enter || key == KeyCode::KEY_END) {
            let input = self.terminal_input();
            self.terminal.observe_cursor(input);
            if let Some(input) = input {
                self.terminal.uncertain.remove(&input);
                self.terminal.line_start = enter.then_some(input);
            }
        } else {
            self.forget_terminal_position();
        }
    }

    pub(super) fn track_terminal_typing(&mut self, ts: f64) {
        if self.buf.is_empty() {
            let line_start = self.terminal.line_start.take();
            let input = self.terminal_input();
            self.terminal.observe_cursor(input);
            self.terminal.typed = input.map(|input| RecentInput {
                input,
                at: ts,
                whole_line: line_start == Some(input),
                at_end: !self.terminal.uncertain.contains(&input),
            });
        } else if let Some(typed) = self.terminal.typed.as_mut() {
            if recent(typed.at, ts) {
                typed.at = ts;
            } else {
                self.terminal.clear_typed();
            }
        }
    }

    fn terminal_candidate(&mut self, ts: f64, gesture: Gesture) -> Option<Candidate> {
        let typed = self.terminal.typed.as_ref()?;
        if self.buf.is_empty()
            || self.buf.is_segment()
            || !recent(typed.at, ts)
            || self.terminal_input() != Some(typed.input)
            || (!self.keymap.caps_switches_group && (self.hooks.caps_on)())
            || (typed.input.app == TerminalApp::OpenCode
                && matches!(gesture, Gesture::Mouse { .. })
                && !typed.at_end)
        {
            return None;
        }
        Some(Candidate {
            input: typed.input,
            strokes: self.buf.strokes().to_vec(),
            at: ts,
            at_end: typed.at_end,
            gesture,
        })
    }

    pub(super) fn capture_terminal_mouse(&mut self, ts: f64) {
        let previous = self.terminal.take_selection(ts);
        if !self.down.is_empty() {
            return;
        }
        let candidate = self
            .terminal_candidate(ts, Gesture::Mouse { dragged: false })
            .or_else(|| {
                // Второй клик идёт уже после сброса основного буфера первым.
                let double_click = self
                    .mouse_selection
                    .last_click_at
                    .is_some_and(|at| (0.0..=MOUSE_DOUBLE_CLICK).contains(&(ts - at)));
                previous.filter(|candidate| {
                    double_click
                        && matches!(candidate.gesture, Gesture::Mouse { dragged: false })
                        && self.terminal_input() == Some(candidate.input)
                })
            });
        if candidate
            .as_ref()
            .is_some_and(|c| c.input.app == TerminalApp::OpenCode)
            && let Some(selection) = self.selection.as_mut()
        {
            selection.before_drag();
        }
        self.terminal.selected = candidate;
    }

    pub(super) fn finish_terminal_mouse(&mut self, ts: f64, dragged: bool) {
        self.terminal.selected = self.terminal.take_selection(ts).and_then(|mut candidate| {
            if let Gesture::Mouse { dragged: recorded } = &mut candidate.gesture {
                *recorded = dragged;
                candidate.at = ts;
                Some(candidate)
            } else {
                None
            }
        });
    }

    pub(super) fn capture_terminal_navigation(&mut self, key: KeyCode, ts: f64) {
        let previous = self.terminal.take_selection(ts);
        if !matches!(key, KeyCode::KEY_LEFT | KeyCode::KEY_HOME)
            || self.mouse_selection.pressed_at.is_some()
            || self.down.iter().any(|&k| k != key && !is_shift(k))
        {
            return;
        }
        let home = key == KeyCode::KEY_HOME;
        if home
            && (!self
                .terminal
                .typed
                .as_ref()
                .is_some_and(|typed| typed.whole_line)
                || self.buf.is_cut())
        {
            return;
        }
        let mut candidate = if let Some(previous) = previous {
            previous
        } else if let Some(candidate) = self.terminal_candidate(
            ts,
            Gesture::Navigation {
                count: 0,
                home,
                pressed: None,
            },
        ) {
            candidate
        } else {
            return;
        };
        if candidate.input.app != TerminalApp::OpenCode {
            return;
        }
        let Gesture::Navigation {
            count,
            home: already_home,
            pressed,
        } = &mut candidate.gesture
        else {
            return;
        };
        if *already_home != home || pressed.is_some() {
            return;
        }
        *count = if home {
            candidate.strokes.len()
        } else {
            *count + 1
        };
        if *count > candidate.strokes.len() {
            return;
        }
        *pressed = Some((key, ts));
        candidate.at = ts;
        self.terminal.selected = Some(candidate);
    }

    pub(super) fn fix_shell_selection(
        &mut self,
        candidate: &Candidate,
        text: &str,
    ) -> Result<bool> {
        if !matches!(candidate.gesture, Gesture::Mouse { .. }) {
            return Ok(false);
        }
        self.fix_terminal_span(
            candidate,
            text.chars().count(),
            Some(text),
            Replace::Backspace,
        )
    }

    pub(super) fn fix_opencode_selection(&mut self, candidate: &Candidate) -> Result<()> {
        match candidate.gesture {
            Gesture::Navigation {
                count,
                home,
                pressed: None,
            } if home || candidate.at_end => {
                let replace = if home {
                    Replace::Reselect
                } else {
                    Replace::Selected
                };
                self.fix_terminal_span(candidate, count, None, replace)?;
            }
            Gesture::Mouse { dragged: true } if self.terminal_input() == Some(candidate.input) => {
                let Some(text) = self.selection.as_mut().and_then(|s| s.auto_copied_text()) else {
                    return Ok(());
                };
                self.fix_terminal_span(
                    candidate,
                    text.chars().count(),
                    Some(&text),
                    Replace::Reselect,
                )?;
            }
            _ => {}
        }
        Ok(())
    }

    fn fix_terminal_span(
        &mut self,
        candidate: &Candidate,
        count: usize,
        selected_text: Option<&str>,
        replace: Replace,
    ) -> Result<bool> {
        if count == 0
            || count > self.cfg.max_selection
            || self.terminal_input() != Some(candidate.input)
            || (!self.keymap.caps_switches_group && (self.hooks.caps_on)())
        {
            return Ok(false);
        }
        self.codes = self.backend.layouts()?;
        let tables = self.tables(&self.codes);
        let Some(span) = terminal_span(&candidate.strokes, &tables, count, selected_text) else {
            return Ok(false);
        };
        let right = candidate.strokes.len() - span.end;
        let strokes = &candidate.strokes[span];
        let Some((source, target)) = checked_terminal_layouts(strokes, &tables) else {
            return Ok(false);
        };
        let Some(current) = self.backend.current()? else {
            return Ok(false);
        };

        self.check_terminal_input(candidate.input)?;
        self.switch_from(Some(current), target)?;
        self.check_terminal_input(candidate.input)?;
        self.selection_ignore_until = (self.hooks.clock)() + SELF_CHANGE_GRACE;
        if matches!(replace, Replace::Reselect) {
            self.keys.combo(&[KeyCode::KEY_END])?;
        }
        // OpenCode включает лишний символ при выделении влево из середины
        // строки. Внутренний фрагмент выделяем от его начала вправо.
        let forward = matches!(replace, Replace::Reselect) && right > 0;
        let left = if forward { right + count } else { right };
        if left > 0 {
            self.keys.chord(&[], KeyCode::KEY_LEFT, left)?;
            self.check_terminal_input(candidate.input)?;
        }
        match replace {
            Replace::Backspace => self.keys.backspace(count)?,
            Replace::Reselect => {
                let direction = if forward {
                    KeyCode::KEY_RIGHT
                } else {
                    KeyCode::KEY_LEFT
                };
                self.keys
                    .chord(&[KeyCode::KEY_LEFTSHIFT], direction, count)?;
            }
            Replace::Selected => {}
        }
        if !matches!(replace, Replace::Selected) {
            self.check_terminal_input(candidate.input)?;
        }
        self.keys.type_strokes(strokes)?;
        if right > 0 {
            self.check_terminal_input(candidate.input)?;
            self.keys.chord(&[], KeyCode::KEY_RIGHT, right)?;
        }
        self.selection_ignore_until = (self.hooks.clock)() + SELF_CHANGE_GRACE;
        self.switched_to(Some(target));
        self.reset("исправлен ввод в терминале");
        if candidate.at_end {
            self.terminal.uncertain.remove(&candidate.input);
        }
        self.record(ActionKind::Selection, count, Some(source), Some(target));
        info!(
            "ввод в терминале: {count} символов, {} → {}",
            self.label(Some(source)),
            self.label(Some(target))
        );
        Ok(true)
    }

    fn check_terminal_input(&self, input: TerminalInput) -> Result<()> {
        if self.terminal_input() != Some(input) {
            bail!("ввод в терминале сменился");
        }
        Ok(())
    }
}

fn terminal_span(
    strokes: &[Stroke],
    tables: &[Option<Arc<Layout>>],
    count: usize,
    selected: Option<&str>,
) -> Option<Range<usize>> {
    let tail = strokes.len().checked_sub(count)?..strokes.len();
    let Some(text) = selected else {
        return Some(tail);
    };
    // Проверяем всю известную часть ввода: стрелки должны пройти ровно по
    // известным символам, а совпадение можно использовать только одно.
    let typed: Vec<_> = strokes
        .iter()
        .map(|stroke| terminal_char(tables.get(stroke.layout?)?.as_ref()?, stroke))
        .collect::<Option<_>>()?;
    let needle: Vec<_> = text.chars().collect();
    let mut matching = typed
        .windows(count)
        .enumerate()
        .filter(|(_, span)| *span == needle);
    let (start, _) = matching.next()?;
    matching.next().is_none().then_some(start..start + count)
}

fn checked_terminal_layouts(
    strokes: &[Stroke],
    tables: &[Option<Arc<Layout>>],
) -> Option<(usize, usize)> {
    let source = strokes.first()?.layout?;
    if tables.len() < 2 {
        return None;
    }
    let target = (source + 1) % tables.len();
    let from = tables.get(source)?.as_ref()?;
    let to = tables.get(target)?.as_ref()?;
    let mut has_text = false;
    for stroke in strokes {
        if stroke.layout != Some(source) {
            return None;
        }
        has_text |= terminal_char(from, stroke)? != ' ';
        terminal_char(to, stroke)?;
    }
    has_text.then_some((source, target))
}

fn recent(start: f64, now: f64) -> bool {
    (0.0..=FRESH_SECONDS).contains(&(now - start))
}

pub(super) fn terminal_char(layout: &Layout, stroke: &Stroke) -> Option<char> {
    if layout.is_dead(stroke.key, stroke.shift) {
        return None;
    }
    // Учитываем печатный ASCII и одиночные регистровые буквы в таблице.
    // U+0345 имеет регистр, но присоединяется к предшествующему символу.
    layout.char_at(stroke.key, stroke.shift).filter(|&ch| {
        ch == ' '
            || ch.is_ascii_graphic()
            || (ch.is_alphabetic() && ch != '\u{0345}' && !ch.to_lowercase().eq(ch.to_uppercase()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_chars_include_printable_punctuation_and_cased_letters() {
        let layout = Layout::from_pairs(
            "test",
            [
                (KeyCode::KEY_1, [Some(','), Some('é')]),
                (KeyCode::KEY_2, [Some('β'), Some('ї')]),
                (KeyCode::KEY_3, [Some('\t'), Some('\n')]),
                (KeyCode::KEY_4, [Some('\u{0301}'), Some('\u{0345}')]),
                (KeyCode::KEY_5, [Some('x'), Some('\u{200d}')]),
            ],
        )
        .with_dead([(KeyCode::KEY_5, false)]);
        for (key, expected) in [
            (KeyCode::KEY_1, [Some(','), Some('é')]),
            (KeyCode::KEY_2, [Some('β'), Some('ї')]),
            (KeyCode::KEY_3, [None, None]),
            (KeyCode::KEY_4, [None, None]),
            (KeyCode::KEY_5, [None, None]),
        ] {
            let actual = [false, true].map(|shift| {
                terminal_char(
                    &layout,
                    &Stroke {
                        key,
                        shift,
                        layout: Some(0),
                    },
                )
            });
            assert_eq!(actual, expected);
        }
    }
}
