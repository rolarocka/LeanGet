//! Embedded monochrome SVG icons for `gpui::svg()`.
//!
//! GPUI tints every SVG with the element's text colour, so the files only need alpha shapes.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

/// Asset source for the 16×16 UI icons under `resources/icons/`.
pub struct EmbeddedAssets;

impl AssetSource for EmbeddedAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let bytes: Option<&'static [u8]> = match path {
            "icons/close.svg" => Some(include_bytes!("../../resources/icons/close.svg")),
            "icons/play.svg" => Some(include_bytes!("../../resources/icons/play.svg")),
            "icons/pause.svg" => Some(include_bytes!("../../resources/icons/pause.svg")),
            "icons/opacity.svg" => Some(include_bytes!("../../resources/icons/opacity.svg")),
            "icons/expand.svg" => Some(include_bytes!("../../resources/icons/expand.svg")),
            "icons/power.svg" => Some(include_bytes!("../../resources/icons/power.svg")),
            "icons/focus.svg" => Some(include_bytes!("../../resources/icons/focus.svg")),
            "icons/gauge.svg" => Some(include_bytes!("../../resources/icons/gauge.svg")),
            "icons/pip.svg" => Some(include_bytes!("../../resources/icons/pip.svg")),
            "icons/sliders.svg" => Some(include_bytes!("../../resources/icons/sliders.svg")),
            _ => None,
        };
        Ok(bytes.map(Cow::Borrowed))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        if path.is_empty() {
            Ok(vec!["icons".into()])
        } else {
            Ok(Vec::new())
        }
    }
}
