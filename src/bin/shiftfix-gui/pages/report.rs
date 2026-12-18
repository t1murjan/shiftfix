//! Черновик обращения. Публикацию пользователь подтверждает на GitHub.

use eframe::egui::{OpenUrl, Ui};
use egui_phosphor::regular as icons;
use shiftfix::ipc::Status;
use url::Url;

use crate::app::VERSION;
use crate::theme::Palette;
use crate::widgets;

pub fn button(ui: &mut Ui, p: &Palette, status: Option<&Status>) {
    ui.vertical_centered_justified(|ui| {
        if widgets::button(ui, p, icons::BUG, "Сообщить об ошибке на GitHub", false)
            .on_hover_text(
                "Откроется черновик с версией Shiftfix и сведениями о переключении раскладки. \
                 Журнал не прикрепляется. После отправки отчёт будет публичным.",
            )
            .clicked()
        {
            ui.ctx().open_url(OpenUrl::new_tab(issue_url(status)));
        }
    });
}

fn issue_url(status: Option<&Status>) -> Url {
    // URL виден в истории браузера. Берём только короткие системные сведения,
    // без журнала, путей, имён устройств и содержимого полей ввода.
    let details = match status {
        Some(s) => {
            let selection = if s.selection {
                "доступно"
            } else {
                "недоступно"
            };
            format!(
                "- Переключение раскладки — {}\n- Исправление выделения — {selection}",
                s.layouts.backend
            )
        }
        None => "- Нет связи со службой".to_owned(),
    };
    let body = format!(
        "### Что произошло\n\n\n\n\
         ### Как повторить\n\n1. \n2. \n\n\
         ### Что ожидалось\n\n\n\n\
         ### Окружение\n\n- Shiftfix {VERSION}\n{details}\n- Приложение и поле ввода — "
    );
    Url::parse_with_params(
        concat!(env!("CARGO_PKG_REPOSITORY"), "/issues/new"),
        &[("body", body)],
    )
    .expect("адрес репозитория в Cargo.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(status: Option<&Status>) -> String {
        let url = issue_url(status);
        assert_eq!(
            url.as_str().split_once('?').unwrap().0,
            concat!(env!("CARGO_PKG_REPOSITORY"), "/issues/new")
        );
        let fields: Vec<_> = url.query_pairs().collect();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].0, "body");
        fields[0].1.to_string()
    }

    #[test]
    fn report_omits_private_status_fields() {
        let mut status: Status =
            serde_json::from_str(include_str!("../../../../tests/install/fake_status.json"))
                .unwrap();
        status.layouts.backend = "KDE Plasma".into();
        let body = draft(Some(&status));
        assert!(body.contains("KDE Plasma"));
        assert!(body.contains("выделения — доступно"));
        assert!(!body.contains(&status.config_path));
        assert!(!body.contains(&status.log[0].text));
        assert!(!body.contains(&status.devices[0].name));
    }

    #[test]
    fn report_works_without_service() {
        let body = draft(None);
        assert!(body.contains(VERSION));
        assert!(body.contains("Нет связи со службой"));
        assert!(body.contains("Как повторить\n\n1."));
    }
}
