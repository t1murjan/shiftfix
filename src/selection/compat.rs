use anyhow::{Result, ensure};
use evdev::KeyCode;
use serde_json::Value;

use super::x11;
use crate::engine::Keys;
use crate::keys::Stroke;
use crate::sys::{env, proc};

const COPY: &[KeyCode] = &[KeyCode::KEY_LEFTCTRL, KeyCode::KEY_INSERT];
const TERMINAL_COPY: &[KeyCode] = &[
    KeyCode::KEY_LEFTCTRL,
    KeyCode::KEY_LEFTSHIFT,
    KeyCode::KEY_C,
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Terminal {
    Standard,
    PrimaryOnly,
}

pub(super) fn copy_shortcut(terminal: Option<Terminal>) -> Option<&'static [KeyCode]> {
    match terminal {
        Some(Terminal::Standard) => Some(TERMINAL_COPY),
        Some(Terminal::PrimaryOnly) => None,
        None => Some(COPY),
    }
}

pub(super) struct ActiveWindow {
    id: WindowId,
    pub terminal: Option<Terminal>,
}

enum WindowId {
    Hyprland { address: u64, hyprctl: String },
    X11(u32),
}

impl ActiveWindow {
    pub fn current() -> Option<Self> {
        if env::hyprland_running() {
            return Self::hyprland("hyprctl");
        }
        // XWayland не знает, какое нативное окно Wayland сейчас в фокусе.
        if env::wayland_display().is_some() {
            return None;
        }
        let (id, wm_class) = x11::active_window()?;
        let terminal = wm_class.and_then(|class| {
            [class.class(), class.instance()]
                .iter()
                .filter_map(|name| std::str::from_utf8(name).ok())
                .find_map(terminal_class)
        });
        Some(Self {
            id: WindowId::X11(id),
            terminal,
        })
    }

    pub(super) fn hyprland(hyprctl: &str) -> Option<Self> {
        let window = hyprland_active_window(hyprctl)?;
        let address = hyprland_address(&window)?;
        let terminal = ["class", "initialClass"]
            .iter()
            .filter_map(|key| window[*key].as_str())
            .find_map(terminal_class);
        Some(Self {
            id: WindowId::Hyprland {
                address,
                hyprctl: hyprctl.into(),
            },
            terminal,
        })
    }

    pub fn check(&self) -> Result<()> {
        let same_window = match &self.id {
            WindowId::Hyprland { address, hyprctl } => hyprland_active_window(hyprctl)
                .and_then(|window| hyprland_address(&window))
                .is_some_and(|active| active == *address),
            WindowId::X11(id) => x11::active_window().is_some_and(|(active, _)| active == *id),
        };
        ensure!(
            same_window,
            "фокус окна изменился во время исправления выделения"
        );
        Ok(())
    }
}

fn hyprland_active_window(hyprctl: &str) -> Option<Value> {
    let output = proc::run(hyprctl, &["-j", "activewindow"], proc::TIMEOUT).ok()?;
    if !output.ok {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

fn hyprland_address(window: &Value) -> Option<u64> {
    let address = window["address"].as_str()?.strip_prefix("0x")?;
    let address = u64::from_str_radix(address, 16).ok()?;
    (address != 0).then_some(address)
}

fn terminal_class(class: &str) -> Option<Terminal> {
    match class.to_ascii_lowercase().as_str() {
        "ghostty"
        | "com.mitchellh.ghostty"
        | "alacritty"
        | "org.alacritty"
        | "org.alacritty.alacritty"
        | "kitty"
        | "net.kovidgoyal.kitty"
        | "foot"
        | "footclient"
        | "org.codeberg.dnkl.foot"
        | "org.codeberg.dnkl.footclient"
        | "wezterm"
        | "org.wezfurlong.wezterm"
        | "konsole"
        | "org.kde.konsole"
        | "gnome-terminal"
        | "gnome-terminal-server"
        | "org.gnome.terminal"
        | "kgx"
        | "org.gnome.console"
        | "xfce4-terminal"
        | "org.xfce.terminal"
        | "org.xfce.xfce4-terminal"
        | "tilix"
        | "com.gexperts.tilix" => Some(Terminal::Standard),
        // У этих терминалов Ctrl+Shift+C не является стандартной командой копирования.
        "xterm" | "uxterm" | "rxvt" | "urxvt" | "urxvtc" | "rxvt-unicode" => {
            Some(Terminal::PrimaryOnly)
        }
        _ => None,
    }
}

/// Проверка непосредственно перед эмуляцией после подготовки буфера обмена.
pub(super) struct GuardedKeys<'a> {
    pub keys: &'a mut dyn Keys,
    pub window: Option<&'a ActiveWindow>,
}

impl GuardedKeys<'_> {
    fn check(&self) -> Result<()> {
        self.window.map_or(Ok(()), ActiveWindow::check)
    }
}

impl Keys for GuardedKeys<'_> {
    fn backspace(&mut self, count: usize) -> Result<()> {
        self.check()?;
        self.keys.backspace(count)
    }

    fn type_strokes(&mut self, strokes: &[Stroke]) -> Result<()> {
        self.check()?;
        self.keys.type_strokes(strokes)
    }

    fn combo(&mut self, keys: &[KeyCode]) -> Result<()> {
        self.check()?;
        self.keys.combo(keys)
    }

    fn chord(&mut self, hold: &[KeyCode], tap: KeyCode, times: usize) -> Result<()> {
        self.check()?;
        self.keys.chord(hold, tap, times)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_terminal_classes_without_substring_matches() {
        for class in [
            "com.mitchellh.ghostty",
            "Alacritty",
            "kitty",
            "footclient",
            "org.wezfurlong.wezterm",
            "org.kde.konsole",
            "org.gnome.Terminal",
            "xfce4-terminal",
            "com.gexperts.Tilix",
            "org.gnome.Console",
        ] {
            assert_eq!(terminal_class(class), Some(Terminal::Standard), "{class}");
        }
        for class in ["XTerm", "rxvt", "URxvt"] {
            assert_eq!(
                terminal_class(class),
                Some(Terminal::PrimaryOnly),
                "{class}"
            );
        }
        for class in ["Ghostty editor", "xfoot", "browser", ""] {
            assert_eq!(terminal_class(class), None, "{class}");
        }
    }
}
