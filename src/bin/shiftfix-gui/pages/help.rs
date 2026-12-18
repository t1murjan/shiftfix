//! Инструкция.

use eframe::egui::{Color32, CornerRadius, Grid, Pos2, RichText, Sense, Ui, vec2};
use egui_phosphor::regular as icons;

use crate::app::{App, Page, VERSION};
use crate::format::{shown_path, versions_differ};
use crate::link::ServiceAction;
use crate::theme::Palette;
use crate::update::{self, Outcome};
use crate::widgets::{self, bold, card, card_title, keycap, page_intro};

fn number(ui: &mut Ui, p: &Palette, n: usize) {
    let (rect, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
    ui.painter()
        .circle_filled(rect.center(), 12.0, p.accent.gamma_multiply(0.18));
    ui.painter().text(
        rect.center(),
        eframe::egui::Align2::CENTER_CENTER,
        n.to_string(),
        eframe::egui::FontId::proportional(13.5),
        p.accent,
    );
}

/// Шаг с текстом: перенос строк выравнивается по тексту, а не под номер.
fn step_text(ui: &mut Ui, p: &Palette, n: usize, s: &str) {
    ui.horizontal(|ui| {
        number(ui, p, n);
        ui.add_space(4.0);
        ui.add(eframe::egui::Label::new(RichText::new(s).color(p.text)).wrap());
    });
    ui.add_space(4.0);
}

/// Номер шага в кружке и строка из текста и клавиш рядом.
fn step(ui: &mut Ui, p: &Palette, n: usize, add: impl FnOnce(&mut Ui)) {
    ui.horizontal_wrapped(|ui| {
        number(ui, p, n);
        ui.add_space(4.0);
        add(ui);
    });
    ui.add_space(4.0);
}

fn text(ui: &mut Ui, p: &Palette, s: &str) {
    ui.label(RichText::new(s).color(p.text));
}

fn weak(ui: &mut Ui, p: &Palette, s: &str) {
    ui.add(eframe::egui::Label::new(RichText::new(s).color(p.weak)).wrap());
}

fn bullet(ui: &mut Ui, p: &Palette, s: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("•").color(p.accent));
        ui.add(eframe::egui::Label::new(RichText::new(s).color(p.text)).wrap());
    });
}

/// Команда и что она делает.
fn command(ui: &mut Ui, p: &Palette, cmd: &str, what: &str) {
    // С переносом: в узком окне длинная команда с пояснением в строку не
    // помещается, а строка шире карточки растягивает её за край окна.
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(cmd).monospace().color(p.text));
        ui.label(RichText::new(format!("— {what}")).color(p.weak));
    });
}

/// Пример «было → стало».
fn example(ui: &mut Ui, p: &Palette, before: &str, after: &str) {
    ui.horizontal(|ui| {
        let mono = |s: &str| RichText::new(s).monospace().size(15.0);
        let frame = |ui: &mut Ui, s: &str, color: Color32| {
            let galley = ui.painter().layout_no_wrap(
                s.to_owned(),
                eframe::egui::FontId::monospace(15.0),
                color,
            );
            let (rect, _) =
                ui.allocate_exact_size(galley.size() + vec2(18.0, 10.0), Sense::hover());
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), p.field);
            ui.painter().galley(
                Pos2::new(rect.left() + 9.0, rect.top() + 5.0),
                galley,
                color,
            );
        };
        frame(ui, before, p.weak);
        keycap(ui, p, "Shift");
        keycap(ui, p, "Shift");
        ui.label(mono("→").color(p.weak));
        frame(ui, after, p.text);
    });
}

pub fn show(app: &mut App, ui: &mut Ui, p: &Palette) {
    page_intro(
        ui,
        p,
        "Как пользоваться shiftfix и что делать, если что-то не работает",
    );
    short(ui, p);
    ui.add_space(12.0);
    last_word(ui, p);
    ui.add_space(12.0);
    selection(ui, p);
    ui.add_space(12.0);
    pause(ui, p);
    ui.add_space(12.0);
    devices(app, ui, p);
    ui.add_space(12.0);
    troubleshooting(app, ui, p);
    ui.add_space(12.0);
    good_to_know(ui, p);
    ui.add_space(12.0);
    commands(ui, p);
    ui.add_space(12.0);
    about(app, ui, p);
}

fn short(ui: &mut Ui, p: &Palette) {
    card(ui, p, |ui| {
        card_title(ui, p, icons::LIGHTNING, "Коротко");
        text(
            ui,
            p,
            "Набрали текст не в той раскладке — дважды быстро нажмите Shift. Программа сама ничего не переключает: только по вашей команде.",
        );
        ui.add_space(6.0);
        example(ui, p, "ghbdtn", "привет");
        example(ui, p, "руддщ", "hello");
    });
}

fn last_word(ui: &mut Ui, p: &Palette) {
    card(ui, p, |ui| {
        card_title(ui, p, icons::TEXT_AA, "Исправить последнее слово");
        step_text(
            ui,
            p,
            1,
            "Наберите слово — например, «ghbdtn». Пробел после него не мешает.",
        );
        step(ui, p, 2, |ui| {
            text(ui, p, "Дважды нажмите");
            keycap(ui, p, "Shift");
            text(ui, p, "(левый или правый, быстро, ничего не удерживая).");
        });
        step_text(
            ui,
            p,
            3,
            "Слово сотрётся и наберётся заново в следующей раскладке, раскладка тоже переключится.",
        );
        weak(
            ui,
            p,
            "Нажмёте ещё раз — слово вернётся. Если раскладок три и больше, повторные нажатия перебирают их по кругу.",
        );
        weak(
            ui,
            p,
            "Если приложение поддерживает AT-SPI, вернитесь к полю за 30 секунд. Курсор должен стоять после запомненного слова, которое встречается в поле только один раз. Без AT-SPI поддерживаются bash, zsh, fish и ChatGPT под Hyprland с включённым исправлением выделения. В других случаях попробуйте исправить выделение.",
        );
    });
}

fn selection(ui: &mut Ui, p: &Palette) {
    card(ui, p, |ui| {
        card_title(ui, p, icons::SELECTION, "Исправить выделенный текст");
        step(ui, p, 1, |ui| {
            text(ui, p, "Выделите текст мышью или клавишами");
            keycap(ui, p, "Shift");
            text(ui, p, "+");
            keycap(ui, p, "←");
            keycap(ui, p, "→");
            text(ui, p, ", можно и");
            keycap(ui, p, "Ctrl");
            text(ui, p, "+");
            keycap(ui, p, "A");
        });
        step(ui, p, 2, |ui| {
            text(ui, p, "Дважды нажмите");
            keycap(ui, p, "Shift");
            text(ui, p, "для исправления выделения.");
        });
        weak(
            ui,
            p,
            "Направление определяется само: латиница становится кириллицей и наоборот. Сразу после этого ещё один двойной Shift вернёт как было, а при трёх раскладках переведёт в следующую по кругу.",
        );
        // Есть и в README, «Ограничения» (см. комментарий над troubleshooting).
        weak(
            ui,
            p,
            "В KDE, Hyprland и Sway выделение берётся через wl-clipboard, в GNOME и X11 — через xclip.",
        );
        weak(
            ui,
            p,
            "С настройкой «Возвращать буфер обмена» программа не занимает буфер, если все прежние форматы нельзя вернуть. Тогда она исправит текст набором, если это безопасно, или пропустит исправление.",
        );
        weak(
            ui,
            p,
            "Когда включено «Исправлять выделение», двойной Shift сначала ищет PRIMARY. Если после выделения мышью, Ctrl+A или Shift+стрелками нет ни PRIMARY, ни запомненного слова, Shiftfix пробует скопировать выделение через Ctrl+Insert и заменяет его, только если содержимое буфера изменилось.",
        );
        weak(
            ui,
            p,
            "В X11, Hyprland и Sway выделите мышью фрагмент только что набранной строки и дважды нажмите Shift. Для замены Shiftfix должен распознать окно терминала, один активный псевдотерминал (PTY) и приложение. В bash, zsh и fish выделенный текст должен встречаться в набранном фрагменте ровно один раз. В OpenCode также нужно, чтобы выделение изменило текст буфера обмена. Конец строки в OpenCode можно выделить отдельными нажатиями Shift+←.",
        );
        weak(
            ui,
            p,
            "Если заменить текст в терминале нельзя, Shiftfix может скопировать исправление в буфер обмена. Для чтения используется PRIMARY или Ctrl+Shift+C, а в xterm и rxvt — только PRIMARY. Не каждое выделение доступно. Вставьте текст вручную сочетанием вашего терминала, часто Ctrl+Shift+V.",
        );
    });
}

fn pause(ui: &mut Ui, p: &Palette) {
    card(ui, p, |ui| {
        card_title(ui, p, icons::PAUSE, "Пауза — например, в играх");
        for line in [
            "Переключатель вверху окна.",
            "Значок в трее: щелчок колесом мыши или пункт меню «Исправлять раскладку».",
            "Команда shiftfix --toggle — её удобно повесить на горячую клавишу в настройках системы.",
        ] {
            bullet(ui, p, line);
        }
    });
}

fn devices(app: &mut App, ui: &mut Ui, p: &Palette) {
    card(ui, p, |ui| {
        card_title(ui, p, icons::KEYBOARD, "Устройства");
        text(
            ui,
            p,
            "shiftfix слушает клавиатуры напрямую и следит за кликами: клик мыши, тап по тачпаду, касание экрана или пера означают, что курсор мог сместиться, и запомненное слово забывается.",
        );
        weak(
            ui,
            p,
            "Роль каждого устройства определяется автоматически. Если сенсорный экран принят за тачпад, виртуальная клавиатура (keyd, kanata) дублирует настоящую или нужная клавиатура не найдена — откройте «Устройства» и выберите роль вручную.",
        );
        // Есть и в README, «Ограничения» (см. комментарий над troubleshooting).
        weak(
            ui,
            p,
            "keyd виртуальную клавиатуру shiftfix не трогает сам. Для kanata добавьте в defcfg: linux-dev-names-exclude (\"shiftfix virtual keyboard\") — иначе замены клавиш применятся к исправлению второй раз.",
        );
        if widgets::button(ui, p, icons::KEYBOARD, "Открыть «Устройства»", false).clicked()
        {
            app.page = Page::Devices;
        }
    });
}

// Советы и оговорки этой вкладки есть и в README: «Если не работает» — в «Если не
// работает»; «Стоит знать» — в «Ограничениях», а про GNOME и Sway — в «Где работает»;
// про выделение в терминале (карточка «Исправить выделенный текст») и про keyd и
// kanata («Устройства») — тоже в «Ограничениях». Тексты совпадают по смыслу, не
// дословно; только в README — запуск с --debug и fcitx5/IBus. Новую проблему или
// оговорку добавляйте в оба места.
fn troubleshooting(app: &mut App, ui: &mut Ui, p: &Palette) {
    card(ui, p, |ui| {
        card_title(ui, p, icons::WRENCH, "Если не работает");
        let steps = [
            "Откройте «Журнал» и нажмите «Проверить систему» — проверка подскажет, чего не хватает.",
            "Нет клавиатур или «нет доступа к /dev/input» — вы не в группе input. После install.sh нужна перезагрузка.",
            "«/dev/uinput недоступен» — не применилось udev-правило из install.sh; перезагрузка помогает.",
            "Слово исправляется, а выделение — нет: поставьте пакеты wl-clipboard и xclip (в GNOME и X11 нужен xclip).",
            "Теряются буквы при исправлении — увеличьте «Задержку между нажатиями» в настройках.",
            "Двойной Shift срабатывает сам — уменьшите «Паузу между нажатиями».",
        ];
        for (i, line) in steps.into_iter().enumerate() {
            step_text(ui, p, i + 1, line);
        }
        if widgets::button(ui, p, icons::STETHOSCOPE, "Открыть «Журнал»", false).clicked()
        {
            app.page = Page::Log;
        }
    });
}

fn good_to_know(ui: &mut Ui, p: &Palette) {
    card(ui, p, |ui| {
        card_title(ui, p, icons::WARNING, "Стоит знать");
        for line in [
            "В IDE от JetBrains двойной Shift открывает «Search Everywhere» — отключите его там, если мешает.",
            "Чтобы читать клавиатуру, нужна группа input: она даёт это право любой программе пользователя. shiftfix набранное не сохраняет и не пишет в журнал — только длины слов.",
            "Вставка выделения проходит через буфер обмена: Klipper может запомнить её в истории. При включённой настройке «Возвращать буфер обмена» возвращаются и текст, и скопированные файлы. Если в буфере лежал пароль из менеджера паролей, он не возвращается: буфер очищается.",
            "GNOME: раскладка переключается через источники ввода GNOME (сочетание «Переключиться на следующий источник ввода», по умолчанию Super+Space, должно быть задано), выделение — через XWayland и xclip. Без XWayland выделение не исправляется.",
            "Sway: задавайте раскладки для всех клавиатур — input type:keyboard { xkb_layout us,ru }. Слово перенабирается через виртуальную клавиатуру shiftfix, и без этих раскладок она напечатает его в своей.",
        ] {
            bullet(ui, p, line);
        }
    });
}

fn commands(ui: &mut Ui, p: &Palette) {
    card(ui, p, |ui| {
        card_title(ui, p, icons::TERMINAL_WINDOW, "Команды");
        for (cmd, what) in [
            ("shiftfix --status", "состояние службы"),
            ("shiftfix --toggle", "пауза / продолжить"),
            ("shiftfix --check", "проверить систему"),
            ("journalctl --user -u shiftfix -f", "журнал в терминале"),
            ("systemctl --user restart shiftfix", "перезапустить службу"),
        ] {
            command(ui, p, cmd, what);
        }
        ui.add_space(6.0);
        ui.label(bold("Обновление", 15.0).color(p.text));
        command(ui, p, "./install.sh", "в папке с новой версией");
        weak(
            ui,
            p,
            "Переиспользует результаты прошлой сборки и заменяет изменившиеся файлы. Работавшую службу перезапускает только при замене её бинарника. Настройки и выбор автозапуска сохраняются. Кнопка «Обновить» в «О программе» сначала выполняет git pull, затем запускает установщик.",
        );
        ui.add_space(6.0);
        ui.label(bold("Удаление", 15.0).color(p.text));
        command(
            ui,
            p,
            "./uninstall.sh",
            "в папке, откуда ставили (рядом с install.sh)",
        );
        weak(
            ui,
            p,
            "Остановит службу и удалит программу, ярлык, автозапуск, правило udev и членство в группе input. Настройки останутся; удалить и их: ./uninstall.sh --purge. Сначала покажет список и спросит.",
        );
    });
}

/// «О программе»: версии окна и службы, конфиг, исходники, ссылка на проект,
/// проверка новой версии и обновление.
fn about(app: &mut App, ui: &mut Ui, p: &Palette) {
    card(ui, p, |ui| {
        card_title(ui, p, icons::INFO, "О программе");
        let service = app.status().map(|s| (s.version.clone(), s.pid));
        let update = app.update.state();
        Grid::new("about")
            .num_columns(2)
            .spacing(vec2(18.0, 6.0))
            .show(ui, |ui| {
                ui.label(RichText::new("Окно").color(p.weak));
                ui.label(RichText::new(format!("shiftfix-gui {VERSION}")).color(p.text));
                ui.end_row();

                ui.label(RichText::new("Служба").color(p.weak));
                match &service {
                    Some((version, pid)) => ui.label(
                        RichText::new(format!("shiftfix {version} · pid {pid}")).color(p.text),
                    ),
                    None => ui.label(RichText::new("не отвечает").color(p.weak)),
                };
                ui.end_row();

                ui.label(RichText::new("Настройки").color(p.weak));
                // Пути переносятся: целиком в строку не помещаются.
                let config = RichText::new(shown_path(app.settings.path()))
                    .monospace()
                    .color(p.text);
                ui.add(eframe::egui::Label::new(config).wrap());
                ui.end_row();

                ui.label(RichText::new("Исходники").color(p.weak));
                match &update.source {
                    Some(dir) => {
                        let text = RichText::new(shown_path(dir)).monospace().color(p.text);
                        ui.add(eframe::egui::Label::new(text).wrap())
                    }
                    None => ui.label(RichText::new("—").color(p.weak)),
                };
                ui.end_row();

                let url = env!("CARGO_PKG_REPOSITORY");
                ui.label(RichText::new("Проект").color(p.weak));
                let shown = url.trim_start_matches("https://");
                ui.hyperlink_to(RichText::new(shown).color(p.accent), url)
                    .on_hover_text(url);
                ui.end_row();
            });
        if let Some((version, _)) = service
            && versions_differ(VERSION, &version)
        {
            ui.add_space(8.0);
            let text = format!("Служба {version}, окно {VERSION} — перезапустите службу.");
            widgets::notice(ui, icons::WARNING, p.warning, &text);
            ui.add_space(4.0);
            if widgets::button(
                ui,
                p,
                icons::ARROWS_CLOCKWISE,
                "Перезапустить службу",
                false,
            )
            .clicked()
            {
                app.service(ServiceAction::Restart);
            }
        }
        ui.add_space(10.0);
        update_status(ui, p, &update);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let check = ui.add_enabled_ui(!update.running, |ui| {
                widgets::button(ui, p, icons::ARROWS_CLOCKWISE, "Проверить", false)
            });
            if check.inner.clicked() {
                app.update.check(ui.ctx(), update::Fetch::Always);
            }
            let newer = matches!(update.outcome, Some(Outcome::Newer(_)));
            let run = ui.add_enabled_ui(update.source.is_some(), |ui| {
                widgets::button(ui, p, icons::DOWNLOAD_SIMPLE, "Обновить", newer)
            });
            if run.inner.on_hover_text(update::BUTTON_HINT).clicked() {
                app.run_update();
            }
        });
    });
}

/// Итог проверки новой версии одной строкой.
fn update_status(ui: &mut Ui, p: &Palette, update: &update::State) {
    let (glyph, color, text) = if update.source.is_none() {
        (
            icons::WARNING,
            p.warning,
            "Папка с исходниками неизвестна: обновите вручную (git pull и ./install.sh); \
             после этого кнопка заработает."
                .to_owned(),
        )
    } else if update.running {
        (
            icons::HOURGLASS,
            p.weak,
            "Проверяю, есть ли новая версия…".to_owned(),
        )
    } else {
        match &update.outcome {
            Some(Outcome::Newer(version)) => (
                icons::ARROW_CIRCLE_UP,
                p.accent,
                format!("Доступна версия {version}"),
            ),
            Some(Outcome::Latest) => (
                icons::CHECK_CIRCLE,
                p.positive,
                "Установлена последняя версия".to_owned(),
            ),
            Some(Outcome::Failed(reason)) => (
                icons::WARNING,
                p.warning,
                format!("Не удалось проверить: {reason}"),
            ),
            None => return,
        }
    };
    widgets::notice(ui, glyph, color, &text);
}
