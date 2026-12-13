//! Общие цвета окна и значка службы.
mod color;
mod palettes;
#[cfg(test)]
mod tests;

use crate::config::{ThemeMode, ThemeSettings};
use crate::portal::{PortalState, Scheme};
pub(crate) use color::best_on;
pub use color::{accent_readable, format_hex, knob_on, on_accent, parse_hex};
use eframe::egui::Color32;
use palettes::lookup;
pub use palettes::{PALETTES, Palette, PaletteDef, find};

/// Что сообщила система (XDG Desktop Portal). По умолчанию — ничего:
/// портал не ответил, недоступен или не знает этих ключей.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct System {
    /// color-scheme: `Some(true)` — тёмная, `Some(false)` — светлая,
    /// `None` — предпочтения нет.
    pub dark: Option<bool>,
    /// accent-color, если система его сообщает.
    pub accent: Option<Color32>,
}

/// Пока портал не ответил (или недоступен), цвета — как без портала:
/// тёмная тема и свой акцент. Чем «ещё не ответил» отличается от
/// «недоступен», окно узнаёт из `SystemNote`.
impl From<&PortalState> for System {
    fn from(state: &PortalState) -> System {
        let PortalState::Ready(a) = state else {
            return System::default();
        };
        System {
            dark: a.scheme.and_then(|scheme| match scheme {
                Scheme::Dark => Some(true),
                Scheme::Light => Some(false),
                Scheme::NoPreference => None,
            }),
            accent: a.accent.map(|[r, g, b]| Color32::from_rgb(r, g, b)),
        }
    }
}

/// Вариант палитры: у каждого свои палитра и акцент в `[theme]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Variant {
    Light,
    Dark,
}

impl Variant {
    pub fn of(dark: bool) -> Variant {
        if dark { Variant::Dark } else { Variant::Light }
    }

    /// Цвета этого варианта во встроенной палитре.
    pub fn of_def(self, def: &PaletteDef) -> &Palette {
        match self {
            Variant::Light => &def.light,
            Variant::Dark => &def.dark,
        }
    }

    /// Цвета палитры, выбранной для варианта в `[theme]` (неизвестная —
    /// Breeze), без своего акцента.
    pub fn chosen(self, t: &ThemeSettings) -> &'static Palette {
        self.of_def(find(self.palette_id(t)))
    }

    /// Имя палитры варианта (`light_palette` или `dark_palette`).
    pub fn palette_id(self, t: &ThemeSettings) -> &str {
        match self {
            Variant::Light => &t.light_palette,
            Variant::Dark => &t.dark_palette,
        }
    }

    pub fn palette_id_mut(self, t: &mut ThemeSettings) -> &mut String {
        match self {
            Variant::Light => &mut t.light_palette,
            Variant::Dark => &mut t.dark_palette,
        }
    }

    /// Свой акцент варианта: «#rrggbb» или пустая строка.
    pub fn accent(self, t: &ThemeSettings) -> &str {
        match self {
            Variant::Light => &t.light_accent,
            Variant::Dark => &t.dark_accent,
        }
    }

    pub fn accent_mut(self, t: &mut ThemeSettings) -> &mut String {
        match self {
            Variant::Light => &mut t.light_accent,
            Variant::Dark => &mut t.dark_accent,
        }
    }
}

/// Имена палитр из `[theme]`, которых нет среди встроенных: вместо них окно
/// показывает Breeze, а при запуске пишет о них в журнал.
pub fn unknown_palettes(t: &ThemeSettings) -> Vec<&str> {
    [Variant::Light, Variant::Dark]
        .into_iter()
        .map(|v| v.palette_id(t))
        .filter(|id| lookup(id).is_none())
        .collect()
}

/// Действует ли сейчас акцент системы: только в режиме «как в системе»,
/// с `system_accent` и если система его сообщает.
pub fn system_accent_active(t: &ThemeSettings, sys: &System, mode: ThemeMode) -> bool {
    mode == ThemeMode::System && t.system_accent && sys.accent.is_some()
}

/// Итоговые цвета окна. `forced` — режим из `--theme`, он перекрывает `t.mode`.
///
/// Режим «как в системе» без портала или без предпочтения — тёмная тема.
pub fn resolve(t: &ThemeSettings, sys: &System, forced: Option<ThemeMode>) -> Palette {
    let mode = forced.unwrap_or(t.mode);
    let dark = match mode {
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
        ThemeMode::System => sys.dark.unwrap_or(true),
    };
    variant_palette(t, sys, mode, Variant::of(dark))
}

/// Цвета варианта в режиме `mode` — и того, что сейчас не на экране.
/// Акцент: системный (см. `system_accent_active`), иначе свой «#rrggbb»,
/// иначе акцент палитры.
pub fn variant_palette(t: &ThemeSettings, sys: &System, mode: ThemeMode, v: Variant) -> Palette {
    let mut p = *v.chosen(t);
    let system_accent = sys.accent.filter(|_| system_accent_active(t, sys, mode));
    if let Some(accent) = system_accent.or_else(|| parse_hex(v.accent(t))) {
        p.accent = accent;
    }
    p.on_accent = on_accent(p.accent);
    p
}

/// «Сбросить» в карточке «Оформление»: палитра и свой акцент варианта и акцент
/// системы — по умолчанию. Режим и второй вариант не меняются.
pub fn reset_variant(t: &mut ThemeSettings, v: Variant) {
    let defaults = ThemeSettings::default();
    *v.palette_id_mut(t) = v.palette_id(&defaults).to_owned();
    *v.accent_mut(t) = v.accent(&defaults).to_owned();
    t.system_accent = defaults.system_accent;
}

/// Включить или выключить свой акцент варианта. Включённый начинается с
/// акцента палитры: окно не меняется, пока цвет не выбран.
pub fn set_own_accent(t: &mut ThemeSettings, v: Variant, on: bool) {
    let accent = if on {
        format_hex(v.chosen(t).accent)
    } else {
        String::new()
    };
    let slot = v.accent_mut(t);
    if !on || slot.trim().is_empty() {
        *slot = accent;
    }
}
