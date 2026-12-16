//! Настройки: правка config.toml с сохранением комментариев.

use eframe::egui::{self, Align, Layout, RichText, Slider, SliderClamping, Ui};
use egui_phosphor::regular as icons;
use shiftfix::config::{BackendKind, Config, SelectionMethod, Settings};

use crate::app::App;
use crate::format::shown_path;
use crate::link::ServiceAction;
use crate::theme::Palette;
use crate::toast::ToastKind;
use crate::widgets::{self, card, card_title, page_intro, setting_row, toggle_row};

const PASTE_KEYS: [(&str, &str); 3] = [
    ("KEY_LEFTCTRL+KEY_V", "Ctrl+V — почти везде"),
    ("KEY_LEFTSHIFT+KEY_INSERT", "Shift+Insert — и в терминалах"),
    (
        "KEY_LEFTCTRL+KEY_LEFTSHIFT+KEY_V",
        "Ctrl+Shift+V — терминалы",
    ),
];

const HOTKEYS: [(&str, &str); 5] = [
    ("KEY_LEFTMETA+KEY_SPACE", "Super+Space (GNOME)"),
    ("KEY_LEFTALT+KEY_LEFTSHIFT", "Alt+Shift"),
    ("KEY_LEFTCTRL+KEY_LEFTSHIFT", "Ctrl+Shift"),
    ("KEY_CAPSLOCK", "Caps Lock"),
    ("KEY_LEFTMETA+KEY_LEFTALT+KEY_K", "Meta+Alt+K (KDE)"),
];

fn slider_row(
    ui: &mut Ui,
    p: &Palette,
    value: &mut u64,
    range: std::ops::RangeInclusive<u64>,
    title: &str,
    hint: &str,
) {
    setting_row(ui, p, title, hint, |ui| {
        ui.add(time_slider(value, range));
    });
}

/// Значение из TOML может быть между делениями или вне диапазона окна.
fn time_slider(value: &mut u64, range: std::ops::RangeInclusive<u64>) -> Slider<'_> {
    Slider::new(value, range)
        .clamping(SliderClamping::Edits)
        .suffix(" мс")
        .step_by(5.0)
}

fn combo(ui: &mut Ui, id: &str, value: &mut String, options: &[(&str, &str)]) -> bool {
    let current = options
        .iter()
        .find(|(v, _)| v == value)
        .map_or(value.as_str(), |(_, label)| *label)
        .to_owned();
    let mut changed = false;
    egui::ComboBox::from_id_salt(id)
        .selected_text(current)
        .width(260.0)
        .show_ui(ui, |ui| {
            for (v, label) in options {
                if ui.selectable_label(value == v, *label).clicked() {
                    *value = (*v).to_owned();
                    changed = true;
                }
            }
        });
    changed
}

/// Пояснение, пока в config.toml ошибка: под ней и у неактивной «Сохранить».
const LOCKED: &str = "Пока в файле ошибка, окно его не меняет: исправьте её и перечитайте файл.";

pub fn show(app: &mut App, ui: &mut Ui, p: &Palette) {
    header(app, ui, p);
    double_shift(ui, p, &mut app.settings.current);
    ui.add_space(12.0);
    typing(ui, p, &mut app.settings.current);
    ui.add_space(12.0);
    selection(ui, p, &mut app.settings.current);
    ui.add_space(12.0);
    layout_switch(ui, p, &mut app.settings.current);
    ui.add_space(12.0);
    super::appearance::show(app, ui, p);
    ui.add_space(12.0);
    interface(ui, p, &mut app.settings.current);
    ui.add_space(12.0);
    autostart(app, ui, p);
}

/// Заголовок и предупреждения: служба читает другой файл, в файле ошибка.
fn header(app: &mut App, ui: &mut Ui, p: &Palette) {
    let shown = shown_path(app.settings.path());
    page_intro(ui, p, &format!("Сохраняются в {shown}"));
    if let Some(other) = app.service_config() {
        let text = format!(
            "Служба запущена с другим конфигом — {}: изменения здесь на неё не подействуют.",
            shown_path(&other)
        );
        widgets::notice(ui, icons::INFO, p.warning, &text);
        ui.add_space(8.0);
    }
    if let Some(err) = app.settings.error().map(str::to_owned) {
        widgets::notice(ui, icons::WARNING, p.negative, &err);
        let mut reload = false;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(LOCKED).color(p.weak));
            reload = widgets::button(ui, p, icons::ARROW_CLOCKWISE, "Перечитать", false).clicked();
        });
        if reload {
            app.settings.reload();
        }
        ui.add_space(8.0);
    }
}

fn double_shift(ui: &mut Ui, p: &Palette, s: &mut Settings) {
    card(ui, p, |ui| {
        card_title(ui, p, icons::ARROW_FAT_LINES_UP, "Двойной Shift");
        slider_row(
            ui,
            p,
            &mut s.double_tap_ms,
            150..=900,
            "Пауза между нажатиями",
            "Сколько можно ждать перед вторым нажатием Shift.",
        );
        slider_row(
            ui,
            p,
            &mut s.tap_max_hold_ms,
            100..=700,
            "Длительность нажатия",
            "Shift, зажатый дольше, считается модификатором, а не нажатием.",
        );
    });
}

fn typing(ui: &mut Ui, p: &Palette, s: &mut Settings) {
    card(ui, p, |ui| {
        card_title(ui, p, icons::KEYBOARD, "Набор");
        slider_row(
            ui,
            p,
            &mut s.key_delay_ms,
            0..=40,
            "Задержка между нажатиями",
            "Увеличьте, если при исправлении теряются буквы.",
        );
        slider_row(
            ui,
            p,
            &mut s.switch_delay_ms,
            0..=300,
            "Пауза после смены раскладки",
            "Время, за которое система успевает переключить раскладку.",
        );
        setting_row(
            ui,
            p,
            "Самое длинное слово",
            "Длиннее не исправляется — защита в играх, где «слово» — это WASD.",
            |ui| {
                ui.add(
                    Slider::new(&mut s.max_word_len, 10..=200)
                        .clamping(SliderClamping::Edits)
                        .suffix(" симв."),
                );
            },
        );
    });
}

fn selection(ui: &mut Ui, p: &Palette, s: &mut Settings) {
    card(ui, p, |ui| {
        card_title(ui, p, icons::SELECTION, "Выделенный текст");
        toggle_row(
            ui,
            p,
            &mut s.selection,
            "Исправлять выделение",
            "Если перед двойным Shift выделить текст, исправится он.",
        );
        ui.add_enabled_ui(s.selection, |ui| {
            ui.add_space(4.0);
            setting_row(
                ui,
                p,
                "Как заменять",
                "Вставка надёжнее. Набор обходится без буфера обмена, но переводы строк и символы, которых нет на клавиатуре, всё равно вставляются через него.",
                |ui| {
                    for method in [SelectionMethod::Type, SelectionMethod::Paste] {
                        ui.radio_value(
                            &mut s.selection_method,
                            method.as_str().to_owned(),
                            method.title(),
                        );
                    }
                },
            );
            // Нужны и при наборе: текст, который клавишами не набрать, вставляется.
            setting_row(ui, p, "Сочетание вставки", "", |ui| {
                combo(ui, "paste_keys", &mut s.paste_keys, &PASTE_KEYS);
            });
            toggle_row(
                ui,
                p,
                &mut s.restore_clipboard,
                "Возвращать буфер обмена",
                "Если прежние форматы нельзя вернуть, программа не трогает буфер. В некоторых полях она может исправить выделение набором.",
            );
        });
    });
}

fn layout_switch(ui: &mut Ui, p: &Palette, s: &mut Settings) {
    card(ui, p, |ui| {
        card_title(ui, p, icons::TRANSLATE, "Переключение раскладки");
        setting_row(
            ui,
            p,
            "Чем переключать",
            "«Автоматически» сам найдёт KDE, GNOME, Hyprland, Sway или X11.",
            |ui| {
                let backends = BackendKind::ALL.map(|b| (b.as_str(), b.title()));
                combo(ui, "backend", &mut s.backend, &backends);
            },
        );
        if s.backend == BackendKind::Hotkey.as_str() {
            setting_row(
                ui,
                p,
                "Ваше сочетание переключения",
                "Должно совпадать с настройкой системы.",
                |ui| {
                    combo(ui, "hotkey", &mut s.switch_hotkey, &HOTKEYS);
                },
            );
            setting_row(
                ui,
                p,
                "Раскладки по порядку",
                "Через запятую, например: us, ru",
                |ui| {
                    // Поле показывает набранный текст, пока он даёт тот же
                    // список: иначе запятая в конце пропадала бы на следующем
                    // кадре и раскладку в конец было не дописать.
                    let id = egui::Id::new("hotkey_layouts_draft");
                    let draft: Option<String> = ui.data(|d| d.get_temp(id));
                    let mut text = layouts_text(draft, &s.hotkey_layouts);
                    if ui
                        .add(egui::TextEdit::singleline(&mut text).desired_width(200.0))
                        .changed()
                    {
                        s.hotkey_layouts = parse_layouts(&text);
                        ui.data_mut(|d| d.insert_temp(id, text));
                    }
                },
            );
        }
    });
}

fn interface(ui: &mut Ui, p: &Palette, s: &mut Settings) {
    card(ui, p, |ui| {
        card_title(ui, p, icons::BELL, "Интерфейс");
        toggle_row(
            ui,
            p,
            &mut s.tray,
            "Значок в трее",
            "Пауза, настройки и выход — из системного трея.",
        );
        toggle_row(
            ui,
            p,
            &mut s.notify,
            "Уведомления",
            "Сообщать о паузе и возобновлении.",
        );
    });
}

fn autostart(app: &mut App, ui: &mut Ui, p: &Palette) {
    let service = app.snap.service.clone();
    card(ui, p, |ui| {
        card_title(ui, p, icons::POWER, "Автозапуск");
        if service.installed || !service.systemd {
            let mut autostart = service.autostart;
            if toggle_row(
                ui,
                p,
                &mut autostart,
                "Запускать вместе с сеансом",
                "Служба стартует сама после входа в систему.",
            )
            .changed()
            {
                app.service(ServiceAction::Autostart(autostart));
            }
        } else {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Служба systemd ещё не установлена.").color(p.weak));
                if widgets::button(ui, p, icons::DOWNLOAD_SIMPLE, "Установить", false).clicked()
                {
                    app.service(ServiceAction::Install);
                }
            });
        }
    });
}

/// Под вкладкой, всегда на виду: «Сохранить», «Отменить», «По умолчанию»
/// и ошибка в значениях.
pub fn save_bar(app: &mut App, ui: &mut Ui, p: &Palette) {
    let dirty = app.settings.dirty();
    let valid = Config::from_settings(&app.settings.current);
    if let Err(err) = &valid {
        widgets::notice(ui, icons::WARNING, p.negative, &format!("{err:#}"));
        ui.add_space(4.0);
    }
    ui.horizontal(|ui| {
        let locked = app.settings.error().is_some();
        let mut save = ui
            .add_enabled_ui(dirty && valid.is_ok() && !locked, |ui| {
                widgets::button(ui, p, icons::FLOPPY_DISK, "Сохранить", true)
            })
            .inner;
        if locked {
            save = save.on_disabled_hover_text(LOCKED);
        }
        if save.clicked() {
            app.save_settings("Настройки сохранены");
        }
        let revert = ui
            .add_enabled_ui(dirty, |ui| {
                widgets::button(ui, p, icons::ARROW_COUNTER_CLOCKWISE, "Отменить", false)
            })
            .inner;
        if revert.clicked() {
            app.settings.revert();
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let defaults = widgets::button(ui, p, icons::BROOM, "", false)
                .on_hover_text("Значения по умолчанию");
            if defaults.clicked() {
                app.settings.reset_to_defaults();
                app.toast(
                    ToastKind::Info,
                    "Значения по умолчанию — нажмите «Сохранить»",
                );
            }
        });
    });
}

/// «us, ru» → `["us", "ru"]`; пустые между запятыми пропускаются.
fn parse_layouts(text: &str) -> Vec<String> {
    text.split(',')
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Текст поля раскладок: черновик, если он ещё описывает `layouts`
/// (их не сменили «Отменить» или «По умолчанию»), иначе — из списка.
fn layouts_text(draft: Option<String>, layouts: &[String]) -> String {
    draft
        .filter(|d| parse_layouts(d) == layouts)
        .unwrap_or_else(|| layouts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_settings_then_saving_another_option_keeps_all_slider_values() {
        let dir = crate::testutil::TempDir::new("settings-slider");
        let path = dir.join("config.toml");
        let original = "# настройки вручную\ndouble_tap_ms = 387\ntap_max_hold_ms = 93\nkey_delay_ms = 7\nswitch_delay_ms = 425\nmax_word_len = 5\n";
        std::fs::write(&path, original).unwrap();
        let mut edit = crate::edit::SettingsEdit::load(path.clone());
        assert!(edit.error().is_none());
        let palette = crate::theme::PALETTES[0].dark;
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        for _ in 0..2 {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                double_shift(ui, &palette, &mut edit.current);
                typing(ui, &palette, &mut edit.current);
            })
            .textures_delta
            .clear();
        }
        assert!(!edit.dirty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        edit.current.selection = false;
        edit.save().unwrap();
        assert!(!edit.dirty());
        let saved = Settings::load(&path).unwrap();
        assert!(!saved.selection);
        assert_eq!(
            (
                saved.double_tap_ms,
                saved.tap_max_hold_ms,
                saved.key_delay_ms,
                saved.switch_delay_ms,
                saved.max_word_len
            ),
            (387, 93, 7, 425, 5)
        );
    }

    #[test]
    fn a_real_slider_click_edits_and_quantizes_the_value() {
        let ctx = egui::Context::default();
        let mut value = 425;
        let mut track = egui::Rect::NOTHING;
        let mut frame = |events| {
            ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    track = ui
                        .add(time_slider(&mut value, 0..=300).show_value(false))
                        .rect;
                },
            )
            .textures_delta
            .clear();
            (value, track)
        };
        let (unchanged, rect) = frame(Vec::new());
        assert_eq!(unchanged, 425);
        let pos = rect.center();
        let press = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(vec![egui::Event::PointerMoved(pos), press(true)]);
        let (changed, _) = frame(vec![press(false)]);
        assert!((140..=160).contains(&changed), "{changed}");
        assert_eq!(changed % 5, 0);
    }

    #[test]
    fn layouts_field_keeps_trailing_comma() {
        let layouts = parse_layouts("us, ru,");
        assert_eq!(layouts, ["us", "ru"]);
        // Запятая в конце остаётся, можно дописать раскладку.
        assert_eq!(layouts_text(Some("us, ru,".into()), &layouts), "us, ru,");
        // Список сменили не в поле — поле показывает его.
        let reverted = vec!["us".to_owned()];
        assert_eq!(layouts_text(Some("us, ru,".into()), &reverted), "us");
        assert_eq!(layouts_text(None, &layouts), "us, ru");
    }
}
