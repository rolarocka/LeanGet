use std::collections::HashMap;
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    Context, Entity, FocusHandle, Focusable, SharedString, Window, actions, div, prelude::*, px,
};

actions!(leanget_settings, [SettingsBack]);

mod cards;
mod widgets;

use widgets::*;

/// Shared Back callback for the panel's button and the Escape action.
type BackHandler = std::rc::Rc<dyn Fn(&mut Window, &mut gpui::App)>;

use crate::config::{
    AccentColor, BrowserDownloadBehavior, CloseBehavior, ContrastMode, MAX_SITE_RULES,
    MiniBackdrop, SiteRule, ThemeMode, format_hex_rgb, is_portable_mode, normalize_site_domain,
    parse_hex_rgb,
};
use crate::core::app_update::{self, InstalledCheck, PackageUpdate};
use crate::core::engine::DownloadEngine;
use crate::core::update::UpdateInfo;
use crate::io::native_host_reg;
use crate::io::native_host_reg::RegistrationStatus;
use crate::ui::shell;
use crate::ui::text_input::TextInput;
use crate::ui::theme::ThemeTokens;
use crate::ui::{AppMode, SharedAppContext, hwnd_from_window, is_activation_key, text_tooltip};

/// Registration status touches the registry and filesystem; refresh it at most this often.
const REGISTRATION_STATUS_TTL: Duration = Duration::from_secs(2);

pub struct SettingsView {
    shared: Arc<SharedAppContext>,
    /// Theme the text inputs currently carry.
    input_theme: ThemeTokens,
    focus_handle: gpui::FocusHandle,
    back_handle: gpui::FocusHandle,
    /// Stable per-control focus handles, keyed by element id, so Tab order and the focus ring
    /// survive re-renders (theme flips, section rebuilds).
    focus_handles: HashMap<SharedString, FocusHandle>,
    /// Maps each control to the section card it lives in, so keyboard focus can reveal it.
    control_cards: HashMap<SharedString, &'static str>,
    /// Card mapping for embedded text inputs (their handles live inside the `TextInput` entity).
    input_cards: Vec<(FocusHandle, &'static str)>,
    /// Section-card id that is currently being rendered; stamped onto each new focus handle.
    current_card: &'static str,
    /// Section card most recently scrolled into view (avoids re-aligning on every Tab).
    last_revealed: Option<&'static str>,
    /// Sidebar entry shown as current; follows nav clicks and keyboard focus.
    nav_selected: &'static str,
    scroll_handle: gpui::ScrollHandle,
    scroll_anchors: HashMap<&'static str, gpui::ScrollAnchor>,
    ext_id_input: Entity<TextInput>,
    custom_accent_input: Entity<TextInput>,
    custom_bg_input: Entity<TextInput>,
    proxy_input: Entity<TextInput>,
    /// True while `set_proxy` (two `reqwest::Client` builds) runs off the UI thread.
    proxy_busy: bool,
    rule_domain_input: Entity<TextInput>,
    rule_subfolder_input: Entity<TextInput>,
    rule_conns_input: Entity<TextInput>,
    schedule_start_input: Entity<TextInput>,
    schedule_end_input: Entity<TextInput>,
    appearance_hex_error: Option<String>,
    proxy_error: Option<String>,
    rule_error: Option<String>,
    schedule_error: Option<String>,
    bridge_feedback: Option<(bool, String)>,
    /// True while a native-host registration or browser-setup task is running off the UI thread.
    bridge_busy: bool,
    /// Portable Mode is a startup property (`portable.flag` beside the exe); probe it once at
    /// construction instead of calling `current_exe()` + two `is_file()` checks on every frame.
    portable_mode: bool,
    update_ui: UpdateUi,
    registration_probe: RegistrationProbeState,
    /// True while a login-autostart registry write is running off the UI thread.
    autostart_busy: bool,
    autostart_error: Option<String>,
    /// True while the folder picker dialog is open (it runs on its own thread).
    picking_folder: bool,
    folder_error: Option<String>,
}

/// About-card update state. An installed copy (Velopack) checks, downloads and applies updates in
/// place; the portable ZIP and development builds only learn about a newer release and link to it.
#[derive(Clone)]
pub(crate) enum UpdateUi {
    Idle,
    Checking,
    /// Portable or development build: result of the GitHub release check.
    Release(UpdateInfo),
    UpToDate(String),
    Available {
        version: String,
        manager: velopack::UpdateManager,
        update: Arc<PackageUpdate>,
    },
    Downloading {
        version: String,
        percent: i16,
    },
    /// Downloaded and verified; applies on restart or, at the latest, when LeanGet quits.
    Ready {
        version: String,
        manager: velopack::UpdateManager,
    },
    Restarting,
    Failed(String),
}

impl UpdateUi {
    fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading { .. } | Self::Restarting
        )
    }
}

/// Runs the whole check off the UI thread: installed copies ask the Velopack feed, everything else
/// the GitHub release API.
fn check_updates_blocking(engine: &DownloadEngine) -> UpdateUi {
    // A package that is already on disk needs no network: offer the restart even when the proxy
    // settings are broken or the machine is offline.
    if let Some((version, manager)) = app_update::pending_restart() {
        return UpdateUi::Ready { version, manager };
    }
    match engine.installed_update_manager() {
        Err(err) => UpdateUi::Failed(err),
        Ok(Some(manager)) => match app_update::check(&manager) {
            Ok(InstalledCheck::UpToDate { current }) => UpdateUi::UpToDate(current),
            Ok(InstalledCheck::Ready { version }) => UpdateUi::Ready { version, manager },
            Ok(InstalledCheck::Available { version, update }) => UpdateUi::Available {
                version,
                manager,
                update: Arc::from(update),
            },
            Err(err) => UpdateUi::Failed(err),
        },
        Ok(None) => {
            let checked = engine.runtime_handle().block_on(engine.check_for_updates());
            match checked {
                Ok(info) if info.is_newer => UpdateUi::Release(info),
                Ok(info) => UpdateUi::UpToDate(info.latest_tag),
                Err(err) => UpdateUi::Failed(err),
            }
        }
    }
}

/// Applies the Windows login-autostart entry and reports failure as user-facing text.
/// Callers must persist the matching config flag only on `Ok`, so config and registry stay in sync.
fn try_set_autostart<E: Display>(
    exe: std::io::Result<PathBuf>,
    enabled: bool,
    start_minimized: bool,
    set: impl FnOnce(bool, &Path, bool) -> Result<(), E>,
) -> Result<(), String> {
    let exe = exe.map_err(|e| format!("Cannot locate the LeanGet executable: {e}"))?;
    set(enabled, &exe, start_minimized)
        .map_err(|e| format!("Could not update the Windows startup entry: {e}"))
}

/// Tracks the browser-bridge registration status without running registry/filesystem probes on
/// the GPUI render thread. A monotonic generation guards against an older background probe
/// overwriting a fresher post-write result.
struct RegistrationProbeState {
    ttl: Duration,
    status: Option<RegistrationStatus>,
    refreshed_at: Option<Instant>,
    in_flight_gen: Option<u64>,
    generation: u64,
}

impl RegistrationProbeState {
    const fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            status: None,
            refreshed_at: None,
            in_flight_gen: None,
            generation: 0,
        }
    }

    fn cached(&self) -> Option<&RegistrationStatus> {
        self.status.as_ref()
    }

    fn begin_refresh_if_stale(&mut self, now: Instant) -> Option<u64> {
        if self.in_flight_gen.is_some() {
            return None;
        }
        if let Some(at) = self.refreshed_at
            && now.saturating_duration_since(at) < self.ttl
        {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.in_flight_gen = Some(self.generation);
        Some(self.generation)
    }

    fn finish_refresh(
        &mut self,
        generation: u64,
        status: RegistrationStatus,
        now: Instant,
    ) -> bool {
        if self.in_flight_gen != Some(generation) {
            return false;
        }
        self.in_flight_gen = None;
        self.refreshed_at = Some(now);
        let changed = self.status.as_ref() != Some(&status);
        self.status = Some(status);
        changed
    }

    fn record_fresh(&mut self, status: RegistrationStatus, now: Instant) {
        self.generation = self.generation.wrapping_add(1);
        self.in_flight_gen = None;
        self.refreshed_at = Some(now);
        self.status = Some(status);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum BrowserSetupOutcome {
    RegisterFailed(String),
    Offered,
    OfferFailed(String),
    Sideload(PathBuf),
    ExtensionFolderMissing,
}

/// Runs the blocking browser-setup sequence off the UI thread: register the native host first,
/// then either write the store offer or locate the unpacked `extension` folder for sideloading.
fn run_browser_setup<R, O, F>(register: R, offer: O, find_extension_dir: F) -> BrowserSetupOutcome
where
    R: FnOnce() -> Result<(), String>,
    O: FnOnce() -> Result<bool, String>,
    F: FnOnce() -> Option<PathBuf>,
{
    if let Err(err) = register() {
        return BrowserSetupOutcome::RegisterFailed(err);
    }
    match offer() {
        Ok(true) => BrowserSetupOutcome::Offered,
        Ok(false) => match find_extension_dir() {
            Some(dir) => BrowserSetupOutcome::Sideload(dir),
            None => BrowserSetupOutcome::ExtensionFolderMissing,
        },
        Err(err) => BrowserSetupOutcome::OfferFailed(err),
    }
}

impl SettingsView {
    pub fn new(shared: Arc<SharedAppContext>, theme: ThemeTokens, cx: &mut Context<Self>) -> Self {
        let cfg = shared.config_arc();
        let startup_proxy_error = shared.engine.proxy_config_error();
        let initial_ext_id = cfg.extension_id.clone();
        let ext_id_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "32-char Chromium Extension ID (a-p)", theme);
            if !initial_ext_id.is_empty() {
                input.set_text(initial_ext_id, cx);
            }
            input
        });

        let weak_accent = cx.entity().downgrade();
        let initial_accent_hex = cfg.custom_accent_hex.clone().unwrap_or_default();
        let custom_accent_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "#RRGGBB", theme);
            if !initial_accent_hex.is_empty() {
                input.set_text(initial_accent_hex, cx);
            }
            input.on_submit(move |_, _, app| {
                let _ = weak_accent.update(app, |view, cx| view.apply_custom_hex_inputs(cx));
            });
            input
        });

        let weak_bg = cx.entity().downgrade();
        let initial_bg_hex = cfg.custom_bg_hex.clone().unwrap_or_default();
        let custom_bg_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "#RRGGBB", theme);
            if !initial_bg_hex.is_empty() {
                input.set_text(initial_bg_hex, cx);
            }
            input.on_submit(move |_, _, app| {
                let _ = weak_bg.update(app, |view, cx| view.apply_custom_hex_inputs(cx));
            });
            input
        });

        let weak_proxy = cx.entity().downgrade();
        let initial_proxy = cfg.proxy_url.clone().unwrap_or_default();
        let proxy_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "Proxy URL (optional)", theme);
            if !initial_proxy.is_empty() {
                input.set_text(initial_proxy, cx);
            }
            input.on_submit(move |_, _, app| {
                let _ = weak_proxy.update(app, |view, cx| view.apply_proxy_input(cx));
            });
            input
        });

        let rule_domain_input = cx.new(|cx| TextInput::new(cx, "Domain", theme));
        let rule_subfolder_input = cx.new(|cx| TextInput::new(cx, "Subfolder (optional)", theme));
        let rule_conns_input = cx.new(|cx| TextInput::new(cx, "e.g. 4", theme));

        let start_h = cfg.schedule.start_hour.to_string();
        let end_h = cfg.schedule.end_hour.to_string();
        let weak_sched_a = cx.entity().downgrade();
        let schedule_start_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "Start (0-23)", theme);
            input.set_text(start_h, cx);
            input.on_submit(move |_, _, app| {
                let _ = weak_sched_a.update(app, |view, cx| view.apply_schedule_hours(cx));
            });
            input
        });
        let weak_sched_b = cx.entity().downgrade();
        let schedule_end_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "End (0-23)", theme);
            input.set_text(end_h, cx);
            input.on_submit(move |_, _, app| {
                let _ = weak_sched_b.update(app, |view, cx| view.apply_schedule_hours(cx));
            });
            input
        });

        let mut view = Self {
            shared,
            input_theme: theme,
            focus_handle: cx.focus_handle(),
            back_handle: cx.focus_handle().tab_stop(true),
            focus_handles: HashMap::new(),
            control_cards: HashMap::new(),
            input_cards: Vec::new(),
            current_card: "card-download",
            last_revealed: None,
            nav_selected: NAV_SECTIONS[0].1,
            scroll_handle: gpui::ScrollHandle::new(),
            scroll_anchors: HashMap::new(),
            ext_id_input,
            custom_accent_input,
            custom_bg_input,
            proxy_input,
            proxy_busy: false,
            rule_domain_input,
            rule_subfolder_input,
            rule_conns_input,
            schedule_start_input,
            schedule_end_input,
            appearance_hex_error: None,
            proxy_error: startup_proxy_error,
            rule_error: None,
            schedule_error: None,
            bridge_feedback: None,
            bridge_busy: false,
            portable_mode: is_portable_mode(),
            update_ui: UpdateUi::Idle,
            registration_probe: RegistrationProbeState::new(REGISTRATION_STATUS_TTL),
            autostart_busy: false,
            autostart_error: None,
            picking_folder: false,
            folder_error: None,
        };
        view.refresh_registration_status_if_stale(cx);
        view
    }

    /// Focus target for the panel root, used to open Settings from the main view.
    pub fn panel_focus(&self) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }

    /// Stable focus handle for one settings control. Handles are created once and reused across
    /// renders, so Tab order and focus survive theme flips and conditional sections.
    fn control_handle(
        &mut self,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> gpui::FocusHandle {
        let key = id.into();
        if let Some(handle) = self.focus_handles.get(&key) {
            return handle.clone();
        }
        let handle = cx.focus_handle().tab_stop(true);
        self.focus_handles.insert(key, handle.clone());
        handle
    }

    /// Persistent scroll anchor for one section card; created once so its paint origin survives
    /// across frames (a fresh anchor each render would scroll to the wrong place).
    fn card_anchor(&mut self, card: &'static str) -> gpui::ScrollAnchor {
        self.scroll_anchors
            .entry(card)
            .or_insert_with(|| gpui::ScrollAnchor::for_handle(self.scroll_handle.clone()))
            .clone()
    }

    /// Scrolls the panel so the section holding the newly focused control is visible. The
    /// alignment only runs when focus enters a different card, so Tab does not jump constantly.
    fn reveal_focused(&mut self, window: &mut Window, cx: &mut gpui::App) {
        let Some(focused) = window.focused(cx) else {
            return;
        };
        let chip_card = self
            .focus_handles
            .iter()
            .find(|(_, handle)| **handle == focused)
            .and_then(|(id, _)| self.control_cards.get(id).copied());
        let card = chip_card.or_else(|| {
            self.input_cards
                .iter()
                .find(|(handle, _)| *handle == focused)
                .map(|(_, card)| *card)
        });
        let Some(card) = card else {
            return;
        };
        if self.last_revealed == Some(card) {
            return;
        }
        if let Some(anchor) = self.scroll_anchors.get(card) {
            anchor.scroll_to(window, cx);
            self.last_revealed = Some(card);
            self.nav_selected = nav_section_for(card);
        }
    }

    /// Registers the embedded text inputs with their section card so focus reveals them too.
    fn track_input_cards(&mut self, cx: &gpui::App) {
        let inputs = [
            (&self.ext_id_input, "card-extension"),
            (&self.custom_accent_input, "card-appearance"),
            (&self.custom_bg_input, "card-appearance"),
            (&self.proxy_input, "card-appearance"),
            (&self.rule_domain_input, "card-rules"),
            (&self.rule_subfolder_input, "card-rules"),
            (&self.rule_conns_input, "card-rules"),
            (&self.schedule_start_input, "card-schedule"),
            (&self.schedule_end_input, "card-schedule"),
        ];
        for (input, card) in inputs {
            let handle = input.read(cx).focus_handle(cx);
            if !self.input_cards.iter().any(|(known, _)| *known == handle) {
                self.input_cards.push((handle, card));
            }
        }
    }

    /// Adds a Tab stop, a visible focus ring and Enter/Space activation to a settings chip.
    /// Click and keyboard run the same action, so both paths cannot drift apart.
    // The parameters are deliberately explicit UI plumbing; grouping them in a struct would only
    // move the same values behind another layer.
    #[allow(clippy::too_many_arguments)]
    fn focusable_chip(
        &mut self,
        id: impl Into<SharedString>,
        el: gpui::Stateful<gpui::Div>,
        active: bool,
        theme: ThemeTokens,
        window: &Window,
        cx: &mut Context<Self>,
        activate: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> gpui::Stateful<gpui::Div> {
        let key: SharedString = id.into();
        self.control_cards.insert(key.clone(), self.current_card);
        let handle = self.control_handle(key, cx);
        let focused = handle.is_focused(window);
        let _ = active;
        let ring = theme.text_primary;
        let on_click = activate.clone();
        el.track_focus(&handle)
            .tab_stop(true)
            .when(focused, |el| el.border_color(ring))
            .on_key_down(
                cx.listener(move |this, ev: &gpui::KeyDownEvent, window, cx| {
                    if is_activation_key(ev) {
                        activate(this, window, cx);
                    }
                }),
            )
            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                on_click(this, window, cx);
            }))
    }

    /// Label, value and two chips; both chips are Tab stops with Enter/Space activation.
    #[allow(clippy::too_many_arguments)]
    fn stepper_row(
        &mut self,
        theme: ThemeTokens,
        label: &str,
        value: String,
        dec_id: &'static str,
        inc_id: &'static str,
        window: &Window,
        cx: &mut Context<Self>,
        on_dec: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
        on_inc: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(theme.text_muted)
                    .child(label.to_string()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.focusable_chip(
                        dec_id,
                        action_chip(theme, dec_id, "−", false),
                        false,
                        theme,
                        window,
                        cx,
                        on_dec,
                    ))
                    .child(
                        div()
                            .w(px(24.0))
                            .text_size(px(13.0))
                            .text_center()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(value),
                    )
                    .child(self.focusable_chip(
                        inc_id,
                        action_chip(theme, inc_id, "+", false),
                        false,
                        theme,
                        window,
                        cx,
                        on_inc,
                    )),
            )
    }

    pub fn sync_theme(&mut self, theme: ThemeTokens, cx: &mut Context<Self>) {
        // Rendering calls this every frame; the inputs only need an update after a change.
        if self.input_theme == theme {
            return;
        }
        self.input_theme = theme;
        self.ext_id_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
        self.custom_accent_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
        self.custom_bg_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
        self.proxy_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
        self.rule_domain_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
        self.rule_subfolder_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
        self.rule_conns_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
        self.schedule_start_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
        self.schedule_end_input
            .update(cx, |input, cx| input.set_theme(theme, cx));
    }

    fn apply_schedule_hours(&mut self, cx: &mut Context<Self>) {
        let Ok(start_h) = self
            .schedule_start_input
            .read(cx)
            .text()
            .trim()
            .parse::<u8>()
        else {
            self.schedule_error = Some("Enter start/end hours as 0..23".to_string());
            cx.notify();
            return;
        };
        let Ok(end_h) = self.schedule_end_input.read(cx).text().trim().parse::<u8>() else {
            self.schedule_error = Some("Enter start/end hours as 0..23".to_string());
            cx.notify();
            return;
        };
        if start_h > 23 || end_h > 23 {
            self.schedule_error = Some("Hours must be between 0 and 23".to_string());
            cx.notify();
            return;
        }
        self.schedule_error = None;
        self.shared.update_config(|c| {
            c.schedule.start_hour = start_h;
            c.schedule.end_hour = end_h;
        });
        let sched = self.shared.config_arc().schedule;
        self.shared.engine.set_schedule(sched);
        cx.notify();
    }

    fn add_site_rule(&mut self, cx: &mut Context<Self>) {
        let domain = match normalize_site_domain(self.rule_domain_input.read(cx).text()) {
            Ok(domain) => domain,
            Err(message) => {
                self.rule_error = Some(message);
                cx.notify();
                return;
            }
        };
        let subfolder_raw = self.rule_subfolder_input.read(cx).text().trim().to_string();
        let subfolder = (!subfolder_raw.is_empty()).then_some(subfolder_raw);
        let conns_raw = self.rule_conns_input.read(cx).text().trim().to_string();
        let max_connections = if conns_raw.is_empty() {
            None
        } else {
            match conns_raw.parse::<u8>() {
                Ok(n) if (1..=8).contains(&n) => Some(n),
                _ => {
                    self.rule_error = Some("Max connections must be 1..8".to_string());
                    cx.notify();
                    return;
                }
            }
        };

        // Replacing an existing domain is always allowed; a new rule past
        // the cap is refused visibly instead of dropped at next load.
        let existing = self.shared.config_arc().site_rules.clone();
        if existing.len() >= MAX_SITE_RULES
            && !existing
                .iter()
                .any(|r| r.domain.eq_ignore_ascii_case(&domain))
        {
            self.rule_error = Some(format!("At most {MAX_SITE_RULES} site rules"));
            cx.notify();
            return;
        }
        self.rule_error = None;
        self.shared.update_config(|c| {
            c.site_rules
                .retain(|r| !r.domain.eq_ignore_ascii_case(&domain));
            c.site_rules.push(SiteRule {
                domain,
                subfolder,
                max_connections,
                show_mini: false,
            });
        });
        let rules = self.shared.config_arc().site_rules.clone();
        self.shared.engine.set_site_rules(rules);
        self.rule_domain_input.update(cx, |i, cx| i.clear(cx));
        self.rule_subfolder_input.update(cx, |i, cx| i.clear(cx));
        self.rule_conns_input.update(cx, |i, cx| i.clear(cx));
        cx.notify();
    }

    fn check_updates(&mut self, cx: &mut Context<Self>) {
        if self.update_ui.is_busy() {
            return;
        }
        self.update_ui = UpdateUi::Checking;
        cx.notify();

        let engine = Arc::clone(&self.shared.engine);
        cx.spawn(async move |weak_self, cx| {
            let next = cx
                .background_executor()
                .spawn(async move { check_updates_blocking(&engine) })
                .await;
            let _ = weak_self.update(cx, |this, cx| {
                this.update_ui = next;
                cx.notify();
            });
        })
        .detach();
    }

    /// Downloads the offered package on its own thread (the transfer can take a while on a slow
    /// line) and polls its progress four times a second.
    fn download_update(&mut self, cx: &mut Context<Self>) {
        let UpdateUi::Available {
            version,
            manager,
            update,
        } = self.update_ui.clone()
        else {
            return;
        };
        // A download from an earlier view instance may still be running
        // (it outlives the view by design): show Downloading instead of
        // spawning a second thread whose CAS claim fails misleadingly.
        // Reopening Settings re-checks and lands on Ready when it lands.
        if app_update::download_in_flight() {
            self.update_ui = UpdateUi::Downloading {
                version: version.clone(),
                percent: 0,
            };
            cx.notify();
            return;
        }
        self.update_ui = UpdateUi::Downloading {
            version: version.clone(),
            percent: 0,
        };
        cx.notify();

        let (progress_tx, progress_rx) = std::sync::mpsc::channel::<i16>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let worker_manager = manager.clone();
        let spawned = std::thread::Builder::new()
            .name("leanget-update".to_string())
            .spawn(move || {
                let _ = done_tx.send(app_update::download(&worker_manager, &update, progress_tx));
            });
        if let Err(err) = spawned {
            self.update_ui =
                UpdateUi::Failed(format!("Could not start the update download: {err}"));
            return;
        }

        cx.spawn(async move |weak_self, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let percent = progress_rx.try_iter().last();
                let finished = match done_rx.try_recv() {
                    Ok(result) => Some(result),
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        Some(Err("The update download stopped unexpectedly.".to_string()))
                    }
                };
                let done = finished.is_some();
                let alive = weak_self.update(cx, |this, cx| {
                    match finished {
                        Some(Ok(())) => {
                            this.update_ui = UpdateUi::Ready {
                                version: version.clone(),
                                manager: manager.clone(),
                            };
                        }
                        Some(Err(err)) => this.update_ui = UpdateUi::Failed(err),
                        None => {
                            if let (UpdateUi::Downloading { percent: shown, .. }, Some(p)) =
                                (&mut this.update_ui, percent)
                            {
                                *shown = p;
                            }
                        }
                    }
                    cx.notify();
                });
                // A closed Settings view stops polling; the download itself finishes and the next
                // check finds the package on disk (`InstalledCheck::Ready`).
                if done || alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Hands the downloaded package to the Velopack updater and quits normally (queue and config
    /// are flushed); the updater waits for the exit, applies the package and starts LeanGet again.
    /// Interrupted transfers resume from their `.leanget.part` files after the restart.
    fn restart_to_update(&mut self, cx: &mut Context<Self>) {
        let UpdateUi::Ready { manager, .. } = self.update_ui.clone() else {
            return;
        };
        // WHY: `restart_to_apply` spawns/waits on the updater process and must never block the
        // GPUI UI thread.
        // Record the user's restart intent synchronously, before spawning:
        // the quit path must yield to it instead of claiming the apply and
        // silently downgrading the restart to an on-exit install.
        app_update::note_restart_intent();
        self.update_ui = UpdateUi::Restarting;
        cx.notify();
        let shared = Arc::clone(&self.shared);
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        // Plain thread, not the GPUI executor: closing the window to tray
        // ends the GPUI session and could drop the executor future before
        // the apply is even registered with the updater. The thread owns
        // the Quit request; the poller below only surfaces errors while
        // this view is still alive.
        // Spawn failure must surface (and clear the intent): swallowing it
        // would strand the UI in Restarting and suppress the on-exit apply.
        if let Err(err) = std::thread::Builder::new()
            .name("leanget-update-apply".to_string())
            .spawn(move || match app_update::restart_to_apply(&manager) {
                Ok(()) => shared.request_mode(AppMode::Quit),
                Err(err) => {
                    let _ = tx.send(err);
                }
            })
        {
            app_update::clear_restart_intent();
            self.update_ui = UpdateUi::Failed(format!("could not start the updater thread: {err}"));
            cx.notify();
            return;
        }
        cx.spawn(async move |weak_self, cx| {
            loop {
                match rx.try_recv() {
                    Ok(err) => {
                        let _ = weak_self.update(cx, |this, cx| {
                            this.update_ui = UpdateUi::Failed(err);
                            cx.notify();
                        });
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(100))
                            .await;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        // Apply thread ended without reporting (should not
                        // happen): unstick intent + UI so quit can apply
                        // on exit and the user is not stranded in Restarting.
                        app_update::clear_restart_intent();
                        let _ = weak_self.update(cx, |this, cx| {
                            if matches!(this.update_ui, UpdateUi::Restarting) {
                                this.update_ui = UpdateUi::Failed(
                                    "the updater thread ended unexpectedly".to_string(),
                                );
                                cx.notify();
                            }
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    fn apply_proxy_input(&mut self, cx: &mut Context<Self>) {
        if self.proxy_busy {
            return;
        }
        let raw = self.proxy_input.read(cx).text().trim().to_string();
        let next = if raw.is_empty() { None } else { Some(raw) };
        let shared = Arc::clone(&self.shared);
        self.proxy_busy = true;
        // WHY: `set_proxy` builds two `reqwest::Client`s (TLS/proxy setup) and swaps them under
        // locks; keep that off the GPUI UI thread and serialize apply/clear clicks.
        cx.spawn(async move |weak, cx| {
            let next_for_config = next.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let applied = shared.engine.set_proxy(next.as_deref());
                    if applied.is_ok() {
                        shared.update_config(|c| c.proxy_url = next_for_config);
                    }
                    applied
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.proxy_busy = false;
                match result {
                    Ok(()) => this.proxy_error = None,
                    Err(err) => this.proxy_error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Re-resolves the tokens from the saved config so the inputs follow an appearance change in
    /// the same frame; the main view re-renders through its observer.
    fn apply_appearance(&mut self, cx: &mut Context<Self>) {
        let cfg = self.shared.config_arc();
        self.sync_theme(ThemeTokens::from_config(&cfg), cx);
        cx.notify();
    }

    fn apply_custom_hex_inputs(&mut self, cx: &mut Context<Self>) {
        let raw_accent = self.custom_accent_input.read(cx).text().trim().to_string();
        let raw_bg = self.custom_bg_input.read(cx).text().trim().to_string();

        let next_accent = if raw_accent.is_empty() {
            None
        } else if let Some(hex) = parse_hex_rgb(&raw_accent) {
            Some(format_hex_rgb(hex))
        } else {
            self.appearance_hex_error =
                Some("Invalid accent hex — use #RRGGBB (e.g. #00E5FF)".to_string());
            cx.notify();
            return;
        };

        let next_bg = if raw_bg.is_empty() {
            None
        } else if let Some(hex) = parse_hex_rgb(&raw_bg) {
            Some(format_hex_rgb(hex))
        } else {
            self.appearance_hex_error =
                Some("Invalid background hex — use #RRGGBB (e.g. #0F172A)".to_string());
            cx.notify();
            return;
        };

        self.appearance_hex_error = None;
        if let Some(ref formatted) = next_accent {
            self.custom_accent_input
                .update(cx, |input, cx| input.set_text(formatted.clone(), cx));
        }
        if let Some(ref formatted) = next_bg {
            self.custom_bg_input
                .update(cx, |input, cx| input.set_text(formatted.clone(), cx));
        }
        self.shared.update_config(|c| {
            c.custom_accent_hex = next_accent;
            c.custom_bg_hex = next_bg;
        });
        self.apply_appearance(cx);
    }

    fn host_exe_path() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("leanget-host.exe")))
            .unwrap_or_else(|| PathBuf::from("leanget-host.exe"))
    }

    /// The folder holding the unpacked extension, or `None` when it is not shipped with this
    /// install (for example the standalone exe).
    fn extension_folder_path() -> Option<PathBuf> {
        // Installed/portable layout: `extension\` sits next to the exe. A repo checkout runs
        // from `<repo>\target\<profile>\`, so also try the two parent folders. The build-time
        // `CARGO_MANIFEST_DIR` is deliberately not used: it would bake the build machine's
        // home directory into every shipped binary.
        let exe = std::env::current_exe().ok()?;
        exe.ancestors()
            .skip(1)
            .take(3)
            .map(|dir| dir.join("extension"))
            .find(|candidate| candidate.join("manifest.json").is_file())
    }

    /// Opens the folder picker on its own STA thread. `IFileOpenDialog::Show` runs a modal message
    /// loop; called inside this GPUI click handler it re-entered GPUI's window procedure while the
    /// app state was borrowed, which panicked and aborted the process (same class as AGENTS.md
    /// invariant 3). On a separate thread GPUI keeps pumping its own messages normally.
    fn pick_download_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picking_folder {
            return;
        }
        self.picking_folder = true;
        self.folder_error = None;
        let owner = hwnd_from_window(window);
        cx.spawn(async move |weak, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    std::thread::Builder::new()
                        .name("leanget-folder-picker".into())
                        .spawn(move || shell::pick_folder_blocking(owner))
                        .map_err(|err| format!("could not start the folder picker: {err}"))?
                        .join()
                        .map_err(|_| "the folder picker stopped unexpectedly".to_string())?
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.picking_folder = false;
                match picked {
                    Ok(Some(folder)) => {
                        this.shared.update_config(|cfg| {
                            cfg.download_dir = folder.clone();
                        });
                        let cfg = this.shared.config_arc();
                        this.shared.engine.update_settings(
                            cfg.max_concurrent_downloads,
                            cfg.segments_per_download,
                            cfg.download_dir.clone(),
                        );
                    }
                    Ok(None) => {}
                    Err(err) => this.folder_error = Some(format!("Folder picker failed: {err}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn refresh_registration_status_if_stale(&mut self, cx: &mut Context<Self>) {
        let Some(generation) = self
            .registration_probe
            .begin_refresh_if_stale(Instant::now())
        else {
            return;
        };
        // WHY: `registration_status` reads the manifest JSON from disk and queries three HKCU
        // registry keys; keep it off the GPUI render thread.
        cx.spawn(async move |weak, cx| {
            let status = cx
                .background_executor()
                .spawn(async move {
                    let host_exe = Self::host_exe_path();
                    native_host_reg::registration_status(&host_exe)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this
                    .registration_probe
                    .finish_refresh(generation, status, Instant::now())
                {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn register_bridge(&mut self, cx: &mut Context<Self>) {
        if self.bridge_busy {
            return;
        }
        let ext_id = self.ext_id_input.read(cx).text().trim().to_string();
        let host_exe = Self::host_exe_path();
        let shared = Arc::clone(&self.shared);
        self.bridge_busy = true;
        self.bridge_feedback = None;
        cx.notify();

        // WHY: `register_native_host` reads/writes the manifest and HKCU registry keys
        // (including rollback I/O on failure); keep blocking OS calls off the GPUI UI thread.
        cx.spawn(async move |weak, cx| {
            let (result, status) = cx
                .background_executor()
                .spawn(async move {
                    let registered = native_host_reg::register_native_host(&ext_id, &host_exe);
                    if registered.is_ok() {
                        shared.update_config(|cfg| cfg.extension_id = ext_id);
                    }
                    let status = native_host_reg::registration_status(&host_exe);
                    (registered, status)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.bridge_busy = false;
                this.bridge_feedback = Some(match result {
                    Ok(manifest_path) => (
                        true,
                        format!(
                            "Registered for Chrome/Brave/Edge ({})",
                            manifest_path.display()
                        ),
                    ),
                    Err(err) => (false, err.to_string()),
                });
                // The registry/manifest just changed: apply the fresh status immediately without
                // letting an older background probe overwrite it.
                this.registration_probe.record_fresh(status, Instant::now());
                cx.notify();
            });
        })
        .detach();
    }

    fn add_extension_for_browser(
        &mut self,
        browser: native_host_reg::ChromiumBrowser,
        cx: &mut Context<Self>,
    ) {
        if self.bridge_busy {
            return;
        }
        let ext_id = self.ext_id_input.read(cx).text().trim().to_string();
        let host_exe = Self::host_exe_path();
        let name = browser.display_name();
        let shared = Arc::clone(&self.shared);
        self.bridge_busy = true;
        self.bridge_feedback = None;
        cx.notify();

        // WHY: registration, store-offer registry writes and extension-folder probing are blocking
        // OS calls; serialize them under `bridge_busy` and run them off the GPUI UI thread.
        cx.spawn(async move |weak, cx| {
            let (outcome, status) = cx
                .background_executor()
                .spawn(async move {
                    let outcome = run_browser_setup(
                        || {
                            native_host_reg::register_native_host(&ext_id, &host_exe)
                                .map_err(|err| err.to_string())?;
                            shared.update_config(|cfg| cfg.extension_id = ext_id);
                            Ok(())
                        },
                        || {
                            native_host_reg::offer_extension(browser)
                                .map_err(|err| err.to_string())
                        },
                        Self::extension_folder_path,
                    );
                    let status = native_host_reg::registration_status(&host_exe);
                    (outcome, status)
                })
                .await;

            let feedback = match outcome {
                BrowserSetupOutcome::Sideload(dir) => {
                    let url = browser.extensions_url();
                    let alive = weak.update(cx, |this, cx| {
                        this.registration_probe.record_fresh(status, Instant::now());
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(url.to_string()));
                        cx.notify();
                    });
                    if alive.is_err() {
                        return;
                    }
                    let dir_display = dir.display().to_string();
                    // Manual (developer-mode) install: reveal the `extension` folder and launch a
                    // fresh browser window in this order on one background worker so the browser
                    // ends up in front with the address bar ready for Ctrl+V.
                    let launch = cx
                        .background_executor()
                        .spawn(async move {
                            let _ = shell::open_folder_blocking(&dir);
                            browser.open_new_window()
                        })
                        .await;
                    let _ = weak.update(cx, |this, cx| {
                        this.bridge_busy = false;
                        this.bridge_feedback = Some(match launch {
                            Ok(()) => (
                                true,
                                format!(
                                    "Copied `{url}`. In the new {name} window press Ctrl+V and Enter, turn on Developer mode, then drag the highlighted `extension` folder onto the page (or click Load unpacked and choose {dir_display})."
                                ),
                            ),
                            Err(err) => (
                                false,
                                format!(
                                    "{err}. Open {name} yourself and paste `{url}` (copied) into its address bar, turn on Developer mode, then drag the highlighted `extension` folder onto the page."
                                ),
                            ),
                        });
                        cx.notify();
                    });
                    return;
                }
                BrowserSetupOutcome::RegisterFailed(err) => (
                    false,
                    format!(
                        "Browser bridge not registered: {err}. The portable ZIP ships `leanget-host.exe` and the `extension` folder next to `leanget.exe`."
                    ),
                ),
                BrowserSetupOutcome::Offered => (
                    true,
                    format!(
                        "{name}: extension offer written. Restart {name} and click Enable when prompted."
                    ),
                ),
                BrowserSetupOutcome::OfferFailed(err) => (false, err),
                BrowserSetupOutcome::ExtensionFolderMissing => (
                    false,
                    "The `extension` folder was not found next to leanget.exe. Use the portable ZIP from the release page, which includes it."
                        .to_string(),
                ),
            };

            let _ = weak.update(cx, |this, cx| {
                this.bridge_busy = false;
                this.registration_probe.record_fresh(status, Instant::now());
                this.bridge_feedback = Some(feedback);
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_autostart(&mut self, cx: &mut Context<Self>) {
        if self.autostart_busy {
            return;
        }
        let cfg = self.shared.config_arc();
        let next = !cfg.start_with_windows;
        let start_minimized = cfg.start_minimized_to_tray;
        self.apply_autostart_async(
            next,
            start_minimized,
            move |c| c.start_with_windows = next,
            cx,
        );
    }

    fn toggle_start_minimized(&mut self, cx: &mut Context<Self>) {
        if self.autostart_busy {
            return;
        }
        let cfg = self.shared.config_arc();
        let next = !cfg.start_minimized_to_tray;
        if !cfg.start_with_windows {
            self.autostart_error = None;
            self.shared
                .update_config(|c| c.start_minimized_to_tray = next);
            cx.notify();
            return;
        }
        self.apply_autostart_async(true, next, move |c| c.start_minimized_to_tray = next, cx);
    }

    fn apply_autostart_async(
        &mut self,
        enabled: bool,
        start_minimized: bool,
        commit_config: impl FnOnce(&mut crate::config::Config) + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.autostart_busy = true;
        let shared = Arc::clone(&self.shared);
        // WHY: writing or deleting `HKCU\...\Run` can stall under AV/EDR hooks; keep it off the
        // GPUI UI thread and serialize both startup toggles under `autostart_busy`.
        cx.spawn(async move |weak, cx| {
            let applied = cx
                .background_executor()
                .spawn(async move {
                    let result = try_set_autostart(
                        std::env::current_exe(),
                        enabled,
                        start_minimized,
                        native_host_reg::set_autostart,
                    );
                    if result.is_ok() {
                        shared.update_config(commit_config);
                    }
                    result
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.autostart_busy = false;
                match applied {
                    Ok(()) => this.autostart_error = None,
                    // Registry write failed: leave the config untouched so the toggle keeps showing the truth.
                    Err(err) => this.autostart_error = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn render_panel(
        &mut self,
        theme: ThemeTokens,
        on_back: impl Fn(&mut Window, &mut gpui::App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let cfg = self.shared.config_arc();
        // Keep the text inputs in step with the resolved theme (e.g. a System dark/light flip).
        self.sync_theme(theme, cx);
        self.track_input_cards(cx);
        let save_error = SharedAppContext::last_config_error();
        let on_back: BackHandler = std::rc::Rc::new(on_back);

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.window_bg)
            .text_color(theme.text_primary)
            .key_context("LeanGetSettings")
            .track_focus(&self.focus_handle)
            .tab_stop(false)
            .on_action(
                cx.listener(|this, _: &crate::ui::main_view::FocusNext, window, cx| {
                    window.focus_next();
                    this.reveal_focused(window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::ui::main_view::FocusPrev, window, cx| {
                    window.focus_prev();
                    this.reveal_focused(window, cx);
                }),
            )
            .on_action({
                let on_back = std::rc::Rc::clone(&on_back);
                move |_: &SettingsBack, window: &mut Window, cx: &mut gpui::App| {
                    on_back(window, cx);
                }
            })
            .p_4()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pb_2()
                    .border_b_1()
                    .border_color(theme.hairline)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child("Settings"),
                            )
                            .when(self.portable_mode, |el| {
                                el.child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(theme.surface)
                                        .border_1()
                                        .border_color(theme.accent)
                                        .text_size(px(13.0))
                                        .text_color(theme.accent_text)
                                        .child("Portable Mode"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("settings-back")
                            .px_3()
                            .py_1()
                            .rounded_sm()
                            .bg(theme.surface_alt)
                            .border_1()
                            .border_color(theme.control_border)
                            .text_size(px(13.0))
                            .cursor_pointer()
                            .track_focus(&self.back_handle)
                            .tab_stop(true)
                            .when(self.back_handle.is_focused(window), |el| {
                                el.border_color(theme.text_primary)
                            })
                            .hover(|s| s.bg(theme.surface_hover))
                            .active(|s| s.bg(theme.surface_hover).border_color(theme.accent))
                            .on_key_down({
                                let on_back = std::rc::Rc::clone(&on_back);
                                cx.listener(move |_, ev: &gpui::KeyDownEvent, window, cx| {
                                    if is_activation_key(ev) {
                                        on_back(window, cx);
                                    }
                                })
                            })
                            .on_click({
                                let on_back = std::rc::Rc::clone(&on_back);
                                cx.listener(move |_, _, window, cx| on_back(window, cx))
                            })
                            .child("Back"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    .child(self.render_nav(theme, window, cx))
                    .child(
                        div()
                            .id("settings-scroll")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            // Without min_w_0 the cards widen the column past the window next to the sidebar.
                            .min_w_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll_handle)
                            .gap_3()
                            .when_some(save_error, |el, err| {
                                el.child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(theme.danger)
                                        .child(format!("Could not save settings: {err}")),
                                )
                            })
                            .child(self.card_download(theme, &cfg, window, cx))
                            .child(self.card_speed_limit(theme, &cfg, window, cx))
                            .child(self.card_concurrency(theme, &cfg, window, cx))
                            .child(self.card_appearance(theme, &cfg, window, cx))
                            .child(self.card_close_behavior(theme, &cfg, window, cx))
                            .child(self.card_startup(theme, &cfg, window, cx))
                            .child(self.card_extension(theme, window, cx))
                            .child(self.card_schedule(theme, &cfg, window, cx))
                            .child(self.card_site_rules(theme, &cfg, window, cx))
                            .child(self.card_updates(theme, window, cx)),
                    ),
            )
    }

    /// Left category list; each entry scrolls to the first card of its group.
    fn render_nav(
        &mut self,
        theme: ThemeTokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("settings-nav")
            .w(px(168.0))
            .flex_none()
            .flex()
            .flex_col()
            .gap_0p5()
            .children(NAV_SECTIONS.iter().map(|&(label, card)| {
                let active = self.nav_selected == card;
                // Format the nav id once and share it: the focus handle key
                // and the element id are the same `nav-{card}` string.
                let nav_id = SharedString::from(format!("nav-{card}"));
                let handle = self.control_handle(nav_id.clone(), cx);
                let focused = handle.is_focused(window);
                let go = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    this.nav_selected = card;
                    this.last_revealed = Some(card);
                    this.card_anchor(card).scroll_to(window, cx);
                    cx.notify();
                };
                div()
                    .id(nav_id)
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(34.0))
                    .px_2()
                    .rounded(crate::ui::theme::metrics::RADIUS_MD)
                    .border_1()
                    .border_color(if focused {
                        theme.text_primary
                    } else {
                        gpui::transparent_black()
                    })
                    .when(active, |el| el.bg(theme.surface_alt))
                    .text_size(px(13.0))
                    .text_color(if active {
                        theme.text_primary
                    } else {
                        theme.text_muted
                    })
                    .when(active, |el| el.font_weight(gpui::FontWeight::SEMIBOLD))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.surface_hover).text_color(theme.text_primary))
                    .track_focus(&handle)
                    .tab_stop(true)
                    .on_key_down(
                        cx.listener(move |this, ev: &gpui::KeyDownEvent, window, cx| {
                            if is_activation_key(ev) {
                                go(this, window, cx);
                            }
                        }),
                    )
                    .on_click(cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                        go(this, window, cx);
                    }))
                    .child(div().w(px(3.0)).h(px(16.0)).rounded(px(2.0)).bg(if active {
                        theme.accent
                    } else {
                        gpui::transparent_black()
                    }))
                    .child(label)
            }))
    }
}

/// Sidebar categories: label and the card each one scrolls to.
const NAV_SECTIONS: [(&str, &str); 7] = [
    ("Downloads", "card-download"),
    ("Appearance", "card-appearance"),
    ("Behavior", "card-close"),
    ("Browser", "card-extension"),
    ("Schedule", "card-schedule"),
    ("Site rules", "card-rules"),
    ("About", "card-updates"),
];

/// Maps any card id to the sidebar entry that owns it.
fn nav_section_for(card: &str) -> &'static str {
    match card {
        "card-speed" | "card-concurrency" => "card-download",
        "card-startup" => "card-close",
        other => NAV_SECTIONS
            .iter()
            .find(|(_, c)| *c == other)
            .map_or(NAV_SECTIONS[0].1, |(_, c)| c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn every_card_maps_to_a_sidebar_entry() {
        let cards = [
            ("card-download", "card-download"),
            ("card-speed", "card-download"),
            ("card-concurrency", "card-download"),
            ("card-appearance", "card-appearance"),
            ("card-close", "card-close"),
            ("card-startup", "card-close"),
            ("card-extension", "card-extension"),
            ("card-schedule", "card-schedule"),
            ("card-rules", "card-rules"),
            ("card-updates", "card-updates"),
        ];
        for (card, section) in cards {
            assert_eq!(nav_section_for(card), section, "{card}");
        }
        assert!(NAV_SECTIONS.iter().all(|(_, c)| nav_section_for(c) == *c));
    }

    #[test]
    fn autostart_success_passes_arguments_through() {
        let calls = RefCell::new(Vec::new());
        let result = try_set_autostart(
            Ok(PathBuf::from(r"C:\app\leanget.exe")),
            true,
            false,
            |e, p, m| {
                calls.borrow_mut().push((e, p.to_path_buf(), m));
                Ok::<(), String>(())
            },
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            calls.into_inner(),
            vec![(true, PathBuf::from(r"C:\app\leanget.exe"), false)]
        );
    }

    #[test]
    fn autostart_registry_failure_is_reported_not_swallowed() {
        let result = try_set_autostart(Ok(PathBuf::from("x.exe")), true, true, |_, _, _| {
            Err("registry error (Win32 code 5)")
        });
        let msg = result.expect_err("failure must surface");
        assert!(msg.contains("registry error (Win32 code 5)"), "{msg}");
    }

    #[test]
    fn autostart_without_exe_path_never_touches_registry() {
        let mut touched = false;
        let result = try_set_autostart(
            Err(std::io::Error::other("no exe")),
            true,
            false,
            |_, _, _| {
                touched = true;
                Ok::<(), String>(())
            },
        );
        assert!(result.is_err());
        assert!(!touched);
    }

    #[test]
    fn browser_setup_stops_when_registration_fails() {
        let mut offer_called = false;
        let mut dir_called = false;
        let outcome = run_browser_setup(
            || Err("missing host exe".to_string()),
            || {
                offer_called = true;
                Ok(true)
            },
            || {
                dir_called = true;
                Some(PathBuf::from("extension"))
            },
        );
        assert_eq!(
            outcome,
            BrowserSetupOutcome::RegisterFailed("missing host exe".to_string())
        );
        assert!(!offer_called);
        assert!(!dir_called);
    }

    #[test]
    fn browser_setup_returns_offered_without_probing_extension_dir() {
        let mut dir_called = false;
        let outcome = run_browser_setup(
            || Ok(()),
            || Ok(true),
            || {
                dir_called = true;
                Some(PathBuf::from("extension"))
            },
        );
        assert_eq!(outcome, BrowserSetupOutcome::Offered);
        assert!(!dir_called);
    }

    #[test]
    fn browser_setup_reports_offer_error() {
        let mut dir_called = false;
        let outcome = run_browser_setup(
            || Ok(()),
            || Err("registry denied".to_string()),
            || {
                dir_called = true;
                Some(PathBuf::from("extension"))
            },
        );
        assert_eq!(
            outcome,
            BrowserSetupOutcome::OfferFailed("registry denied".to_string())
        );
        assert!(!dir_called);
    }

    #[test]
    fn browser_setup_falls_back_to_sideload_or_missing_folder() {
        let dir = PathBuf::from(r"C:\app\extension");
        let sideload = run_browser_setup(|| Ok(()), || Ok(false), || Some(dir.clone()));
        assert_eq!(sideload, BrowserSetupOutcome::Sideload(dir));

        let missing = run_browser_setup(|| Ok(()), || Ok(false), || None);
        assert_eq!(missing, BrowserSetupOutcome::ExtensionFolderMissing);
    }

    fn sample_reg_status(chrome: bool) -> RegistrationStatus {
        RegistrationStatus {
            manifest_path: PathBuf::from(r"C:\app\leanget-host.json"),
            manifest_exists: chrome,
            host_exe_exists: true,
            chrome_registered: chrome,
            brave_registered: false,
            edge_registered: false,
        }
    }

    #[test]
    fn registration_probe_dedupes_in_flight_and_respects_ttl() {
        let mut probe = RegistrationProbeState::new(Duration::from_secs(2));
        let t0 = Instant::now();

        let gen1 = probe
            .begin_refresh_if_stale(t0)
            .expect("initial probe must start");
        assert_eq!(probe.begin_refresh_if_stale(t0), None);
        assert!(probe.finish_refresh(gen1, sample_reg_status(false), t0));
        assert_eq!(probe.cached(), Some(&sample_reg_status(false)));

        // Within the TTL no new probe should start.
        assert_eq!(
            probe.begin_refresh_if_stale(t0 + Duration::from_millis(1999)),
            None
        );

        // At TTL expiry a refresh starts; an unchanged result needs no repaint.
        let t1 = t0 + Duration::from_secs(2);
        let gen2 = probe
            .begin_refresh_if_stale(t1)
            .expect("stale probe must start");
        assert!(!probe.finish_refresh(gen2, sample_reg_status(false), t1));
    }

    #[test]
    fn registration_probe_record_fresh_drops_stale_in_flight_result() {
        let mut probe = RegistrationProbeState::new(Duration::from_secs(2));
        let t0 = Instant::now();

        let stale_gen = probe
            .begin_refresh_if_stale(t0)
            .expect("background probe starts");
        let fresh = sample_reg_status(true);
        probe.record_fresh(fresh.clone(), t0 + Duration::from_millis(50));

        // The older probe finishing afterwards must neither overwrite `fresh` nor trigger repaint.
        assert!(!probe.finish_refresh(
            stale_gen,
            sample_reg_status(false),
            t0 + Duration::from_millis(100),
        ));
        assert_eq!(probe.cached(), Some(&fresh));
    }
}
