//! Значок программы, нарисованный кодом: скруглённый квадрат с градиентом и
//! двумя стрелками Shift. Нужен трею (ARGB) и окну GUI (RGBA); тот же рисунок
//! лежит в assets/shiftfix.svg.

use crate::theme::{Palette, best_on, format_hex};
use eframe::egui::Color32;

const MARGIN: f32 = 0.04;
const RADIUS: f32 = 0.22;
const ARROWS: [(f32, f32); 2] = [(0.375, 1.0), (0.625, 0.85)]; // (центр, непрозрачность)
const APEX_Y: f32 = 0.25;
const HEAD_Y: f32 = 0.53;
const HEAD_HALF: f32 = 0.125;
const STEM_HALF: f32 = 0.055;
const STEM_Y: f32 = 0.75;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Colors {
    from: Color32,
    to: Color32,
}

impl Colors {
    pub fn from_palette(p: &Palette, active: bool) -> Self {
        let tint = |c: Color32| {
            if active {
                c
            } else {
                p.weak.lerp_to_gamma(c, 0.18)
            }
        };
        let secondary = if p.secondary == p.accent {
            p.positive
        } else {
            p.secondary
        };
        Self {
            from: tint(p.accent),
            to: tint(secondary),
        }
    }
}

fn in_rounded_square(x: f32, y: f32) -> bool {
    let (lo, hi) = (MARGIN + RADIUS, 1.0 - MARGIN - RADIUS);
    let dx = (lo - x).max(x - hi).max(0.0);
    let dy = (lo - y).max(y - hi).max(0.0);
    let inside = MARGIN..=1.0 - MARGIN;
    inside.contains(&x) && inside.contains(&y) && dx * dx + dy * dy <= RADIUS * RADIUS
}

fn in_arrow(x: f32, y: f32, cx: f32) -> bool {
    let in_stem = (cx - STEM_HALF..=cx + STEM_HALF).contains(&x) && (HEAD_Y..=STEM_Y).contains(&y);
    let in_head = (APEX_Y..=HEAD_Y).contains(&y)
        && (x - cx).abs() <= HEAD_HALF * (y - APEX_Y) / (HEAD_Y - APEX_Y);
    in_stem || in_head
}

/// Пиксели RGBA (без премультипликации), `size × size`.
pub fn rgba(size: u32, colors: Colors) -> Vec<u8> {
    const SAMPLES: u32 = 4;
    let from = colors.from.to_array();
    let to = colors.to.to_array();
    let ink = best_on(colors.from, colors.to).r() as f32;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let (mut cover, mut stroke) = (0.0f32, 0.0f32);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let x = (px as f32 + (sx as f32 + 0.5) / SAMPLES as f32) / size as f32;
                    let y = (py as f32 + (sy as f32 + 0.5) / SAMPLES as f32) / size as f32;
                    if in_rounded_square(x, y) {
                        cover += 1.0;
                        stroke += ARROWS
                            .iter()
                            .find(|(cx, _)| in_arrow(x, y, *cx))
                            .map_or(0.0, |(_, a)| *a);
                    }
                }
            }
            let n = (SAMPLES * SAMPLES) as f32;
            let alpha = cover / n;
            let t = (px + py) as f32 / (2 * size) as f32;
            let mut pixel = [0u8; 4];
            for c in 0..3 {
                let base = from[c] as f32 + (to[c] as f32 - from[c] as f32) * t;
                let mix = if cover > 0.0 {
                    (base * (cover - stroke) + ink * stroke) / cover
                } else {
                    0.0
                };
                pixel[c] = mix.round().clamp(0.0, 255.0) as u8;
            }
            pixel[3] = (alpha * 255.0).round() as u8;
            out.extend_from_slice(&pixel);
        }
    }
    out
}

/// ARGB32 в сетевом порядке байт — формат StatusNotifierItem.
pub(crate) fn argb(size: u32, colors: Colors) -> Vec<u8> {
    let pixels = rgba(size, colors);
    let (pixels, _) = pixels.as_chunks::<4>();
    pixels
        .iter()
        .flat_map(|&[r, g, b, a]| [a, r, g, b])
        .collect()
}

const SVG: &str = include_str!("../assets/shiftfix.svg");
const GENERATED: &str = "<!-- shiftfix: generated icon -->\n";

/// Обновляем только собственный SVG, поставленный install.sh.
pub(crate) fn update_launcher(p: &Palette) {
    let Some(data) = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| crate::sys::paths::home().map(|dir| dir.join(".local/share")))
    else {
        return;
    };
    let path = data.join("icons/hicolor/scalable/apps/shiftfix.svg");
    if let Err(err) = update_svg(&path, Colors::from_palette(p, true)) {
        log::debug!("значок меню: {err:#}");
    }
}

fn update_svg(path: &std::path::Path, colors: Colors) -> anyhow::Result<()> {
    if !path.symlink_metadata()?.is_file() {
        return Ok(());
    }
    let old = std::fs::read_to_string(path)?;
    if old != SVG && !old.starts_with(GENERATED) {
        return Ok(());
    }
    let svg = SVG
        .replace("#3daee9", "PRIMARY")
        .replace("#7c5ce0", &format_hex(colors.to))
        .replace("PRIMARY", &format_hex(colors.from))
        .replace(
            "\"#fff\"",
            &format!("\"{}\"", format_hex(best_on(colors.from, colors.to))),
        );
    let new = format!("{GENERATED}{svg}");
    if new != old {
        crate::config::write_atomic(path, &new)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_transparent_corners_and_stroke_arrows() {
        let size = 64;
        let colors = Colors::from_palette(&crate::theme::find("breeze").dark, true);
        let pixels = rgba(size, colors);
        let at = |x: u32, y: u32| {
            &pixels[((y * size + x) * 4) as usize..((y * size + x) * 4 + 4) as usize]
        };
        assert_eq!(at(0, 0)[3], 0); // угол прозрачный
        assert_eq!(at(24, 40), [0, 0, 0, 255]); // ножка левой стрелки
        let bg = at(32, 56);
        assert!(bg[2] > bg[0] && bg[3] == 255, "{bg:?}"); // градиент, синий канал главный
        assert_eq!(argb(2, colors).len(), 16);
    }

    #[test]
    fn theme_changes_both_formats_and_pause_mutes_the_gradient() {
        for def in crate::theme::PALETTES {
            let light = Colors::from_palette(&def.light, true);
            let dark = Colors::from_palette(&def.dark, true);
            assert_ne!(rgba(22, light), rgba(22, dark));
            assert_ne!(argb(22, light), argb(22, dark));
            for p in [&def.light, &def.dark] {
                let active = Colors::from_palette(p, true);
                assert_eq!((active.from, active.to), (p.accent, p.secondary));
                assert_ne!(active, Colors::from_palette(p, false));
            }
        }
    }

    #[test]
    fn launcher_follows_custom_accent_and_preserves_unmanaged_icons() {
        let dir = crate::testutil::TempDir::new("icon");
        let path = dir.join("shiftfix.svg");
        std::fs::write(&path, SVG).unwrap();
        let mut p = crate::theme::find("gruvbox").dark;
        for hex in ["#7c5ce0", "#c47a58"] {
            p.accent = crate::theme::parse_hex(hex).unwrap();
            update_svg(&path, Colors::from_palette(&p, true)).unwrap();
            let svg = std::fs::read_to_string(&path).unwrap();
            assert!(svg.contains(hex) && svg.contains("#fabd2f"));
        }
        std::fs::write(&path, "custom").unwrap();
        update_svg(&path, Colors::from_palette(&p, true)).unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "custom");
    }
}
