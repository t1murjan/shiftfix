//! Что движок получает от службы: эмуляцию нажатий, переключение раскладки,
//! выделение и хуки (CapsLock, часы, можно ли исправлять). Здесь только
//! интерфейсы; реализации — `daemon/uinput.rs`, `backend/`, `selection/` и
//! `daemon/mod.rs`.

use anyhow::{Result, bail};
use evdev::KeyCode;

use crate::config::Config;
use crate::keys::Stroke;

/// Эмуляция нажатий.
pub trait Keys {
    /// Новые настройки (задержка эмуляции и т.п.).
    fn configure(&mut self, _cfg: &Config) {}
    fn backspace(&mut self, count: usize) -> Result<()>;
    fn type_strokes(&mut self, strokes: &[Stroke]) -> Result<()>;
    fn combo(&mut self, keys: &[KeyCode]) -> Result<()>;
    /// Зажать `hold`, нажать `tap` `times` раз, отпустить (Super+Space+Space в GNOME).
    fn chord(&mut self, hold: &[KeyCode], tap: KeyCode, times: usize) -> Result<()>;
}

/// Переключение раскладки.
pub trait Backend {
    fn name(&self) -> &'static str;
    /// Коды раскладок xkb, приведённые `keymap::norm_layout` («us», «ru»).
    /// Порядок совпадает с номерами в `current` и `set`. Движок сверяет список
    /// с keymap: если раскладок столько же, таблицы берутся из неё по номерам,
    /// иначе — встроенные по кодам.
    fn layouts(&mut self) -> Result<Vec<String>>;
    /// `None` — текущая раскладка неизвестна (переключение хоткеем).
    fn current(&mut self) -> Result<Option<usize>>;
    /// Включить раскладку `index`.
    fn set(&mut self, index: usize, keys: &mut dyn Keys) -> Result<()>;
    /// Следующая раскладка по кругу (когда текущая неизвестна).
    fn toggle(&mut self, keys: &mut dyn Keys) -> Result<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalApp {
    Shell,
    OpenCode,
}

/// Окно терминала и процесс, которому сейчас принадлежит ввод.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TerminalInput {
    pub window: u64,
    pub pid: u32,
    pub app: TerminalApp,
}

/// Выделенный текст и вставка.
pub trait Selection {
    fn read_primary(&mut self) -> Option<String>;

    /// Окно для проверки слова через временное выделение (адрес и PID).
    fn primary_word_window(&self) -> Option<(u64, u32)> {
        None
    }

    /// Счётчик от потока наблюдения, пока движок занят исправлением.
    fn primary_revision(&self) -> u64 {
        0
    }

    /// Прочитать выделение для исправления. Второе поле `true` означает,
    /// что результат можно скопировать в буфер обмена без замены в приложении.
    /// `allow_copy` разрешает запросить выделение сочетанием копирования.
    fn read_for_fix(
        &mut self,
        _keys: &mut dyn Keys,
        primary_valid: bool,
        _allow_copy: bool,
    ) -> Result<Option<(String, bool)>> {
        Ok(primary_valid
            .then(|| self.read_primary())
            .flatten()
            .map(|text| (text, false)))
    }

    /// Поместить преобразованный текст в буфер обмена.
    fn copy_result(&mut self, _text: &str) -> Result<()> {
        bail!("источник выделения не умеет писать в буфер обмена")
    }

    /// Проверить, что после чтения выделения фокус остался в том же окне.
    fn check_focus(&self) -> Result<()> {
        Ok(())
    }

    /// Не начинать набор вместо вставки без подтверждённого окна.
    fn check_typing_fallback(&self) -> Result<()> {
        bail!("фокус окна не подтверждён")
    }

    fn terminal_input(&self) -> Option<TerminalInput> {
        None
    }

    /// Перед выделением мышью внутри терминального редактора.
    fn before_drag(&mut self) {}

    /// Новый текст, скопированный самим редактором во время выделения.
    fn auto_copied_text(&mut self) -> Option<String> {
        None
    }

    fn paste(&mut self, text: &str, keys: &mut dyn Keys) -> Result<()>;
}

type WordMatches = Box<dyn Fn(&str, &str) -> bool>;

/// О чём ещё движок спрашивает службу.
pub(crate) struct Hooks {
    /// Горит ли CapsLock.
    pub caps_on: Box<dyn FnMut() -> bool>,
    /// Монотонное время, секунды.
    pub clock: Box<dyn Fn() -> f64>,
    /// Почему исправлять сейчас нельзя (`None` — можно): неактивный сеанс и т.п.
    pub guard: Box<dyn FnMut() -> Option<String>>,
    /// Идентификатор редактируемого поля с фокусом.
    pub word_focus: Box<dyn Fn() -> Option<String>>,
    /// Снимок от наблюдателя фокуса, без запросов к приложению.
    pub word_focus_cached: Box<dyn Fn() -> Option<String>>,
    /// Подтверждённое терминальное окно и его единственный foreground-процесс.
    pub word_terminal: Box<dyn Fn() -> Option<TerminalInput>>,
    pub word_matches: WordMatches,
    pub word_suffix_matches: WordMatches,
}
