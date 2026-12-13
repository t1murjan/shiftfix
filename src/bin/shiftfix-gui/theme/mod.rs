//! Оформление окна и общая со службой палитра.
mod legacy;
mod state;
mod style;
mod system;

pub use legacy::migrate_legacy;
pub use shiftfix::theme::*;
pub use state::ThemeState;
pub use style::{BOLD, ICONS, apply_palette, apply_style, install_fonts};
pub use system::{SystemNote, SystemWatch};
