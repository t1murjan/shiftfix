mod terminal;

use anyhow::{Result, ensure};
use evdev::KeyCode;
use serde_json::Value;

use super::x11;
use crate::engine::{Keys, TerminalInput};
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
    Hyprland {
        address: u64,
        pid: Option<u32>,
        hyprctl: String,
    },
    Sway {
        id: u64,
        pid: Option<u32>,
        swaymsg: String,
        socket: String,
    },
    X11(u32),
}

impl ActiveWindow {
    pub fn current() -> Option<Self> {
        if env::hyprland_running() {
            return Self::hyprland("hyprctl");
        }
        if let Some(socket) = env::sway_socket() {
            return Self::sway("swaymsg", &socket);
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
                pid: window_pid(&window),
                hyprctl: hyprctl.into(),
            },
            terminal,
        })
    }

    fn sway(swaymsg: &str, socket: &str) -> Option<Self> {
        let tree = ipc_json(swaymsg, &["-s", socket, "-t", "get_tree", "-r"])?;
        let window = sway_focused_window(&tree)?;
        let id = window["id"].as_u64().filter(|&id| id != 0)?;
        let terminal = [&window["app_id"], &window["window_properties"]["class"]]
            .into_iter()
            .filter_map(Value::as_str)
            .find_map(terminal_class);
        Some(Self {
            id: WindowId::Sway {
                id,
                pid: window_pid(window),
                swaymsg: swaymsg.into(),
                socket: socket.into(),
            },
            terminal,
        })
    }

    pub fn terminal_input(&self) -> Option<TerminalInput> {
        self.terminal?;
        let (window, emulator_pid) = match self.id {
            WindowId::Hyprland { address, pid, .. } => (address, pid?),
            WindowId::Sway { id, pid, .. } => (id, pid?),
            WindowId::X11(id) => (u64::from(id), x11::active_window_pid(id)?),
        };
        let (pid, app) = terminal::foreground_app(std::path::Path::new("/proc"), emulator_pid)?;
        // Sway отдаёт всё дерево в current(); движок снова сверяет ввод перед изменением текста.
        if !matches!(self.id, WindowId::Sway { .. }) {
            self.check().ok()?;
        }
        Some(TerminalInput { window, pid, app })
    }

    pub fn check(&self) -> Result<()> {
        let same_window = match &self.id {
            WindowId::Hyprland {
                address, hyprctl, ..
            } => hyprland_active_window(hyprctl)
                .and_then(|window| hyprland_address(&window))
                .is_some_and(|active| active == *address),
            WindowId::Sway {
                id,
                swaymsg,
                socket,
                ..
            } => matches!(
                Self::sway(swaymsg, socket).map(|window| window.id),
                Some(WindowId::Sway { id: active, .. }) if active == *id
            ),
            WindowId::X11(id) => x11::active_window().is_some_and(|(active, _)| active == *id),
        };
        ensure!(
            same_window,
            "фокус окна изменился во время исправления выделения"
        );
        Ok(())
    }
}

pub(super) fn primary_word_window() -> Option<(u64, u32)> {
    if !env::hyprland_running() {
        return None;
    }
    let window = hyprland_active_window("hyprctl")?;
    let (address, pid) = chatgpt_window(&window)?;
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    (exe == std::path::Path::new("/usr/lib/chatgpt/ChatGPT")).then_some((address, pid))
}

fn chatgpt_window(window: &Value) -> Option<(u64, u32)> {
    if window["class"] != "chatgpt" || window["initialClass"] != "chatgpt" {
        return None;
    }
    Some((hyprland_address(window)?, window_pid(window)?))
}

fn hyprland_active_window(hyprctl: &str) -> Option<Value> {
    ipc_json(hyprctl, &["-j", "activewindow"])
}

fn ipc_json(program: &str, args: &[&str]) -> Option<Value> {
    let output = proc::run(program, args, proc::TIMEOUT).ok()?;
    if !output.ok {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

fn window_pid(window: &Value) -> Option<u32> {
    u32::try_from(window["pid"].as_u64()?)
        .ok()
        .filter(|&pid| pid != 0)
}

fn sway_focused_window(tree: &Value) -> Option<&Value> {
    let mut pending = vec![tree];
    let mut focused = None;
    while let Some(node) = pending.pop() {
        let mut children = [&node["nodes"], &node["floating_nodes"]]
            .into_iter()
            .filter_map(Value::as_array)
            .flatten()
            .peekable();
        if children.peek().is_some() {
            pending.extend(children);
        } else if node["focused"].as_bool() == Some(true)
            && matches!(node["type"].as_str(), Some("con" | "floating_con"))
            && focused.replace(node).is_some()
        {
            return None;
        }
    }
    focused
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
    use std::fs;

    use serde_json::json;

    use super::*;
    use crate::testutil::fake_command;

    #[test]
    fn primary_probe_requires_exact_chatgpt_identity() {
        let window =
            json!({"address":"0xff", "pid": 42, "class":"chatgpt", "initialClass":"chatgpt"});
        assert_eq!(chatgpt_window(&window), Some((255, 42)));
        for (key, value) in [
            ("address", json!("0x0")),
            ("pid", json!(0)),
            ("class", json!("chatgpt-browser")),
            ("initialClass", json!("foot")),
        ] {
            let mut other = window.clone();
            other[key] = value;
            assert_eq!(chatgpt_window(&other), None);
        }
    }

    #[test]
    fn sway_reads_focused_view_and_detects_focus_changes() {
        let (dir, swaymsg) = fake_command(
            "swaymsg",
            r#"[ "$*" = "-s test-sway.sock -t get_tree -r" ] && cat "$(dirname "$0")/tree""#,
        );
        let tree_file = dir.join("tree");
        let tree = |floating: bool| {
            json!({
                "type": "root", "nodes": [{
                    "id": 2, "type": "workspace", "focused": true,
                    "nodes": [{ "id": 3, "type": "con", "focused": !floating,
                        "app_id": "foot", "pid": 101 }],
                    "floating_nodes": [{ "id": 4, "type": "floating_con", "nodes": [{
                        "id": 5, "type": "con", "focused": floating,
                        "window_properties": { "class": "XTerm" }, "pid": 102
                    }]}]
                }]
            })
        };
        fs::write(&tree_file, tree(false).to_string()).unwrap();
        let tiled = ActiveWindow::sway(&swaymsg, "test-sway.sock").unwrap();
        assert_eq!(tiled.terminal, Some(Terminal::Standard));
        assert!(matches!(
            tiled.id,
            WindowId::Sway {
                id: 3,
                pid: Some(101),
                ..
            }
        ));
        tiled.check().unwrap();

        fs::write(&tree_file, tree(true).to_string()).unwrap();
        let floating = ActiveWindow::sway(&swaymsg, "test-sway.sock").unwrap();
        assert_eq!(floating.terminal, Some(Terminal::PrimaryOnly));
        assert!(matches!(
            floating.id,
            WindowId::Sway {
                id: 5,
                pid: Some(102),
                ..
            }
        ));
        assert!(tiled.check().is_err());
        floating.check().unwrap();
    }

    #[test]
    fn sway_ignores_non_window_focus_and_ambiguous_leaves() {
        let workspace = json!({ "type": "workspace", "id": 2, "focused": true });
        assert!(sway_focused_window(&workspace).is_none());
        let ambiguous = json!({ "nodes": [
            { "id": 3, "type": "con", "focused": true },
            { "id": 4, "type": "con", "focused": true }
        ] });
        assert!(sway_focused_window(&ambiguous).is_none());
    }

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
