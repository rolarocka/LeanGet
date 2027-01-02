//! Section cards rendered by `SettingsView::render_panel`, grouped by concern.

use super::*;

mod appearance;
mod behavior;
mod download;
#[cfg(test)]
pub(in crate::ui::settings_view) use download::format_custom_connection_budget;
mod extension;
mod schedule;
mod site_rules;
mod updates;
