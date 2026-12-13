//! Значок в системном трее (StatusNotifierItem): щелчок — попап, колесо —
//! пауза, в меню — пауза, окно, инструкция и выход. Работает в Plasma, а
//! также в Waybar и других панелях с поддержкой SNI.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::{Icon, MenuItem, OfflineReason, ToolTip, Tray};
use log::{info, warn};

use super::Msg;
use crate::icon;
use crate::sys::{paths, proc};

struct ShiftTray {
    tx: Sender<Msg>,
    enabled: bool,
    layouts: String,
    palette: crate::theme::Palette,
    /// Панель с треем сейчас есть (её может не быть при входе — служба стартует раньше).
    visible: Arc<AtomicBool>,
}

/// Запустить `shiftfix-gui` с параметрами `gui_args`: без них — окно,
/// `--page` — окно на вкладке, `--popup` — попап.
fn open_gui(gui_args: &[&str]) {
    let gui = paths::sibling_binary("shiftfix-gui");
    // Под systemd окно запускается в отдельном scope: иначе перезапуск службы
    // (например, кнопкой из этого же окна) закрыл бы и его.
    let in_service = std::env::var_os("INVOCATION_ID").is_some() && paths::in_path("systemd-run");
    let result = if in_service {
        let gui_path = gui.to_string_lossy();
        let mut args = vec!["--user", "--scope", "--quiet", "--collect", &gui_path];
        args.extend(gui_args);
        proc::spawn_detached("systemd-run", &args)
    } else {
        proc::spawn_detached(&gui, gui_args)
    };
    if let Err(err) = result {
        warn!("не удалось открыть {}: {err:#}", gui.display());
    }
}

impl Tray for ShiftTray {
    fn id(&self) -> String {
        "shiftfix".into()
    }

    fn title(&self) -> String {
        "shiftfix".into()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        // Пустой IconName: статичный SVG не должен перекрывать цвета темы.
        let colors = icon::Colors::from_palette(&self.palette, self.enabled);
        [22, 32, 48, 64]
            .into_iter()
            .map(|size| Icon {
                width: size,
                height: size,
                data: icon::argb(size as u32, colors),
            })
            .collect()
    }

    fn tool_tip(&self) -> ToolTip {
        let description = if self.enabled {
            format!("Двойной Shift исправляет раскладку\n{}", self.layouts)
        } else {
            "На паузе — щёлкните колесом, чтобы включить".into()
        };
        ToolTip {
            title: "shiftfix".into(),
            description,
            ..Default::default()
        }
    }

    fn watcher_online(&self) {
        info!("панель с треем появилась — значок показан");
        self.visible.store(true, Ordering::Relaxed);
    }

    fn watcher_offline(&self, reason: OfflineReason) -> bool {
        if self.visible.swap(false, Ordering::Relaxed) {
            info!("панели с треем нет ({reason:?}) — значок появится, когда она запустится");
        }
        true // ждать панель, а не завершаться
    }

    /// Щелчок по значку — попап у значка (`x`, `y` — где щёлкнули). Щелчок при
    /// открытом попапе закрывает его: второй `--popup` просит первый закрыться.
    fn activate(&mut self, x: i32, y: i32) {
        open_gui(&["--popup", "--at", &format!("{x},{y}")]);
    }

    fn secondary_activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(Msg::TogglePause);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            CheckmarkItem {
                label: "Исправлять раскладку".into(),
                checked: self.enabled,
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.tx.send(Msg::TogglePause);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Открыть shiftfix…".into(),
                icon_name: "configure".into(),
                activate: Box::new(|_: &mut Self| open_gui(&[])),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Инструкция".into(),
                icon_name: "help-contents".into(),
                activate: Box::new(|_: &mut Self| open_gui(&["--page", "help"])),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Выйти".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.tx.send(Msg::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub(crate) struct TrayIcon {
    handle: Handle<ShiftTray>,
    visible: Arc<AtomicBool>,
}

impl TrayIcon {
    pub fn spawn(
        tx: Sender<Msg>,
        enabled: bool,
        palette: crate::theme::Palette,
    ) -> Option<TrayIcon> {
        let visible = Arc::new(AtomicBool::new(true));
        let tray = ShiftTray {
            tx,
            enabled,
            layouts: String::new(),
            palette,
            visible: visible.clone(),
        };
        // При входе служба часто стартует раньше панели: не сдаваться, а ждать её.
        match tray.assume_sni_available(true).spawn() {
            Ok(handle) => {
                if visible.load(Ordering::Relaxed) {
                    info!("значок в трее показан");
                }
                Some(TrayIcon { handle, visible })
            }
            Err(err) => {
                warn!("значок в трее недоступен: {err}");
                None
            }
        }
    }

    /// Значок действительно показан на панели.
    pub(crate) fn visible(&self) -> bool {
        self.visible.load(Ordering::Relaxed)
    }

    pub(crate) fn set_palette(&self, palette: crate::theme::Palette) {
        self.handle.update(move |tray| tray.palette = palette);
    }

    pub(crate) fn update(&self, enabled: bool, layouts: &str) {
        let layouts = layouts.to_owned();
        self.handle.update(move |tray| {
            tray.enabled = enabled;
            tray.layouts = layouts;
        });
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        let _ = self.handle.shutdown();
    }
}

/// Окно сохраняет тему отдельно, без перезагрузки движка. Следим за
/// заменой конфига и сигналами портала вне потока обработки клавиш.
pub(super) fn watch_theme(path: std::path::PathBuf, tx: Sender<Msg>) {
    use crate::{config::ThemeSettings, portal, theme};
    use std::{sync::mpsc, time::Duration};

    let (notify, changes) = mpsc::channel();
    let writer = notify.clone();
    if let Err(err) = portal::spawn(None, move |state| {
        let _ = writer.send(theme::System::from(&state));
    }) {
        warn!("портал настроек: {err}");
    }
    let result = std::thread::Builder::new()
        .name("icon-theme".into())
        .spawn(move || {
            // Без портала канал остаётся открытым, чтобы recv_timeout ждал.
            let _keep_alive = notify;
            let mut settings = ThemeSettings::default();
            let mut system = theme::System::default();
            let mut last = None;
            let mut stamp = None;
            loop {
                let modified = path.metadata().and_then(|m| m.modified()).ok();
                if stamp != Some(modified) {
                    stamp = Some(modified);
                    if let Ok(t) = ThemeSettings::load(&path) {
                        settings = t;
                    }
                }
                let palette = theme::resolve(&settings, &system, None);
                if last != Some(palette) {
                    if tx.send(Msg::Palette(palette)).is_err() {
                        break;
                    }
                    icon::update_launcher(&palette);
                    last = Some(palette);
                }
                if let Ok(next) = changes.recv_timeout(Duration::from_secs(1)) {
                    system = next;
                }
            }
        });
    if let Err(err) = result {
        warn!("тема значка: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_publishes_palette_pixels_without_a_static_name() {
        let def = crate::theme::find("nord");
        let mut tray = ShiftTray {
            tx: std::sync::mpsc::channel().0,
            enabled: true,
            layouts: String::new(),
            palette: def.light,
            visible: Arc::new(AtomicBool::new(true)),
        };
        assert!(tray.icon_name().is_empty());
        let light = tray.icon_pixmap();
        tray.palette = def.dark;
        let dark = tray.icon_pixmap();
        tray.enabled = false;
        let paused = tray.icon_pixmap();
        assert_eq!(light.len(), 4);
        for ((a, b), c) in light.iter().zip(dark).zip(paused) {
            assert_ne!(a.data, b.data);
            assert_ne!(b.data, c.data);
        }
    }
}
