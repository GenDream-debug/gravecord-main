//! The unified Gravecord page and its nested Report a Bug page, in the Gravecord group of the settings sidebar.
//!
//! Combines upstream's unified `Settings > Gravecord` overview (version/channel/build date, single updater action
//! button, sanitized collapsible "What's New" release notes, Stable/Nightly channel segmented control, live private
//! working set memory readout, nested Report a Bug row, and server invite row) with the fork's portable Windows
//! self-updater controls (`State::Available`, `status.portable`, auto-check, auto-download, skipped version, and
//! repository link to `updater::repository()`).

use super::{ButtonKind, button, color, divider, mask_icon};
use crate::ui::{Root, motion};
use crate::updater::{self, Channel, State, Version};
use gpui::{
    AnyElement, ClipboardItem, Context, FontWeight, SharedString, div, prelude::*, px, svg,
};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Invite code for the Gravecord community server, opened inside gravecord through the existing invite modal.
pub(crate) const GRAVECORD_INVITE_CODE: &str = "8UV9SQTtAB";

/// How often the Gravecord page refreshes the process's private working set while visible.
const MEMORY_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

/// Whether the collapsible "What's New" section is expanded.
static WHATS_NEW_OPEN: AtomicBool = AtomicBool::new(true);

/// Where testers open an issue: the update repository's new-issue page (`updater::repository`).
pub(crate) fn issues_url() -> String {
    format!("{}/issues/new", updater::repository().trim_end_matches('/'))
}

/// The repository's releases page ("All releases").
pub(crate) fn releases_url() -> String {
    format!("{}/releases", updater::repository().trim_end_matches('/'))
}

/// The Gravecord server and its #help forum.
const HELP: (dc_state::Id, dc_state::Id) = (1_578_732_708_551_589_920, 1_579_160_308_386_373_702);

/// The report file of the Report a Bug page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) enum Report {
    #[default]
    None,
    Saving,
    Saved(crate::bug_report::Saved),
    Failed(String),
}

impl Report {
    /// The page is opened anew: a report saved on an earlier visit says nothing about the problem of this one.
    pub(in crate::ui) fn reopened(&mut self) {
        if *self != Self::Saving {
            *self = Self::None;
        }
    }

    /// What the page says about it.
    fn text(&self, logging: bool) -> String {
        match self {
            Self::None if !logging => "gravecord has kept no log so far, so a report could not say what went wrong. \
                 Keep a log from now on, make the problem happen again, then save the report."
                .to_owned(),
            Self::None => "Puts the logs, the last crash and your version into one file. Save it soon after the \
                 problem. If you had to restart in between, that is fine too."
                .to_owned(),
            Self::Saving => "Collecting the logs...".to_owned(),
            Self::Saved(saved) => {
                let name = saved.path.file_name().unwrap_or_default().to_string_lossy();
                let folder = saved.path.parent().and_then(Path::file_name).unwrap_or_default();
                format!(
                    "{name} ({}) is in {}. Attach it to your post.",
                    size_text(saved.bytes),
                    folder.to_string_lossy()
                )
            }
            Self::Failed(why) => format!("The report could not be saved: {why}"),
        }
    }
}

fn size_text(bytes: u64) -> String {
    if bytes < 100_000 {
        format!("{} KB", bytes.div_ceil(1000))
    } else {
        format!("{:.1} MB", bytes as f64 / 1_000_000.)
    }
}

/// Live private working set sample and its cancellable 2-second refresh task.
#[derive(Default)]
pub(in crate::ui) struct MemoryMonitor {
    bytes: Option<u64>,
    task: Option<gpui::Task<()>>,
}

impl MemoryMonitor {
    /// Drops any running refresh task immediately so no timer remains after leaving the page or hiding the window.
    pub(in crate::ui) fn stop(&mut self) {
        self.task = None;
    }

    #[cfg(all(test, feature = "capture"))]
    pub(in crate::ui) fn is_running(&self) -> bool {
        self.task.is_some()
    }
}

/// Formats private working set bytes as rounded MiB ("214 MB"), matching Task Manager's MB units.
pub(crate) fn format_memory_mb(bytes: u64) -> String {
    let mb = bytes.saturating_add(1 << 19) >> 20;
    format!("{mb} MB")
}

/// Platform capability for updater status copy when `status.not_installed` is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdatePlatform {
    Windows,
    Linux,
    Unsupported,
}

impl UpdatePlatform {
    fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Unsupported
        }
    }
}

/// What clicking the Gravecord page's updater button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdaterAction {
    None,
    Check,
    Download,
    Restart,
}

/// Button state and accompanying status note derived from [`updater::State`] and [`updater::Status`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UpdaterView {
    pub button_label: String,
    pub primary: bool,
    pub enabled: bool,
    pub action: UpdaterAction,
    pub note: Option<String>,
    pub is_error: bool,
}

fn month_name(month: u32) -> Option<&'static str> {
    match month {
        1 => Some("January"),
        2 => Some("February"),
        3 => Some("March"),
        4 => Some("April"),
        5 => Some("May"),
        6 => Some("June"),
        7 => Some("July"),
        8 => Some("August"),
        9 => Some("September"),
        10 => Some("October"),
        11 => Some("November"),
        12 => Some("December"),
        _ => None,
    }
}

fn parse_iso_date(text: &str) -> Option<(i32, u32, u32)> {
    let mut parts = text.trim().split('-');
    let year: i32 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some((year, month, day))
}

/// Formats the running version with its channel and build date (e.g. `"0.6.2 stable, 18 December"`).
pub(crate) fn version_subtitle(version: &Version, tester: bool, build_date: &str) -> String {
    let nightly = version.is_nightly() || tester;
    let ver = if version.is_nightly() {
        version.core_string()
    } else {
        version.to_string()
    };
    let channel = if nightly { "nightly" } else { "stable" };
    let date = version
        .nightly_stamp_date()
        .or_else(|| parse_iso_date(build_date))
        .and_then(|(_, month, day)| month_name(month).map(|name| format!("{day} {name}")));
    match date {
        Some(date) => format!("{ver} {channel}, {date}"),
        None => format!("{ver} {channel}"),
    }
}

/// "Last checked at 18:30." in local time.
fn checked_at(seconds: u64) -> String {
    use chrono::TimeZone as _;
    chrono::Local
        .timestamp_opt(seconds as i64, 0)
        .single()
        .map(|time| format!("Last checked at {}.", time.format("%H:%M")))
        .unwrap_or_default()
}

/// Computes the single updater button state and status message for every updater state and platform.
pub(crate) fn updater_view_for(
    state: &State,
    status: &updater::Status,
    platform: UpdatePlatform,
) -> UpdaterView {
    let checked = status.last_checked.map(checked_at).unwrap_or_default();
    match state {
        State::Available { version } => {
            let size = status
                .available_size
                .map(|b| format!(" ({:.1} MB)", b as f64 / 1_000_000.))
                .unwrap_or_default();
            UpdaterView {
                button_label: "Download & Update".to_owned(),
                primary: true,
                enabled: true,
                action: UpdaterAction::Download,
                note: Some(
                    format!("Version {version}{size} is available from GitHub. {checked}")
                        .trim()
                        .to_owned(),
                ),
                is_error: false,
            }
        }
        State::Ready { version } => {
            let note = if let Some((done, total)) = status.progress {
                format!(
                    "Version {version} is ready. Downloading newer version ({}% of {:.1} MB).",
                    done.saturating_mul(100) / total.max(1),
                    total as f64 / 1_000_000.
                )
            } else if status.checking {
                format!("Version {version} is ready. Checking for a newer update...")
            } else if let Some(error) = &status.error {
                format!("Version {version} is ready. Last check failed: {error}. {checked}")
                    .trim()
                    .to_owned()
            } else if status.last_checked.is_some() {
                format!(
                    "Version {version} is ready. Restart to install it. Gravecord opens again on its own. {checked}"
                )
            } else {
                format!(
                    "Version {version} is ready. Restart to install it. Gravecord opens again on its own."
                )
            };
            UpdaterView {
                button_label: "Restart to Update".to_owned(),
                primary: true,
                enabled: true,
                action: UpdaterAction::Restart,
                note: Some(note),
                is_error: false,
            }
        }
        State::Downloading { version } => {
            let (button_label, progress_note) = match status.progress {
                Some((done, total)) => {
                    let pct = done.saturating_mul(100) / total.max(1);
                    (
                        format!("Downloading {pct}%"),
                        format!(" {pct}% of {:.1} MB.", total as f64 / 1_000_000.),
                    )
                }
                None => ("Downloading...".to_owned(), String::new()),
            };
            UpdaterView {
                button_label,
                primary: false,
                enabled: false,
                action: UpdaterAction::None,
                note: Some(format!(
                    "Downloading version {version}. Checked and verified before it can be installed.{progress_note}"
                )),
                is_error: false,
            }
        }
        State::NotAvailable if status.checking => UpdaterView {
            button_label: "Checking...".to_owned(),
            primary: false,
            enabled: false,
            action: UpdaterAction::None,
            note: Some("Checking for updates.".to_owned()),
            is_error: false,
        },
        State::NotAvailable if status.not_installed => {
            let note = match platform {
                UpdatePlatform::Linux => {
                    "Updates need the AppImage. This copy was not started from the AppImage, so it is updated by the package or archive it came from."
                }
                UpdatePlatform::Windows => {
                    "Updates need the portable folder or installed app. This development build cannot replace itself."
                }
                UpdatePlatform::Unsupported => {
                    "This build does not update itself. Install updates from the package or archive it came from."
                }
            };
            UpdaterView {
                button_label: "Check for Updates".to_owned(),
                primary: false,
                enabled: false,
                action: UpdaterAction::None,
                note: Some(note.to_owned()),
                is_error: false,
            }
        }
        State::NotAvailable => match &status.error {
            Some(error) => UpdaterView {
                button_label: "Retry".to_owned(),
                primary: false,
                enabled: true,
                action: UpdaterAction::Check,
                note: Some(
                    format!("The last check failed: {error}. {checked}")
                        .trim()
                        .to_owned(),
                ),
                is_error: true,
            },
            None if status.last_checked.is_some() => UpdaterView {
                button_label: "Check for Updates".to_owned(),
                primary: false,
                enabled: true,
                action: UpdaterAction::Check,
                note: Some(
                    format!("Gravecord is up to date. {checked}")
                        .trim()
                        .to_owned(),
                ),
                is_error: false,
            },
            None => UpdaterView {
                button_label: "Check for Updates".to_owned(),
                primary: false,
                enabled: true,
                action: UpdaterAction::Check,
                note: Some("Updates are checked every hour.".to_owned()),
                is_error: false,
            },
        },
    }
}

fn heading(text: &'static str) -> AnyElement {
    div()
        .pb(px(20.))
        .text_size(px(24.))
        .line_height(px(32.))
        .font_weight(FontWeight(500.))
        .text_color(color("--text-strong"))
        .child(text)
        .into_any_element()
}

fn label(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(16.))
        .line_height(px(20.))
        .font_weight(FontWeight(500.))
        .text_color(color("--text-strong"))
        .child(text.into())
}

fn subtle(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(14.))
        .line_height(px(18.))
        .text_color(color("--text-subtle"))
        .child(text.into())
}

fn badge(text: &'static str) -> AnyElement {
    div()
        .px(px(6.))
        .h(px(18.))
        .rounded(px(4.))
        .bg(color("--background-brand"))
        .flex()
        .items_center()
        .text_size(px(11.))
        .font_weight(FontWeight(600.))
        .text_color(gpui::white())
        .child(text)
        .into_any_element()
}

/// A row: label and description on the left, the controls at the end, wrapping cleanly on narrow widths.
fn row(
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    controls: Vec<AnyElement>,
) -> AnyElement {
    let description: SharedString = description.into();
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(16.))
        .child(
            div()
                .flex_1()
                .min_w(px(180.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(label(title))
                .when(!description.is_empty(), |this| {
                    this.child(subtle(description))
                }),
        )
        .child(
            div()
                .max_w_full()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .children(controls),
        )
        .into_any_element()
}

/// Shows a file in Explorer (a folder opens; a file is selected in its folder). A capture run only logs it.
fn reveal(path: &Path, cx: &mut gpui::App) {
    if crate::storage::is_capture_run() {
        tracing::info!("report a bug: reveal (capture no-op)");
        return;
    }
    if path.is_dir() {
        cx.open_with_system(path);
    } else {
        cx.reveal_path(path);
    }
}

impl Root {
    /// Whether the Gravecord overview page is open and visible so the memory readout should refresh.
    pub(in crate::ui) fn gravecord_memory_active(&self, window_visible: bool) -> bool {
        self.settings
            .as_ref()
            .is_some_and(|open| open.page == super::Page::Gravecord)
            && self.settings_extra.subpage.is_none()
            && window_visible
    }

    /// Starts or cancels the 2-second private working set refresh task based on page and window visibility.
    pub(in crate::ui) fn sync_gravecord_memory_timer(
        &mut self,
        window_visible: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.gravecord_memory_active(window_visible) {
            self.settings_extra.memory.stop();
            return;
        }
        if self.settings_extra.memory.task.is_some() {
            return;
        }
        let sample = crate::mem_report::private_working_set();
        self.settings_extra.memory.bytes = sample;
        if sample.is_none() {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(MEMORY_REFRESH_INTERVAL)
                    .await;
                let next = crate::mem_report::private_working_set();
                let keep = this
                    .update(cx, |this, cx| {
                        if !this.gravecord_memory_active(motion::window_visible()) {
                            this.settings_extra.memory.stop();
                            return false;
                        }
                        let prev_text = this.settings_extra.memory.bytes.map(format_memory_mb);
                        let next_text = next.map(format_memory_mb);
                        this.settings_extra.memory.bytes = next;
                        if prev_text != next_text {
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        });
        self.settings_extra.memory.task = Some(task);
    }

    /// Legacy alias kept so existing `settings.rs` callers continue to compile until Wave 2 switches to `gravecord_page`.
    #[allow(dead_code)]
    pub(super) fn updates_page(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        self.gravecord_page(cx)
    }

    /// The unified Gravecord settings page: app identity + version/commit/mode badges + updater button,
    /// collapsible plain-text "What's New" notes, update channel selector + auto-update switches,
    /// live memory usage, GitHub repo link, nested Report a Bug row, and Gravecord server invite row.
    pub(super) fn gravecord_page(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let state = updater::state();
        let status = updater::status();
        let current = updater::current_version();
        let view = updater_view_for(&state, &status, UpdatePlatform::current());
        let subtitle = format!(
            "{} · {}",
            version_subtitle(
                &current,
                updater::tester_build(),
                crate::provenance::BUILD_DATE
            ),
            crate::provenance::short()
        );
        let mode_badge = if status.portable {
            "Install Type: Portable"
        } else if !status.not_installed {
            "Install Type: Windows Setup"
        } else {
            "Install Type: Development"
        };

        let app_icon = div()
            .flex_none()
            .size(px(52.))
            .rounded(px(12.))
            .bg(color("--background-brand"))
            .flex()
            .items_center()
            .justify_center()
            .child(
                svg()
                    .path("branding/gravecord/ui/rail_home.svg")
                    .size(px(34.))
                    .flex_none()
                    .text_color(gpui::white()),
            );

        let btn_kind = if view.primary {
            ButtonKind::Primary
        } else {
            ButtonKind::Secondary
        };
        let action = view.action;
        let action_btn: AnyElement = if view.enabled {
            self.settings_stop(
                div()
                    .id("gravecord-update-action-press")
                    .flex_none()
                    .rounded(px(8.))
                    .child(button(
                        "gravecord-update-action",
                        view.button_label,
                        btn_kind,
                    )),
                "gravecord-update-action",
                8.,
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| match action {
                UpdaterAction::Check => {
                    updater::request_check();
                    cx.notify();
                }
                UpdaterAction::Download => {
                    updater::start_download();
                    cx.notify();
                }
                UpdaterAction::Restart => this.update_clicked(cx),
                UpdaterAction::None => {}
            }))
            .into_any_element()
        } else {
            div()
                .id("gravecord-update-action-disabled")
                .flex_none()
                .opacity(0.5)
                .child(button(
                    "gravecord-update-action",
                    view.button_label,
                    btn_kind,
                ))
                .into_any_element()
        };

        let hero = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(16.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.))
                            .flex()
                            .items_center()
                            .gap(px(16.))
                            .child(app_icon)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .child(
                                                div()
                                                    .text_size(px(24.))
                                                    .line_height(px(30.))
                                                    .font_weight(FontWeight(600.))
                                                    .text_color(color("--text-strong"))
                                                    .child("gravecord"),
                                            )
                                            .child(badge(mode_badge))
                                            .when(updater::tester_build(), |d| {
                                                d.child(badge("TESTER"))
                                            }),
                                    )
                                    .child(subtle(subtitle)),
                            ),
                    )
                    .child(action_btn),
            )
            .when_some(view.note, |col, note| {
                col.child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(18.))
                        .text_color(color(if view.is_error {
                            "--text-feedback-critical"
                        } else {
                            "--text-subtle"
                        }))
                        .child(note),
                )
            })
            .when_some(updater::skipped_version(), |col, ver| {
                col.child(row(
                    format!("Skipped version {ver}"),
                    "Automatic prompts for this version are paused.",
                    vec![
                        self.settings_stop(
                            div()
                                .id("gravecord-clear-skip-press")
                                .flex_none()
                                .rounded(px(8.))
                                .child(button(
                                    "gravecord-clear-skip",
                                    "Un-skip",
                                    ButtonKind::Secondary,
                                )),
                            "gravecord-clear-skip",
                            8.,
                            cx,
                        )
                        .on_click(cx.listener(|_, _, _, cx| {
                            updater::clear_skipped_version();
                            updater::request_check();
                            cx.notify();
                        }))
                        .into_any_element(),
                    ],
                ))
            })
            .into_any_element();

        let mut sections = vec![hero];

        if let Some((notes_heading, bullets)) =
            updater::notes::notes_for_display(&current, &state, status.release_notes.as_ref())
        {
            let expanded = WHATS_NEW_OPEN.load(Ordering::Relaxed);
            let toggle = self
                .settings_stop(
                    div()
                        .id("gravecord-whats-new-toggle")
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_size(px(18.))
                        .line_height(px(24.))
                        .font_weight(FontWeight(600.))
                        .text_color(color("--text-strong"))
                        .child(if expanded { "▾" } else { "▸" })
                        .child(notes_heading),
                    "gravecord-whats-new-toggle",
                    4.,
                    cx,
                )
                .on_click(cx.listener(|_, _, _, cx| {
                    WHATS_NEW_OPEN
                        .store(!WHATS_NEW_OPEN.load(Ordering::Relaxed), Ordering::Relaxed);
                    cx.notify();
                }));

            let all_releases = self
                .settings_stop(
                    div()
                        .id("gravecord-all-releases")
                        .flex_none()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_size(px(14.))
                        .line_height(px(18.))
                        .font_weight(FontWeight(500.))
                        .text_color(color("--text-link"))
                        .when(self.underline_links(), |link| link.underline())
                        .hover(|s| s.underline()),
                    "gravecord-all-releases",
                    4.,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.settings_open_url(&releases_url(), cx);
                }))
                .child("All releases");

            sections.push(divider());
            sections.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_baseline()
                            .justify_between()
                            .gap(px(12.))
                            .child(toggle)
                            .child(all_releases),
                    )
                    .when(expanded, |col| {
                        col.child(div().flex().flex_col().gap(px(8.)).children(
                            bullets.into_iter().map(|item| {
                                div()
                                    .flex()
                                    .items_start()
                                    .gap(px(10.))
                                    .pl(px(4.))
                                    .child(
                                        div()
                                            .mt(px(7.))
                                            .size(px(5.))
                                            .rounded_full()
                                            .flex_none()
                                            .bg(color("--text-subtle")),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .text_size(px(14.))
                                            .line_height(px(20.))
                                            .text_color(color("--text-default"))
                                            .child(SharedString::from(item)),
                                    )
                            }),
                        ))
                    })
                    .into_any_element(),
            );
        }

        let current_channel = updater::channel();
        let segment =
            |id: &'static str, choice: Channel, name: &'static str, cx: &mut Context<Self>| {
                let active = current_channel == choice;
                self.settings_stop(
                    div()
                        .id(id)
                        .h(px(32.))
                        .px(px(14.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(if active {
                            color("--border-subtle")
                        } else {
                            gpui::rgba(0)
                        })
                        .when(active, |s| s.bg(color("--background-surface-highest")))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_size(px(14.))
                        .line_height(px(18.))
                        .font_weight(FontWeight(500.))
                        .text_color(color(if active {
                            "--text-strong"
                        } else {
                            "--text-subtle"
                        }))
                        .when(!active, |s| {
                            s.hover(|h| h.text_color(color("--text-strong")))
                        }),
                    id,
                    6.,
                    cx,
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    if updater::channel() != choice {
                        updater::set_channel(choice);
                    }
                    cx.notify();
                }))
                .child(name)
                .into_any_element()
            };

        let channel_control = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.))
            .p(px(3.))
            .rounded(px(8.))
            .border_1()
            .border_color(color("--border-subtle"))
            .bg(crate::ui::settings::client_theme::solid(
                "--background-base-lowest",
            ))
            .child(segment(
                "gravecord-channel-stable",
                Channel::Stable,
                "Stable",
                cx,
            ))
            .child(segment(
                "gravecord-channel-nightly",
                Channel::Nightly,
                "Nightly",
                cx,
            ))
            .into_any_element();

        let channel_source = if status.portable {
            "Nightly gets fixes first. Portable updates preserve settings and caches."
        } else {
            "Nightly gets fixes first, and new bugs too."
        };
        let channel_row = row("Update channel", channel_source, vec![channel_control]);

        let auto_check_row = row(
            "Auto-check on startup",
            "Automatically check GitHub Releases when Gravecord launches.",
            vec![
                super::render::plain_switch(
                    "gravecord-auto-check".into(),
                    updater::auto_check(),
                    |_, on| updater::set_auto_check(on),
                    cx,
                )
                .into_any_element(),
            ],
        );

        let auto_download_row = row(
            "Auto-download in background",
            "Download and verify updates automatically before prompting to restart.",
            vec![
                super::render::plain_switch(
                    "gravecord-auto-download".into(),
                    updater::auto_download(),
                    |_, on| updater::set_auto_download(on),
                    cx,
                )
                .into_any_element(),
            ],
        );

        let memory_row = self.settings_extra.memory.bytes.map(|bytes| {
            row(
                "Memory in use",
                "What gravecord is using right now.",
                vec![
                    div()
                        .flex_none()
                        .text_size(px(16.))
                        .line_height(px(20.))
                        .font_weight(FontWeight(500.))
                        .text_color(color("--text-strong"))
                        .child(format_memory_mb(bytes))
                        .into_any_element(),
                ],
            )
        });

        let repo_row = row(
            "GitHub Repository",
            updater::repository(),
            vec![
                self.settings_stop(
                    div()
                        .id("gravecord-open-repo-press")
                        .flex_none()
                        .rounded(px(8.))
                        .child(button(
                            "gravecord-open-repo",
                            "Open GitHub",
                            ButtonKind::Secondary,
                        )),
                    "gravecord-open-repo",
                    8.,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.settings_open_url(updater::repository(), cx);
                }))
                .into_any_element(),
            ],
        );

        sections.push(divider());
        sections.push(
            div()
                .flex()
                .flex_col()
                .gap(px(20.))
                .p(px(14.))
                .rounded(px(12.))
                .border_1()
                .border_color(color("--border-subtle"))
                .bg(color("--background-surface-high"))
                .child(channel_row)
                .child(auto_check_row)
                .child(auto_download_row)
                .children(memory_row)
                .child(repo_row)
                .into_any_element(),
        );

        let report_row = self
            .settings_stop(
                div()
                    .id("gravecord-report-bug")
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .min_h(px(48.))
                    .mx(px(-12.))
                    .p(px(12.))
                    .rounded(px(16.))
                    .cursor_pointer()
                    .hover(|style| style.bg(color("--interactive-background-hover"))),
                "gravecord-report-bug",
                16.,
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.settings_subpage_open(super::actions::Subpage::ReportBug, cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(label("Report a bug"))
                    .child(subtle("Save everything needed in one file and send it.")),
            )
            .child(mask_icon(
                "settings_chevron",
                24.,
                "--interactive-text-default",
            ))
            .into_any_element();

        let server_btn = self
            .settings_stop(
                div()
                    .id("gravecord-server-open-press")
                    .flex_none()
                    .rounded(px(8.))
                    .child(button(
                        "gravecord-server-open",
                        "Open",
                        ButtonKind::Secondary,
                    )),
                "gravecord-server-open",
                8.,
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.open_invite_link(GRAVECORD_INVITE_CODE, cx);
            }))
            .into_any_element();

        let server_row = row(
            "Gravecord server",
            "Nightly posts, help and suggestions.",
            vec![server_btn],
        );

        let backup_busy = self.settings_extra.backup_busy;
        let export_backup_btn: AnyElement = self
            .settings_stop(
                div()
                    .id("gravecord-backup-export-press")
                    .flex_none()
                    .rounded(px(8.))
                    .when(backup_busy, |d| d.opacity(0.5))
                    .child(button(
                        "gravecord-backup-export",
                        "Export Backup (.gcbak)",
                        ButtonKind::Secondary,
                    )),
                "gravecord-backup-export",
                8.,
                cx,
            )
            .when(!backup_busy, |d| {
                d.on_click(cx.listener(|this, _, _, cx| {
                    this.start_export_full_backup(cx);
                }))
            })
            .into_any_element();

        let restore_backup_btn: AnyElement = self
            .settings_stop(
                div()
                    .id("gravecord-backup-restore-press")
                    .flex_none()
                    .rounded(px(8.))
                    .when(backup_busy, |d| d.opacity(0.5))
                    .child(button(
                        "gravecord-backup-restore",
                        "Restore Backup (.gcbak)",
                        ButtonKind::Secondary,
                    )),
                "gravecord-backup-restore",
                8.,
                cx,
            )
            .when(!backup_busy, |d| {
                d.on_click(cx.listener(|this, _, _, cx| {
                    this.start_restore_full_backup(cx);
                }))
            })
            .into_any_element();

        let backup_card = div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .p(px(14.))
            .rounded(px(12.))
            .border_1()
            .border_color(color("--border-subtle"))
            .bg(color("--background-surface-high"))
            .child(row(
                "Backup & Restore",
                "Export or restore settings, Outfits, private soundboard, and banners (.gcbak). Accounts and tokens are never included for safety.",
                vec![export_backup_btn, restore_backup_btn],
            ))
            .when_some(self.settings_extra.backup_restore_ready.clone(), |card, msg| {
                card.child(row(
                    "Backup restored",
                    msg,
                    vec![
                        self.settings_stop(
                            div()
                                .id("gravecord-backup-restart-press")
                                .flex_none()
                                .rounded(px(8.))
                                .child(button(
                                    "gravecord-backup-restart",
                                    "Restart Now",
                                    ButtonKind::Primary,
                                )),
                            "gravecord-backup-restart",
                            8.,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            match crate::relaunch::start_successor() {
                                Ok(()) => cx.quit(),
                                Err(err) => {
                                    this.show_toast(
                                        format!("Could not restart automatically: {err}"),
                                        super::super::saved::ToastIcon::Clock,
                                        cx,
                                    );
                                }
                            }
                        }))
                        .into_any_element(),
                    ],
                ))
            })
            .into_any_element();

        sections.push(divider());
        sections.push(backup_card);
        sections.push(divider());
        sections.push(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(report_row)
                .child(server_row)
                .into_any_element(),
        );

        sections
    }

    pub(in crate::ui) fn start_export_full_backup(&mut self, cx: &mut Context<Self>) {
        if self.settings_extra.backup_busy {
            return;
        }
        let Some(data_dir) = crate::storage::data_dir() else {
            self.show_toast(
                "Could not locate Gravecord data folder.",
                super::super::saved::ToastIcon::Clock,
                cx,
            );
            return;
        };
        crate::storage::flush();
        let date = chrono::Local::now().format("%Y-%m-%d").to_string();
        let suggested = format!("gravecord-backup-{date}.gcbak");
        let default_dir = crate::storage::home_dir().unwrap_or_else(std::env::temp_dir);
        let rx = crate::ui::native_dialog::save_path_with(
            &default_dir,
            Some(&suggested),
            vec![("Gravecord Backup".to_owned(), "gcbak".to_owned())],
            cx,
        );
        self.settings_extra.backup_busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let picked = rx.await.ok().and_then(Result::ok).flatten();
            let Some(dest_path) = picked else {
                let _ = this.update(cx, |root, cx| {
                    root.settings_extra.backup_busy = false;
                    cx.notify();
                });
                return;
            };
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _permit = crate::hardware::acquire_bg_worker(2);
                    crate::hardware::lower_current_thread_priority();
                    crate::backup_archive::export_backup_archive(&data_dir, &dest_path)
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                root.settings_extra.backup_busy = false;
                match res {
                    Ok(report) => {
                        let mb = report.bytes as f64 / (1024.0 * 1024.0);
                        root.show_toast(
                            format!(
                                "Backup exported ({} files, {:.1} MB, {} sensitive keys stripped).",
                                report.media_files, mb, report.stripped_keys
                            ),
                            super::super::saved::ToastIcon::Bookmark,
                            cx,
                        );
                    }
                    Err(err) => {
                        root.show_toast(
                            format!("Backup export failed: {err}"),
                            super::super::saved::ToastIcon::Clock,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A button of the Report a Bug page.
    fn bug_report_button(
        &self,
        key: &'static str,
        text: &'static str,
        kind: ButtonKind,
        press: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.settings_stop(
            div().id(key).flex_none().rounded(px(8.)).child(button(
                SharedString::from(format!("{key}-button")),
                text,
                kind,
            )),
            key,
            8.,
            cx,
        )
        .on_click(cx.listener(move |this, _, _, cx| press(this, cx)))
        .into_any_element()
    }

    /// Saves the report file off the interface thread.
    fn save_report(&mut self, cx: &mut Context<Self>) {
        if self.settings_extra.report == Report::Saving {
            return;
        }
        self.settings_extra.report = Report::Saving;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async { crate::bug_report::save() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.settings_extra.report = match saved {
                    Ok(saved) => Report::Saved(saved),
                    Err(why) => {
                        tracing::warn!("the report could not be saved: {why}");
                        Report::Failed(why)
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::ui) fn start_restore_full_backup(&mut self, cx: &mut Context<Self>) {
        if self.settings_extra.backup_busy {
            return;
        }
        let Some(data_dir) = crate::storage::data_dir() else {
            self.show_toast(
                "Could not locate Gravecord data folder.",
                super::super::saved::ToastIcon::Clock,
                cx,
            );
            return;
        };
        const BACKUP_FILTERS: &[crate::ui::native_dialog::FileFilter] =
            &[crate::ui::native_dialog::FileFilter {
                name: "Gravecord Backup",
                spec: "*.gcbak",
            }];
        let rx = crate::ui::native_dialog::open_paths(
            gpui::PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("Restore Gravecord Backup (.gcbak)".into()),
            },
            BACKUP_FILTERS,
            cx,
        );
        self.settings_extra.backup_busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let picked = rx
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|v| v.into_iter().next());
            let Some(archive_path) = picked else {
                let _ = this.update(cx, |root, cx| {
                    root.settings_extra.backup_busy = false;
                    cx.notify();
                });
                return;
            };
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _permit = crate::hardware::acquire_bg_worker(2);
                    crate::hardware::lower_current_thread_priority();
                    crate::backup_archive::restore_backup_archive(&archive_path, &data_dir)
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                root.settings_extra.backup_busy = false;
                match res {
                    Ok(report) => {
                        let summary = format!(
                            "Restored {} setting(s) and {} file(s). Restart to apply.",
                            report.restored_keys, report.restored_files
                        );
                        root.settings_extra.backup_restore_ready = Some(summary.clone());
                        root.show_toast(summary, super::super::saved::ToastIcon::Bookmark, cx);
                    }
                    Err(err) => {
                        root.show_toast(
                            format!("Backup restore failed: {err}"),
                            super::super::saved::ToastIcon::Clock,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The #help forum of the Gravecord server, or the invite for someone who is not in it.
    fn open_help(&mut self, cx: &mut Context<Self>) {
        let (guild, channel) = HELP;
        if self.stores.guilds.iter().any(|known| known.id == guild) {
            self.close_settings(cx);
            self.select(guild, Some(channel));
            cx.notify();
        } else {
            self.open_invite_link(GRAVECORD_INVITE_CODE, cx);
        }
    }

    pub(super) fn report_bug_page(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use ButtonKind::{Primary, Secondary};
        let logging = crate::logging::tester_folder().is_some();
        let report = &self.settings_extra.report;
        let mut buttons = Vec::new();
        match report {
            Report::None if !logging => {
                buttons.push(self.bug_report_button(
                    "report-keep",
                    "Keep a Log",
                    Primary,
                    |_, cx| {
                        set_keep_log(true);
                        cx.notify();
                    },
                    cx,
                ));
                buttons.push(self.bug_report_button(
                    "report-save",
                    "Save Anyway",
                    Secondary,
                    Self::save_report,
                    cx,
                ));
            }
            Report::None => {
                buttons.push(self.bug_report_button(
                    "report-save",
                    "Save Report",
                    Primary,
                    Self::save_report,
                    cx,
                ));
            }
            Report::Saving => buttons.push(
                div()
                    .opacity(0.5)
                    .child(button("report-saving", "Save Report", Primary))
                    .into_any_element(),
            ),
            Report::Saved(saved) => {
                let path = saved.path.clone();
                buttons.push(self.bug_report_button(
                    "report-show",
                    "Show in Folder",
                    Primary,
                    move |_, cx| reveal(&path, cx),
                    cx,
                ));
                buttons.push(self.bug_report_button(
                    "report-save",
                    "Save a New One",
                    Secondary,
                    Self::save_report,
                    cx,
                ));
            }
            Report::Failed(_) => {
                buttons.push(self.bug_report_button(
                    "report-save",
                    "Try Again",
                    Primary,
                    Self::save_report,
                    cx,
                ));
            }
        }
        let card = div()
            .p(px(16.))
            .rounded(px(8.))
            .bg(color("--background-mod-subtle"))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(label(match report {
                Report::Saved(_) => "Report saved",
                _ => "Report file",
            }))
            .child(subtle(report.text(logging)))
            .child(div().flex().flex_wrap().gap(px(8.)).pt(px(4.)).children(buttons))
            .child(
                subtle(
                    "There is no password, token or message in it. It can name accounts, channels and folders of \
                     your PC.",
                )
                .text_size(px(12.))
                .line_height(px(16.)),
            )
            .into_any_element();
        let help = row(
            "Post it in #help",
            "On the Gravecord server. Say what you did and what happened; a screenshot or video helps too.",
            vec![self.bug_report_button(
                "report-open-help",
                "Open #help",
                Secondary,
                Self::open_help,
                cx,
            )],
        );
        let issues = row(
            "Or open an issue on GitHub",
            "Everyone can read it there. A free account is enough.",
            vec![self.bug_report_button(
                "report-open-issues",
                "Open GitHub",
                Secondary,
                |_, cx| {
                    if crate::storage::is_capture_run() {
                        tracing::info!("report a bug: issues (capture no-op)");
                    } else {
                        cx.open_url(&issues_url());
                    }
                },
                cx,
            )],
        );
        let keep = (!updater::tester_build()).then(|| {
            let switch = self.settings_stop(
                super::render::plain_switch(
                    "report-keep-log".into(),
                    logging,
                    |_, on| set_keep_log(on),
                    cx,
                ),
                "report-keep-log",
                16.,
                cx,
            );
            row(
                "Keep a log",
                "Stays on this PC until you send a report. Nightly versions always keep one.",
                vec![switch.into_any_element()],
            )
        });
        let folder = logging.then(|| {
            self.bug_report_button(
                "report-open-logs",
                "Open Log Folder",
                Secondary,
                |_, cx| {
                    if let Some(folder) = crate::logging::tester_folder() {
                        reveal(&folder, cx);
                    }
                },
                cx,
            )
        });
        let copy = self.bug_report_button(
            "report-copy-version",
            "Copy",
            Secondary,
            |this, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(crate::bug_report::build()));
                this.put_app_toast("Copied!".to_owned(), true, cx);
            },
            cx,
        );
        // The whole version and commit: a report has to say which build it is about.
        let version = row(
            "Version",
            crate::bug_report::build(),
            folder.into_iter().chain([copy]).collect(),
        );
        vec![
            heading("Report a Bug"),
            card,
            div()
                .flex()
                .flex_col()
                .gap(px(24.))
                .pt(px(24.))
                .child(help)
                .child(issues)
                .into_any_element(),
            divider(),
            div()
                .flex()
                .flex_col()
                .gap(px(24.))
                .children(keep)
                .child(version)
                .into_any_element(),
        ]
    }
}

fn set_keep_log(on: bool) {
    crate::storage::set("logging.keep", serde_json::json!(on));
    if on {
        if crate::logging::tester_folder().is_none()
            && !crate::storage::is_capture_run()
            && let Some(dir) = crate::storage::data_dir()
        {
            crate::logging::start_tester_file(&dir.join("logs"));
        }
    } else {
        crate::logging::stop_tester_file();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_subtitle_formats_nightly_and_stable_dates() {
        let nightly = Version::parse("0.6.0-nightly.202612161400").unwrap();
        assert_eq!(
            version_subtitle(&nightly, true, "2026-12-10"),
            "0.6.0 nightly, 16 December"
        );
        let stable = Version::parse("0.6.2").unwrap();
        assert_eq!(
            version_subtitle(&stable, false, "2026-12-16"),
            "0.6.2 stable, 16 December"
        );
        assert_eq!(version_subtitle(&stable, false, ""), "0.6.2 stable");
    }

    #[test]
    fn updater_view_covers_every_state_and_platform() {
        let available = updater_view_for(
            &State::Available {
                version: "0.7.0".to_owned(),
            },
            &updater::Status {
                available_size: Some(12_500_000),
                ..Default::default()
            },
            UpdatePlatform::Windows,
        );
        assert_eq!(available.button_label, "Download & Update");
        assert!(available.primary && available.enabled);
        assert_eq!(available.action, UpdaterAction::Download);
        assert!(available.note.unwrap().contains("12.5 MB"));

        let idle = updater_view_for(
            &State::NotAvailable,
            &updater::Status::default(),
            UpdatePlatform::Windows,
        );
        assert_eq!(idle.button_label, "Check for Updates");
        assert!(idle.enabled && !idle.primary);
        assert_eq!(idle.action, UpdaterAction::Check);

        let checking = updater_view_for(
            &State::NotAvailable,
            &updater::Status {
                checking: true,
                ..Default::default()
            },
            UpdatePlatform::Windows,
        );
        assert_eq!(checking.button_label, "Checking...");
        assert!(!checking.enabled);

        let downloading = updater_view_for(
            &State::Downloading {
                version: "0.7.0".to_owned(),
            },
            &updater::Status {
                progress: Some((4_200_000, 10_000_000)),
                ..Default::default()
            },
            UpdatePlatform::Windows,
        );
        assert_eq!(downloading.button_label, "Downloading 42%");
        assert!(!downloading.enabled);
        assert!(downloading.note.unwrap().contains("42%"));

        let ready = updater_view_for(
            &State::Ready {
                version: "0.7.0".to_owned(),
            },
            &updater::Status::default(),
            UpdatePlatform::Windows,
        );
        assert_eq!(ready.button_label, "Restart to Update");
        assert!(ready.primary && ready.enabled);
        assert_eq!(ready.action, UpdaterAction::Restart);

        let failed = updater_view_for(
            &State::NotAvailable,
            &updater::Status {
                error: Some("network error".to_owned()),
                ..Default::default()
            },
            UpdatePlatform::Windows,
        );
        assert_eq!(failed.button_label, "Retry");
        assert!(failed.enabled && failed.is_error);
        assert_eq!(failed.action, UpdaterAction::Check);

        let linux_pkg = updater_view_for(
            &State::NotAvailable,
            &updater::Status {
                not_installed: true,
                ..Default::default()
            },
            UpdatePlatform::Linux,
        );
        assert!(!linux_pkg.enabled);
        assert!(linux_pkg.note.unwrap().contains("AppImage"));

        let win_dev = updater_view_for(
            &State::NotAvailable,
            &updater::Status {
                not_installed: true,
                ..Default::default()
            },
            UpdatePlatform::Windows,
        );
        assert!(!win_dev.enabled);
        assert!(win_dev.note.unwrap().contains("portable folder"));

        let no_updater = updater_view_for(
            &State::NotAvailable,
            &updater::Status {
                not_installed: true,
                ..Default::default()
            },
            UpdatePlatform::Unsupported,
        );
        assert!(!no_updater.enabled);
        assert!(no_updater.note.unwrap().contains("does not update itself"));
    }

    #[test]
    fn a_report_says_where_it_is_and_what_is_missing() {
        let saved = Report::Saved(crate::bug_report::Saved {
            path: Path::new("home")
                .join("Downloads")
                .join("gravecord-report-1.zip"),
            bytes: 1_240_000,
        });
        assert_eq!(
            saved.text(true),
            "gravecord-report-1.zip (1.2 MB) is in Downloads. Attach it to your post."
        );
        assert_ne!(Report::None.text(true), Report::None.text(false));
        assert_eq!(
            (size_text(400), size_text(99_001)),
            ("1 KB".into(), "100 KB".into())
        );
        // A new visit starts over, but a report on its way to the disk is still told about.
        let mut report = saved;
        report.reopened();
        assert_eq!(report, Report::None);
        report = Report::Saving;
        report.reopened();
        assert_eq!(report, Report::Saving);
    }

    #[test]
    fn memory_formatting_uses_rounded_mb() {
        assert_eq!(format_memory_mb(214 * (1 << 20)), "214 MB");
        assert_eq!(format_memory_mb(214 * (1 << 20) + 600_000), "215 MB");
    }
}
