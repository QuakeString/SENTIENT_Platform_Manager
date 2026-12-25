// Copyright © 2016-2026 The SENTIENT Authors

//! Status: what is installed and whether each service is running, with
//! Start, Stop and Restart for SENTIENT and for each service. Refreshes
//! every few seconds while the screen is open. With nothing installed by the
//! Platform Manager, it lists the SENTIENT already running here (installed
//! some other way) and offers to manage it (crate::adopt).

use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme, Disableable as _, h_flex, v_flex,
    button::ButtonVariants as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::adopt::Candidate;
use crate::installation::{InstallationRecord, Snapshot, flavor_label};
use crate::jobs::{Job, JobState};
use crate::manager::migration::RecordChanged;
use crate::ui::{self, Tone};

const REFRESH: Duration = Duration::from_secs(5);
/// How often the database details are read again by themselves.
const DB_REFRESH: Duration = Duration::from_secs(5 * 60);

pub struct StatusPage {
    record: Option<InstallationRecord>,
    snapshot: Option<Snapshot>,
    /// SENTIENT found running here when nothing is managed yet; None while
    /// looking.
    found: Option<Vec<Candidate>>,
    /// Where that search looked (crate::adopt::Search), for "none found".
    looked: Vec<String>,
    adopt_job: Entity<Job>,
    /// SENTIENT's or one service's start, stop or restart.
    job: Entity<Job>,
    /// The service whose own action runs now.
    svc_busy: Option<String>,
    /// SENTIENT's start, stop or restart while it runs (the pill says so).
    stack_action: Option<&'static str>,
    /// That action came from the tray (its result is also a desktop
    /// notification).
    from_tray: bool,
    /// SENTIENT's version as shown ("4.4.0.2 (image tag latest)").
    shown_version: Option<String>,
    /// The gateways on this computer (None while looking).
    gateway: Option<crate::gateways::List>,
    updates: Entity<crate::updates::UpdateState>,
    /// The databases' details (crate::dbstatus): None until first read.
    db: Option<crate::dbstatus::DbStatus>,
    db_reading: bool,
    db_read_at: Option<String>,
    last_backup: Option<crate::dbstatus::LastBackup>,
    _poll: Option<Task<()>>,
    _tasks: Vec<Task<()>>,
    _observe: Subscription,
    _job_observe: Subscription,
    _updates_observe: Subscription,
}

/// What this computer's Status read, kept when the window closes while
/// the Platform Manager keeps running (the tray): a window opened again
/// draws it at once and reads it again behind it. Memory only; a new start
/// shows the loading skeleton until the first reading.
struct Kept {
    /// The installation it was read for (an installation changed since,
    /// set up or migrated, is read afresh).
    record: String,
    snapshot: Option<Snapshot>,
    shown_version: Option<String>,
    gateway: Option<crate::gateways::List>,
    db: Option<crate::dbstatus::DbStatus>,
    db_read_at: Option<String>,
    found: Option<Vec<Candidate>>,
    looked: Vec<String>,
}

static KEPT: std::sync::Mutex<Option<Kept>> = std::sync::Mutex::new(None);

fn record_key(record: Option<&InstallationRecord>) -> String {
    serde_json::to_string(&record).unwrap_or_default()
}

/// What Status draws first for `record`: what this run read before (a
/// window opened again), or None on a cold start, the loading skeleton.
fn take_kept(kept: &mut Option<Kept>, record: Option<&InstallationRecord>) -> Option<Kept> {
    kept.take().filter(|k| k.record == record_key(record))
}

/// The window closed (the app runs on): what Status read stays for the
/// next window ([`Kept`]).
impl Drop for StatusPage {
    fn drop(&mut self) {
        if self.snapshot.is_none() && self.found.is_none() {
            return;
        }
        let k = Kept {
            record: record_key(self.record.as_ref()),
            snapshot: self.snapshot.take(),
            shown_version: self.shown_version.take(),
            gateway: self.gateway.take(),
            db: self.db.take(),
            db_read_at: self.db_read_at.take(),
            found: self.found.take(),
            looked: std::mem::take(&mut self.looked),
        };
        *KEPT.lock().unwrap_or_else(|e| e.into_inner()) = Some(k);
    }
}

impl EventEmitter<RecordChanged> for StatusPage {}

/// The gateway card's button: show the Gateway screen.
pub struct OpenGateway;
impl EventEmitter<OpenGateway> for StatusPage {}

/// "Apply…" on the line about changes waiting for this installation.
pub struct OpenUpdate;
impl EventEmitter<OpenUpdate> for StatusPage {}

/// What the update channel says about the SENTIENT a Status card shows.
pub(crate) enum VersionNote {
    /// Not read yet, or the release list could not be read: nothing shown.
    Unknown,
    UpToDate,
    /// A newer version: a pill that opens Update.
    Newer(String),
}

/// Status's "SENTIENT version" row: the version, then "Up to date" or a
/// "<v> available" pill that opens the Update screen. Shared by this
/// computer's Status and a server's.
pub(crate) fn version_row(theme: &gpui_kit::component::Theme, id: &'static str, version: String, note: VersionNote, open_update: impl Fn(&mut Window, &mut App) + 'static) -> Div {
    h_flex()
        .flex_wrap()
        .gap_x_3()
        .gap_y_1()
        .items_center()
        .child(ui::card_fact(theme, t!("SENTIENT version"), version).flex_1().min_w(px(200.)))
        // As high before the check answers as with its pill after.
        .child(ui::pill_room(theme))
        .map(|r| match note {
            VersionNote::Unknown => r,
            VersionNote::UpToDate => r.child(ui::pill(theme, Tone::Good, t!("Up to date"))),
            VersionNote::Newer(v) => r.child(
                div()
                    .id(id)
                    .cursor_pointer()
                    .child(
                        h_flex()
                            .px_2p5()
                            .py_0p5()
                            .rounded_full()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .bg(theme.primary.opacity(0.14))
                            .text_color(theme.primary)
                            .child(t!("{version} available \u{203a}", version = v)),
                    )
                    .on_click(move |_, window, cx| open_update(window, cx)),
            ),
        })
}

/// A button that leads to another screen.
#[derive(Clone, Copy)]
pub enum Go {
    Backup,
    Settings,
    Migration,
}
impl EventEmitter<Go> for StatusPage {}

/// "Disk C:" on Windows, "The database's disk" elsewhere.
fn disk_name(record: &InstallationRecord) -> String {
    let p = record.pg_dir.display().to_string();
    match p.chars().next() {
        Some(c) if cfg!(windows) && p.chars().nth(1) == Some(':') => t!("Disk {letter}:", letter = c.to_ascii_uppercase()),
        _ => t!("The database's disk").into(),
    }
}

/// A narrow label / value row for the two database columns.
fn small_fact(theme: &gpui_kit::component::Theme, label: &'static str, value: impl Into<SharedString>) -> Div {
    h_flex()
        .gap_2()
        .text_sm()
        .child(div().w_32().flex_shrink_0().text_color(theme.muted_foreground).child(label))
        .child(div().flex_1().min_w_0().child(value.into()))
}

/// The history's period: a start before 2000 (a reading stored with time 0,
/// 1970, when a device sent no time) is not shown as the date; the (i) says
/// such readings exist.
fn period_fact(theme: &gpui_kit::component::Theme, key: &'static str, first: i64, last: i64) -> Div {
    if first >= crate::dbstatus::VALID_FROM_MS {
        return small_fact(theme, t!("Period"), t!("{first} to {last}", first = crate::dbstatus::day_label(first), last = crate::dbstatus::day_label(last)));
    }
    small_fact(theme, t!("Period"), t!("up to {last}", last = crate::dbstatus::day_label(last))).child(ui::info(
        SharedString::from(format!("period-{key}")),
        t!("Some readings carry a time before 2000, most likely 1970: a device sent its data without a time. They are kept, but the period's start is not shown from them.").into(),
    ))
}

/// "Audit log  who did what  [bar]  255 MB"
fn table_row(theme: &gpui_kit::component::Theme, name: String, hint: String, fraction: f32, size: String) -> Div {
    h_flex()
        .gap_2()
        .items_center()
        .text_sm()
        .child(
            // The name and its description stay inside their column: the
            // description is cut short, never drawn over the bar.
            h_flex()
                .w(px(270.))
                .min_w(px(120.))
                .flex_shrink(1.)
                .overflow_hidden()
                .whitespace_nowrap()
                .gap_1p5()
                .items_baseline()
                .child(div().flex_shrink_0().child(name))
                .when(!hint.is_empty(), |r| r.child(div().min_w_0().overflow_hidden().text_ellipsis().text_size(px(13.)).text_color(theme.muted_foreground).child(hint))),
        )
        .child(
            div().flex_1().min_w(px(40.)).child(ui::segment_bar(theme.secondary, 6., &[(theme.primary, fraction.clamp(0.02, 1.0))])),
        )
        .child(div().w(px(64.)).flex_shrink_0().text_right().child(size))
}

impl StatusPage {
    /// What the update channel says about this computer's SENTIENT.
    fn version_note(&self, cx: &App) -> VersionNote {
        match self.updates.read(cx).found.as_ref().map(|f| &f.sentient) {
            Some(Ok(Some(o))) => VersionNote::Newer(o.version.clone()),
            Some(Ok(None)) => VersionNote::UpToDate,
            _ => VersionNote::Unknown,
        }
    }

    pub fn new(record: Option<InstallationRecord>, updates: Entity<crate::updates::UpdateState>, cx: &mut Context<Self>) -> Self {
        let poll = record.as_ref().map(|record| {
            let platform = record.platform();
            let rec = record.clone();
            cx.spawn(async move |this, cx| {
                loop {
                    // Hidden (another page, or a server open): no reading.
                    super::until_shown(super::Page::Status, cx).await;
                    let platform = platform.clone();
                    let rec = rec.clone();
                    let (snapshot, version) = cx
                        .background_executor()
                        .spawn(async move { sentient_installer_core::distro::idle::reading(|| (platform.snapshot(), crate::headless::shown_version(&rec))) })
                        .await;
                    let alive = this
                        .update(cx, |page, cx| {
                            page.snapshot = Some(snapshot);
                            page.shown_version = Some(version);
                            cx.notify();
                        })
                        .is_ok();
                    if !alive {
                        break;
                    }
                    cx.background_executor().timer(REFRESH).await;
                }
            })
        });
        let adopt_job = cx.new(|_| Job::new());
        let _observe = cx.observe(&adopt_job, |page: &mut Self, job, cx| {
            if matches!(job.read(cx).state(), JobState::Done(_)) {
                cx.emit(RecordChanged);
            }
            if matches!(job.read(cx).state(), JobState::Failed(_)) {
                page.look_for_existing(cx);
            }
            cx.notify();
        });
        let job = cx.new(|_| Job::new());
        // The "available" pill beside the version follows the update check.
        let _updates_observe = cx.observe(&updates, |_, _, cx| cx.notify());
        updates.update(cx, |u, cx| {
            if u.stale() {
                u.check(cx);
            }
        });
        let _job_observe = cx.observe(&job, |page: &mut Self, job, cx| {
            // An action ended: read the services again at once.
            if !job.read(cx).is_running() && matches!(job.read(cx).state(), JobState::Done(_) | JobState::Failed(_)) {
                // A stop or restart that kept a shared PostgreSQL running
                // says so in the bell, and from the tray as a notification.
                if let (Some(_), JobState::Done(m)) = (page.stack_action, job.read(cx).state()) {
                    if let Some(note) = sentient_installer_core::stack_order::kept_postgres_note(m) {
                        let state = m[..m.len() - note.len()].trim().trim_end_matches('.').to_string();
                        let note = note.to_string();
                        if page.from_tray {
                            crate::bg_app::desktop_notification(&t!("This computer: {state}", state = state), &note);
                        }
                        crate::manager::strip::push_condition(None, false, t!("PostgreSQL stays running").into(), note, cx);
                    }
                }
                page.svc_busy = None;
                page.stack_action = None;
                page.from_tray = false;
                page.refresh(cx);
            }
            cx.notify();
        });
        let gateway_poll = cx.spawn(async move |this, cx| loop {
            super::until_shown(super::Page::Status, cx).await;
            let status = cx.background_executor().spawn(async { crate::manager::gateway::local_brief() }).await;
            if this.update(cx, |p, cx| { p.gateway = Some(status); cx.notify(); }).is_err() {
                break;
            }
            cx.background_executor().timer(REFRESH).await;
        });
        let mut page = Self {
            record,
            snapshot: None,
            found: None,
            looked: Vec::new(),
            adopt_job,
            job,
            svc_busy: None,
            stack_action: None,
            from_tray: false,
            shown_version: None,
            gateway: None,
            updates,
            db: None,
            db_reading: false,
            db_read_at: None,
            last_backup: crate::dbstatus::last_backup(),
            _poll: poll,
            _tasks: vec![gateway_poll],
            _observe,
            _job_observe,
            _updates_observe,
        };
        // A window opened again: what this run read before shows at once
        // (the polls read it again behind it).
        if let Some(k) = take_kept(&mut KEPT.lock().unwrap_or_else(|e| e.into_inner()), page.record.as_ref()) {
            page.snapshot = k.snapshot;
            page.shown_version = k.shown_version;
            page.gateway = k.gateway;
            page.db = k.db;
            page.db_read_at = k.db_read_at;
            page.found = k.found;
            page.looked = k.looked;
        }
        if page.record.is_none() {
            page.search_existing(cx);
        }
        // The databases are read now and every few minutes, not every few
        // seconds: their sizes change slowly. Where reading asks for the
        // administrator password (native Linux) only when asked.
        // Screens: a canned reading needs no password.
        let canned = cfg!(debug_assertions) && std::env::var_os("SPM_DEBUG_DBSTATUS").is_some();
        if page.record.as_ref().is_some_and(|r| canned || !crate::dbstatus::needs_admin(r)) {
            let db_poll = cx.spawn(async move |this, cx| loop {
                if this.update(cx, |p, cx| p.read_db(cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(DB_REFRESH).await;
            });
            page._tasks.push(db_poll);
        }
        page
    }

    /// Switch timing (SPM_DEBUG_SWITCH): the page shows what it read.
    pub(crate) fn has_data(&self) -> bool {
        self.snapshot.is_some() || (self.record.is_none() && self.found.is_some())
    }

    /// Read the services now (after an action, or shown again), apart from
    /// the poll.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(record) = self.record.clone() else { return };
        let task = cx.spawn(async move |this, cx| {
            let snapshot = cx.background_executor().spawn(async move { sentient_installer_core::distro::idle::reading(|| record.platform().snapshot()) }).await;
            this.update(cx, |page, cx| {
                page.snapshot = Some(snapshot);
                cx.notify();
            })
            .ok();
        });
        self._tasks.push(task);
    }

    /// Start, stop or restart SENTIENT with its databases, in order.
    /// `stop_shared_pg`: the Stop dialog's "Stop it anyway".
    pub(crate) fn run(&mut self, action: &'static str, stop_shared_pg: bool, cx: &mut Context<Self>) {
        let Some(record) = &self.record else { return };
        let platform = record.platform();
        self.stack_action = Some(action);
        self.job.update(cx, |job, cx| {
            job.set_label(match action {
                "start" => t!("Starting SENTIENT"),
                "stop" => t!("Stopping SENTIENT"),
                _ => t!("Restarting SENTIENT"),
            });
            job.start_labelled(move |sink| platform.control_stack(sink, action, stop_shared_pg), cx)
        });
        cx.notify();
    }

    /// The tray's Start, Stop or Restart: no dialog, so a shared PostgreSQL
    /// stays running (the notification says so).
    pub(crate) fn run_from_tray(&mut self, action: &'static str, cx: &mut Context<Self>) {
        self.run(action, false, cx);
        self.from_tray = true;
    }

    /// One service's own start, stop or restart.
    fn run_service(&mut self, name: String, action: &'static str, cx: &mut Context<Self>) {
        let Some(record) = &self.record else { return };
        let platform = record.platform();
        self.svc_busy = Some(name.clone());
        let label = service_job_label(&name, action);
        self.job.update(cx, |job, cx| {
            job.set_label(label);
            job.start_labelled(move |sink| platform.service_control(sink, &name, action), cx)
        });
        cx.notify();
    }

    /// Read the databases' details in the background.
    fn read_db(&mut self, cx: &mut Context<Self>) {
        let Some(record) = self.record.clone() else { return };
        if self.db_reading {
            return;
        }
        self.db_reading = true;
        cx.notify();
        // Read is pressed (the timer reads only what needs no password).
        // Once the account only has to sign in again, it does not ask.
        let ask = !crate::dbstatus::after_sign_in(&record);
        let task = cx.spawn(async move |this, cx| {
            let status = cx
                .background_executor()
                .spawn(async move {
                    let _action = ask.then(sentient_installer_core::elevation::user_action);
                    sentient_installer_core::distro::idle::reading(|| crate::dbstatus::read(&record))
                })
                .await;
            this.update(cx, |page, cx| {
                page.db = Some(status);
                page.db_reading = false;
                page.db_read_at = Some(chrono::Local::now().format("%H:%M").to_string());
                page.last_backup = crate::dbstatus::last_backup();
                cx.notify();
            })
            .ok();
        });
        self._tasks.push(task);
    }

    /// The Database panel: who uses the disk and how fast it fills, then
    /// PostgreSQL and (on hybrid installs) ClickHouse side by side.
    fn db_panel(&self, theme: &gpui_kit::component::Theme, record: &InstallationRecord, cx: &mut Context<Self>) -> Div {
        use crate::dbstatus::bytes_label;
        let header = h_flex()
            .gap_3()
            .items_center()
            .child(div().font_weight(FontWeight::MEDIUM).child(t!("Database")))
            .child(div().flex_1())
            .children(self.db_read_at.clone().map(|t| {
                div().text_size(px(13.)).text_color(theme.muted_foreground).child(t!("read at {time}", time = t))
            }))
            .child(
                crate::ui::button("db-read")
                    .outline()
                    .label(if self.db_reading { t!("Reading") } else if self.db.is_none() { t!("Read") } else { t!("Refresh") })
                    .disabled(self.db_reading)
                    .on_click(cx.listener(|this, _, _, cx| this.read_db(cx))),
            );
        let panel = ui::panel(theme).child(header);
        let Some(db) = &self.db else {
            return panel.child(div().text_sm().text_color(theme.muted_foreground).child(if self.db_reading {
                t!("Reading the database's size and state…")
            } else if crate::dbstatus::after_sign_in(record) {
                t!("The database's size and state are available after you sign in again.")
            } else if crate::dbstatus::needs_admin(record) {
                t!("Read shows the database's size and state. It asks for the administrator password once; after a Repair it reads without one.")
            } else {
                t!("Not read.")
            }));
        };
        let this = cx.entity().downgrade();
        let go = move |to: Go| -> std::rc::Rc<dyn Fn(&mut App)> {
            let this = this.clone();
            std::rc::Rc::new(move |cx| {
                this.update(cx, |_, cx| cx.emit(to)).ok();
            })
        };
        let last_backup = match &self.last_backup {
            Some(b) => format!("{}{}", crate::dbstatus::ago_label(&b.at, chrono::Local::now()), b.bytes.map(|n| format!(", {}", bytes_label(n))).unwrap_or_default()),
            None => t!("None").to_string(),
        };
        db_details(
            theme,
            panel,
            db,
            &disk_name(record),
            Some(crate::dbstatus::growth_per_day(&record.installed_at)),
            last_backup,
            DbActions {
                move_data: (crate::movedata::unsupported(record).is_none()).then(|| -> std::rc::Rc<dyn Fn(&mut Window, &mut App)> {
                    std::rc::Rc::new(|window, cx| crate::manager::movedata::open(crate::movedata::Target::Local, t!("This computer"), None, window, cx))
                }),
                set_limit: Some(go(Go::Settings)),
                remove_kept: Some(go(Go::Migration)),
                back_up: Some(go(Go::Backup)),
                broken_parts: Some({
                    let r = record.clone();
                    std::rc::Rc::new(move |cx: &mut App| {
                        let (r1, r2) = (r.clone(), r.clone());
                        BrokenParts::open(
                            std::sync::Arc::new(move || crate::dbstatus::detached_parts(&r1)),
                            std::sync::Arc::new(move |attach, parts| {
                                let res = if attach { crate::dbstatus::attach_parts(&r2, &parts) } else { crate::dbstatus::drop_parts(&r2, &parts) }?;
                                Ok(res.into_iter().map(|(p, r)| match r {
                                    Ok(()) => format!("ok {p}"),
                                    Err(e) => format!("failed {p}: {}", e.lines().next().unwrap_or("")),
                                }).collect::<Vec<_>>().join("\n"))
                            }),
                            cx,
                        )
                    })
                }),
            },
            crate::theme::is_dark(cx),
        )
    }

    fn look_for_existing(&mut self, cx: &mut Context<Self>) {
        self.found = None;
        self.search_existing(cx);
    }

    /// Look for a SENTIENT running here; what was found before stays
    /// meanwhile.
    fn search_existing(&mut self, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            let search = cx.background_executor().spawn(async move { crate::adopt::search() }).await;
            this.update(cx, |page, cx| {
                page.found = Some(search.found);
                page.looked = search.looked;
                cx.notify();
            })
            .ok();
        });
        self._tasks.push(task);
    }

    fn confirm_adopt(&mut self, candidate: Candidate, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let text = if candidate.record.stack.external.is_some() {
            t!("The Platform Manager checks it can reach this instance's databases, then manages it from now on: status, start and stop, logs, updates, backups and the rest. \
                Nothing is reinstalled, moved or restarted. It runs from a compose file the Platform Manager did not write.")
        } else if candidate.sets_admin_password {
            t!("The Platform Manager checks it can reach this instance's databases, then manages it from now on: status, start and stop, logs, updates, backups and the rest. \
                Nothing is reinstalled, moved or restarted. The Platform Manager does not know the PostgreSQL admin (postgres) password, which updates need: it sets a new one and keeps it in its secret store. Anything else that signs in to PostgreSQL as postgres will need the new password.")
        } else {
            t!("The Platform Manager checks it can reach this instance's databases, then manages it from now on: status, start and stop, logs, updates, backups and the rest. \
                Nothing is reinstalled, moved or restarted.")
        };
        crate::modal::alert(window, cx, move |dialog, _, _| {
            let this = this.clone();
            let candidate = candidate.clone();
            dialog.title(t!("Add this existing instance?")).description(text.clone()).confirm().ok_text(t!("Add instance")).on_ok(move |_, _, cx| {
                let candidate = candidate.clone();
                this.update(cx, |page, cx| {
                    page.adopt_job.update(cx, |job, cx| job.start(t!("Taking over SENTIENT"), move |sink| crate::adopt::adopt_as_needed(&candidate, None, sink), cx));
                })
                .ok();
                true
            })
        });
    }

    fn existing(&self, theme: &gpui_kit::component::Theme, cx: &mut Context<Self>) -> Div {
        let job = self.adopt_job.read(cx);
        let busy = job.is_running();
        let failed = match job.state() {
            JobState::Failed(m) => Some(m.clone()),
            _ => None,
        };
        let step = job.step_with_time();
        let mut panel = ui::panel(theme).child(div().font_weight(FontWeight::MEDIUM).child(t!("Add existing instance")));
        let Some(found) = &self.found else {
            return panel.child(div().text_sm().text_color(theme.muted_foreground).child(t!("Looking for SENTIENT instances on this computer…")));
        };
        if found.is_empty() {
            return panel.child(div().text_sm().text_color(theme.muted_foreground).child(
                t!("No existing SENTIENT instance was found on this computer. One started some other way (SENTIENT compose files, an older installer) is listed in this panel, so the Platform Manager can manage it."),
            ));
        }
        panel = panel
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(div().text_sm().text_color(theme.muted_foreground).child(t!("Found on this computer.")))
                    .child(ui::info("existing-help".into(), t!("Add one and the Platform Manager manages it as it is, without reinstalling anything.").into())),
            )
            .when(busy, |p| p.child(div().text_sm().child(step)))
            .children(failed.map(|m| ui::outcome(theme, Tone::Bad, m)));
        for (i, c) in found.iter().enumerate() {
            let candidate = c.clone();
            let from = c.facts().into_iter().find(|(l, _)| *l == t!("From")).map(|(_, v)| v).unwrap_or_default();
            let mut help = t!("Started from: {from}", from = from);
            for n in &c.notes {
                help.push_str("\n\n");
                help.push_str(n);
            }
            let missing = c.notes.iter().any(|n| n.contains("no longer at"));
            panel = panel.child(
                div()
                    .mt_2()
                    .p_3()
                    .border_1()
                    .border_color(theme.border)
                    .rounded(theme.radius)
                    // The essentials; where it came from and the notes behind an
                    // (i); a short amber line only when its compose file is gone.
                    .children(c.facts().into_iter().filter(|(l, _)| [t!("Runs as"), t!("Version"), t!("Database type"), t!("State"), t!("Web port")].contains(l)).map(|(label, value)| ui::fact(theme, label, value)))
                    .when(missing, |d| d.child(div().mt_1().text_sm().text_color(if theme.mode.is_dark() { theme.warning_foreground } else { gpui::rgb(0xb45309).into() }).child(t!("Compose file missing"))))
                    .children(c.problem.clone().map(|p| ui::outcome(theme, Tone::Warn, t!("Cannot be added: {problem}", problem = p))))
                    .child(
                        h_flex()
                            .mt_2()
                            .gap_2()
                            .items_center()
                            .child(
                                crate::ui::button(("adopt", i))
                                    .primary()
                                    .label(t!("Add this instance"))
                                    .disabled(busy || c.problem.is_some())
                                    .on_click(cx.listener(move |this, _, window, cx| this.confirm_adopt(candidate.clone(), window, cx))),
                            )
                            .child(ui::info(SharedString::from(format!("existing-{i}")), help.into())),
                    ),
            );
        }
        panel
    }
}

/// The places a search for SENTIENT looked in, and what to do about the
/// ones it could not look in.
fn looked_help(looked: &[String]) -> String {
    let mut text = String::from(t!("Looked in:"));
    for l in looked {
        text.push('\n');
        text.push_str(l);
    }
    if looked.iter().any(|l| l.contains("stopped, not looked in")) {
        text.push_str("\n\n");
        text.push_str(t!("A stopped WSL distro is not started just to look in it. Start it and keep it running (SENTIENT in it needs that too), then open Status again."));
    }
    if looked.iter().any(|l| l.starts_with("WSL distro")) {
        text.push_str("\n\n");
        text.push_str(t!("WSL distros belong to a Windows account: these are the ones of the account the Platform Manager runs as."));
    }
    text
}

impl Render for StatusPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let page = ui::page(&theme, t!("Status"), t!("Services, version, database type and ports."));
        let Some(record) = &self.record else {
            // The Flatpak build finds nothing on this computer: it says why.
            if sentient_installer_core::host::in_flatpak() {
                return page.child(ui::not_installed(&theme));
            }
            // "Add existing instance" only when one was found, with its Add
            // button; nothing while looking or when there is none.
            let existing = self.found.as_ref().is_some_and(|f| !f.is_empty()).then(|| self.existing(&theme, cx));
            // None found: one line, and where it looked behind the (i).
            let none_found = self.found.as_ref().is_some_and(|f| f.is_empty()).then(|| {
                ui::panel(&theme).child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(div().text_sm().text_color(theme.muted_foreground).child(t!("No SENTIENT started some other way was found on this computer.")))
                        .child(ui::info("looked-help".into(), looked_help(&self.looked).into())),
                )
            });
            let gw = self.gateway_card(&theme, cx);
            return page.child(ui::not_installed(&theme)).children(existing).children(none_found).child(gw);
        };

        let busy_action = self.stack_action.filter(|_| self.job.read(cx).is_running());
        let (overall, tone) = match &self.snapshot {
            None => (t!("Checking…"), Tone::Neutral),
            Some(s) => overall_state(s.serving, &s.services.iter().map(|v| (v.name.as_str(), v.running, v.starting)).collect::<Vec<_>>(), busy_action),
        };
        let stopped = self.snapshot.as_ref().is_some_and(|s| !s.serving);
        let services = self.snapshot.as_ref().map(|s| s.services.clone()).unwrap_or_default();
        let st = &record.stack;
        // The newest backup in the backup folder failed its check.
        let damaged = crate::backups::list_all(&crate::backups::BackupPrefs::load())
            .into_iter()
            .next()
            .filter(|e| e.check.as_ref().is_some_and(|c| !c.ok));
        let page = page.when_some(damaged, |page, e| {
            page.child(
                h_flex()
                    .gap(crate::ui::button_gap())
                    .items_center()
                    .px_4()
                    .py_2()
                    .rounded(theme.radius)
                    .bg(theme.danger.opacity(0.14))
                    .text_color(theme.danger)
                    .text_sm()
                    .child(div().flex_1().child(t!(
                        "The newest backup, {name}, is damaged: {problem}",
                        name = e.name,
                        problem = e.check.map(|c| c.summary).unwrap_or_default()
                    )))
                    .child(crate::ui::button("backup-damaged").outline().label(t!("Back up now")).on_click(cx.listener(|_, _, _, cx| cx.emit(Go::Backup)))),
            )
        });
        // B7: changes from a newer Platform Manager, waiting quietly.
        let waiting = crate::changes::pending(record).len();
        let page = page.when(waiting > 0, |page| {
            page.child(
                h_flex()
                    .gap(crate::ui::button_gap())
                    .items_center()
                    .px_4()
                    .py_2()
                    .rounded(theme.radius)
                    .bg(theme.accent)
                    .text_sm()
                    .child(div().flex_1().child(if waiting == 1 {
                        t!("1 change from Platform Manager {version} is waiting.", version = crate::updates::manager_version())
                    } else {
                        t!("{n} changes from Platform Manager {version} are waiting.", n = waiting, version = crate::updates::manager_version())
                    }))
                    .child(crate::ui::button("changes-waiting").outline().label(t!("Apply")).on_click(cx.listener(|_, _, _, cx| cx.emit(OpenUpdate)))),
            )
        });

        let busy = self.job.read(cx).is_running();
        let running = self.snapshot.as_ref().and_then(|s| running_of(s.serving, &s.services.iter().map(|v| v.running).collect::<Vec<_>>(), record.engine == crate::installation::Engine::Docker));
        let this = cx.entity().downgrade();
        let (t1, t2, t3) = (this.clone(), this.clone(), this.clone());
        // Native Linux runs on the distribution's shared PostgreSQL: the
        // Stop dialog looks at what else it holds.
        let probe: Option<PgProbe> = (cfg!(target_os = "linux") && record.engine == crate::installation::Engine::Native).then(|| {
            let platform = record.platform();
            // Opening Stop… is the user's action: the listing may ask for the
            // password, and the root helper it starts serves the Stop job too
            // (one prompt for both).
            std::sync::Arc::new(move || {
                let _action = sentient_installer_core::elevation::user_action();
                platform.pg_other_databases()
            }) as PgProbe
        });
        let sentient = ui::panel(&theme)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_3()
                    .items_center()
                    .child(ui::product_logo(ui::Product::Sentient, 30.))
                    .child(ui::pill(&theme, tone, overall))
                    .child(div().flex_1())
                    .child(h_flex().ml_auto().child(ui::open_sentient_button("open", !stopped, {
                        let record = record.clone();
                        // Asked on click: whether the kiosk shortcut is there reads the disk.
                        move |_, _, cx| ui::open_sentient(record.stack.http_port, record.opens_as_kiosk(), cx)
                    }))),
            )
            .child({
                let this = cx.entity().downgrade();
                version_row(&theme, "status-update-available", self.shown_version.clone().unwrap_or_else(|| record.sentient_version.clone()), self.version_note(cx), move |_, cx| {
                    this.update(cx, |_, cx| cx.emit(OpenUpdate)).ok();
                })
            })
            .child(ui::card_fact(&theme, t!("Database"), flavor_label(record.flavor())))
            .child(ui::card_fact(
                &theme,
                t!("Runs as"),
                match record.engine {
                    crate::installation::Engine::Native if cfg!(windows) => t!("Windows services"),
                    crate::installation::Engine::Native => t!("systemd services"),
                    crate::installation::Engine::Docker => t!("Docker containers"),
                },
            ))
            .child(ui::card_fact(&theme, t!("Address"), record.url()))
            .child(ui::card_fact(
                &theme,
                t!("Ports"),
                t!(
                    "Web {web} · MQTT {mqtt} / {mqtts} · CoAP {coap} / {coaps} · PostgreSQL {pg}",
                    web = st.http_port, mqtt = st.mqtt_port, mqtts = st.mqtts_port, coap = st.coap_port, coaps = st.coaps_port, pg = st.pg_port
                ),
            ))
            .child(match &st.external {
                // A temporary override that is gone since is left out: nothing needs it.
                Some(ext) => {
                    let gone = st.vanished_files();
                    let files: Vec<&String> = ext.files.iter().filter(|f| !gone.contains(f)).collect();
                    ui::card_fact(&theme, t!("Runs from"), t!("a compose file the Platform Manager did not write ({files})", files = files.iter().map(|f| f.as_str()).collect::<Vec<_>>().join(", ")))
                }
                None => ui::card_fact(&theme, t!("Installed in"), record.install_dir.display().to_string()),
            })
            .children(ui::card_actions(
                &theme,
                control_buttons(
                    &theme,
                    "",
                    busy,
                    running,
                    std::rc::Rc::new(move |_, cx| {
                        t1.update(cx, |p, cx| p.run("start", false, cx)).ok();
                    }),
                    std::rc::Rc::new(move |_, cx| {
                        t2.update(cx, |p, cx| p.run("restart", false, cx)).ok();
                    }),
                    std::rc::Rc::new(move |_, cx| {
                        let t3 = t3.clone();
                        confirm_stop(cx, probe.clone(), std::rc::Rc::new(move |force, cx| {
                            t3.update(cx, |p, cx| p.run("stop", force, cx)).ok();
                        }));
                    }),
                ),
            ));
        let act = service_act(self.snapshot.as_ref().is_some_and(|s| s.serving), std::rc::Rc::new(move |name, action, cx| {
            this.update(cx, |p, cx| p.run_service(name, action, cx)).ok();
        }));
        let mut services_card = ui::panel(&theme).gap_2().child(services_title());
        match &self.snapshot {
            None => services_card = services_card.children(ui::skeleton_service_rows(&theme, "svc", 3)),
            Some(_) => {
                let up = services.iter().filter(|s| s.running).count();
                let total = services.len();
                services_card = services_card
                    .children(ui::service_rows(&theme, services.into_iter().map(|svc| (svc.name.into(), svc.running, svc.starting, svc.detail.into())), (act, service_log(), self.svc_busy.clone())))
                    .children(ui::card_foot(&theme, ui::services_foot(&theme, up, total)));
            }
        }

        page.child(ui::card_pair(sentient, services_card))
            .child(self.db_panel(&theme, record, cx))
            .child(self.gateway_card(&theme, cx))
    }
}

impl StatusPage {
    /// The gateway on this computer, in one line, with the way to the
    /// Gateway screen (install, update, control).
    fn gateway_card(&self, theme: &gpui_kit::component::Theme, cx: &mut Context<Self>) -> Div {
        let newer = self.updates.read(cx).gateway_notice();
        let busy = self.job.read(cx).is_running();
        if let Some(l) = self.gateway.as_ref().filter(|l| l.items.len() > 1) {
            let this = cx.entity().downgrade();
            let start: GatewayStart = std::rc::Rc::new(move |i: &crate::gateways::Item, _: &mut Window, cx: &mut App| {
                let (id, name) = (i.id(), i.name.clone());
                this.update(cx, |p, cx| {
                    p.job.update(cx, |job, cx| {
                        job.set_label(t!("Starting {service}", service = name));
                        job.start_labelled(move |sink| crate::manager::gateway::control_here(&sink, Some(&id), "start"), cx)
                    });
                    cx.notify();
                })
                .ok();
            });
            let manage = crate::ui::button("open-gateway").outline().label(t!("Manage")).on_click(cx.listener(|_, _, _, cx| cx.emit(OpenGateway))).into_any_element();
            return gateways_card(theme, l, newer.map(|o| o.version), busy, start, manage);
        }
        let one = self.gateway.as_ref().map(|l| sentient_installer_core::gateway::Status { legacy: l.legacy.clone(), ..l.items.first().map(|i| i.status.clone()).unwrap_or_default() });
        let (tone, pill, line): (Tone, &str, String) = match &one {
            None => (Tone::Neutral, t!("Checking…"), String::new()),
            // The older Python gateway alone: its update to the Rust one.
            Some(g) if !g.installed && g.legacy.is_some() => (
                Tone::Neutral,
                t!("Update available"),
                match newer.as_ref() {
                    Some(o) => t!("The older Python gateway · Sentient Gateway {version} available", version = o.version),
                    None => t!("The older Python gateway").to_string(),
                },
            ),
            Some(g) if !g.installed => (Tone::Neutral, t!("Not installed"), t!("No Sentient Gateway on this computer.").into()),
            Some(g) => (
                if g.running { Tone::Good } else { Tone::Bad },
                if g.running { t!("Running") } else { t!("Stopped") },
                format!(
                    "{}{}{}",
                    t!("Sentient Gateway {version}", version = g.version.clone().unwrap_or_else(|| t!("(version unknown)").into())),
                    g.host.as_ref().map(|h| t!(" · sends to {address}", address = format!("{h}{}", g.port.map(|p| format!(":{p}")).unwrap_or_default()))).unwrap_or_default(),
                    newer.as_ref().map(|o| t!(" · {version} available", version = o.version)).unwrap_or_default()
                ),
            ),
        };
        let installed = one.is_some_and(|g| g.installed || g.legacy.is_some());
        ui::panel(theme)
            .child(h_flex().gap_2().items_center().child(ui::product_logo(ui::Product::Gateway, 24.)).child(div().font_weight(FontWeight::MEDIUM).child(t!("Sentient Gateway"))))
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .text_sm()
                    .child(ui::pill(theme, tone, pill).flex_shrink_0())
                    .child(div().flex_1().min_w_0().text_color(theme.muted_foreground).child(line))
                    .child(
                        crate::ui::button("open-gateway")
                            .outline()
                            .label(if installed { t!("Manage") } else { t!("Install") })
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(OpenGateway))),
                    ),
            )
    }
}

/// Start on a stopped gateway's line.
pub(crate) type GatewayStart = std::rc::Rc<dyn Fn(&crate::gateways::Item, &mut Window, &mut App)>;

/// "All 3 running", or how many of them.
pub(crate) fn gateways_pill(l: &crate::gateways::List) -> (Tone, String) {
    let (all, on) = (l.items.len(), l.items.iter().filter(|i| i.status.running).count());
    if on == all { (Tone::Good, t!("All {n} running", n = all)) } else { (Tone::Bad, t!("{running} of {total} running", running = on, total = all)) }
}

/// Status with several gateways, here and on a server: how many run, and
/// each stopped one with its Start.
pub(crate) fn gateways_card(theme: &gpui_kit::component::Theme, l: &crate::gateways::List, newer: Option<String>, busy: bool, start: GatewayStart, manage: AnyElement) -> Div {
    let (tone, pill) = gateways_pill(l);
    let names = l.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>().join(", ");
    let line = match newer {
        Some(v) => format!("{names}{}", t!(" · {version} available", version = v)),
        None => names,
    };
    ui::panel(theme)
        .child(h_flex().gap_2().items_center().child(ui::product_logo(ui::Product::Gateway, 24.)).child(div().font_weight(FontWeight::MEDIUM).child(t!("Gateways"))))
        .child(
            h_flex()
                .gap_3()
                .items_center()
                .text_sm()
                .child(ui::pill(theme, tone, pill).flex_shrink_0())
                .child(div().flex_1().min_w_0().text_color(theme.muted_foreground).child(line))
                .child(manage),
        )
        .children(l.items.iter().enumerate().filter(|(_, i)| !i.status.running).map(|(n, i)| {
            let (start, i2) = (start.clone(), i.clone());
            h_flex()
                .gap_3()
                .items_center()
                .text_sm()
                .child(ui::pill(theme, Tone::Bad, t!("Stopped")).flex_shrink_0())
                .child(div().flex_1().min_w_0().child(i.name.clone()))
                .child(ui::probed(ui::button(("start-gateway", n)).outline().label(t!("Start")).disabled(busy).on_click(move |_, w, cx| start(&i2, w, cx))))
        }))
}

/// "Restarting Database (PostgreSQL)": a service action's job label.
pub(crate) fn service_job_label(name: &str, action: &str) -> String {
    let plain = ui::service_label(name).unwrap_or(name);
    match action {
        "start" => t!("Starting {service}", service = plain),
        "stop" => t!("Stopping {service}", service = plain),
        _ => t!("Restarting {service}", service = plain),
    }
}

/// The Services card's title, as tall as the SENTIENT card's header row.
pub(crate) fn services_title() -> Div {
    h_flex().min_h(px(32.)).items_center().child(div().font_weight(FontWeight::MEDIUM).child(t!("Services")))
}

/// A service row's Logs: the Logs page on that service's source.
pub(crate) fn service_log() -> ui::ServiceLog {
    std::rc::Rc::new(|name, _, cx| {
        crate::logsource::request(crate::logsource::of_service(name));
        cx.refresh_windows();
    })
}

/// A service row's Start, Stop and Restart, through `run`. Stopping or
/// restarting a database while SENTIENT serves is confirmed first. The same
/// here and on a server.
pub(crate) fn service_act(serving: bool, run: std::rc::Rc<dyn Fn(String, &'static str, &mut App)>) -> ui::ServiceAct {
    std::rc::Rc::new(move |name, action, window, cx| {
        let name = name.to_string();
        let plain = ui::service_label(&name).unwrap_or(&name).to_string();
        let go: std::rc::Rc<dyn Fn(&mut App)> = std::rc::Rc::new({
            let (run, name) = (run.clone(), name.clone());
            move |cx| run(name.clone(), action, cx)
        });
        let n = name.to_lowercase();
        if (n.contains("postgres") || n.contains("clickhouse")) && serving && action != "start" {
            let title = if action == "stop" { t!("Stop {service}?", service = plain) } else { t!("Restart {service}?", service = plain) };
            crate::modal::alert(window, cx, move |d, _, _| {
                let go = go.clone();
                d.title(title.clone())
                    .description(t!("SENTIENT loses its database until it is back: devices and dashboards stop updating meanwhile."))
                    .confirm()
                    .ok_text(if action == "stop" { t!("Stop") } else { t!("Restart") })
                    .on_ok(move |_, _, cx| {
                        go(cx);
                        true
                    })
            });
        } else {
            go(cx);
        }
    })
}

/// The pill on the SENTIENT card, from whether SENTIENT answers, its
/// services (name, running, starting) and the stack action we run now.
/// "Starting" (and the others) only while our own action runs; "Partly
/// running" only when SENTIENT itself runs and a database is down; a
/// stopped SENTIENT with its database still up reads "stopped".
pub(crate) fn overall_state(serving: bool, services: &[(&str, bool, bool)], action: Option<&str>) -> (&'static str, Tone) {
    // The databases by name; the gateway counts for neither; the rest is
    // SENTIENT (a stack may name its containers freely).
    // (By the name, as ui::service_label tells them apart: its labels are
    // translated.)
    let is_db = |n: &str| {
        let n = n.to_lowercase();
        n.contains("postgres") || n.contains("clickhouse")
    };
    let is_app = |n: &str| !is_db(n) && !n.to_lowercase().contains("gateway");
    match action {
        Some("start") => return (t!("Starting"), Tone::Warn),
        Some("restart") => return (t!("Restarting"), Tone::Warn),
        Some("stop") => return (t!("Stopping"), Tone::Warn),
        _ => {}
    }
    // Its port answers but none of its own services runs: some other
    // program is serving there.
    if serving && !services.is_empty() && !services.iter().any(|s| s.1 || s.2) {
        return (t!("Another program answers on SENTIENT's port"), Tone::Warn);
    }
    let has_app = services.iter().any(|s| is_app(s.0));
    let app_up = serving || services.iter().any(|s| is_app(s.0) && s.1);
    let dep_down = services.iter().any(|s| is_db(s.0) && !s.1);
    if app_up && dep_down {
        return (t!("Partly running"), Tone::Warn);
    }
    if serving {
        return (t!("SENTIENT is running"), Tone::Good);
    }
    if has_app && app_up {
        return (t!("SENTIENT does not answer yet"), Tone::Warn);
    }
    if services.iter().any(|s| s.2) {
        return (t!("SENTIENT is starting with Windows"), Tone::Warn);
    }
    (t!("SENTIENT is stopped"), Tone::Bad)
}

/// Lists the databases that keep a shared PostgreSQL running (blocking).
pub(crate) type PgProbe = std::sync::Arc<dyn Fn() -> Result<Vec<String>, String> + Send + Sync>;

/// Stopping takes every device connection down, so it is confirmed. With a
/// `probe` (a shared PostgreSQL), the dialog says when PostgreSQL stays
/// running and offers "Stop it anyway", off by default; `stop` gets that
/// switch. The same here and on a server.
pub(crate) fn confirm_stop(cx: &mut App, probe: Option<PgProbe>, stop: std::rc::Rc<dyn Fn(bool, &mut App)>) {
    let view = cx.new(|cx: &mut Context<StopDialog>| {
        let d = StopDialog { others: None, probing: probe.is_some(), force: false, stop };
        if let Some(probe) = probe {
            cx.spawn(async move |this, cx| {
                let got = cx.background_executor().spawn(async move { probe() }).await;
                this.update(cx, |d: &mut StopDialog, cx| {
                    d.others = Some(got);
                    d.probing = false;
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        d
    });
    crate::modal::open(crate::modal::Modal { title: t!("Stop SENTIENT?").into(), body: view.into(), width: 480., icon: None, on_close: None }, cx);
}

struct StopDialog {
    /// The other databases in PostgreSQL, once listed.
    others: Option<Result<Vec<String>, String>>,
    probing: bool,
    /// "Stop it anyway".
    force: bool,
    stop: std::rc::Rc<dyn Fn(bool, &mut App)>,
}

impl Render for StopDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let kept: Option<(String, Option<String>)> = match &self.others {
            Some(Ok(list)) if !list.is_empty() => Some((format!("{}.", sentient_installer_core::stack_order::stays_running_text(list)), None)),
            Some(Err(e)) => Some((t!("PostgreSQL stays running: its databases could not be listed.").into(), Some(e.clone()))),
            _ => None,
        };
        let force = self.force;
        let stop = self.stop.clone();
        v_flex()
            .gap_4()
            .child(div().text_sm().text_color(theme.muted_foreground).child(
                t!("SENTIENT stops, then its databases. Devices lose their connection and dashboards stop updating until SENTIENT is started again."),
            ))
            .when(self.probing, |c| {
                c.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(ui::skeleton_block(&theme, "stop-probe", px(14.).into(), 14.))
                        .child(t!("Checking what else PostgreSQL holds…")),
                )
            })
            .when_some(kept, |c, (text, why)| {
                c.child(ui::notice(&theme, Tone::Warn, text).when_some(why, |n, why| n.child(ui::info("stop-probe-why".into(), why.into()))))
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .justify_between()
                            .text_sm()
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(t!("Stop it anyway"))
                                    .child(ui::info("stop-pg-anyway".into(), t!("Stops PostgreSQL with SENTIENT. Every other program that uses its databases loses them until it is started again.").into())),
                            )
                            .child(gpui_kit::component::switch::Switch::new("stop-pg-anyway-switch").checked(force).on_click(cx.listener(|d, v: &bool, _, cx| {
                                d.force = *v;
                                cx.notify();
                            }))),
                    )
            })
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(crate::ui::button("stop-cancel").outline().label(t!("Cancel")).on_click(|_, _, cx| crate::modal::close(cx)))
                    .child(crate::modal::danger_button(&theme, "stop-ok", t!("Stop").into(), move |_, _, cx| {
                        crate::modal::close(cx);
                        stop(force, cx);
                    })),
            )
    }
}

/// Whether SENTIENT answers, and whether anything of the stack runs (Stop
/// stays offered while only a database does).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Running {
    pub serving: bool,
    pub any_up: bool,
}

/// The SENTIENT card's Restart, Stop… and Start, in that order here and on
/// a server. Start is the primary action while SENTIENT is stopped (Open
/// SENTIENT is while it runs); actions that do not apply are off; Stop
/// hovers red. `running`: None while not known.
pub(crate) fn control_buttons(
    theme: &gpui_kit::component::Theme,
    id: &str,
    busy: bool,
    running: Option<Running>,
    start: std::rc::Rc<dyn Fn(&mut Window, &mut App)>,
    restart: std::rc::Rc<dyn Fn(&mut Window, &mut App)>,
    stop: std::rc::Rc<dyn Fn(&mut Window, &mut App)>,
) -> Div {
    ui::button_row(service_buttons(theme, id, busy, running, t!("Stop"), start, restart, stop))
}

/// Start, Stop and Restart of a service, the one row every service card
/// uses (SENTIENT, the Gateway, here and on a server): icons, the app's
/// button height and gap, the actions that do not apply off, Stop hovering
/// red. `stop_label` is "Stop…" where Stop asks first. Put them in a
/// [`ui::card_foot`] (the divider above) with the card's other buttons
/// after them.
/// What the Status buttons go by, from a reading: `services` each up or
/// not. No services read: unknown (no buttons), except for Docker, where
/// an empty list is a stack that is not up (Windows: SENTIENT's WSL distro
/// is not running when it does not start with Windows), so Start is offered
/// (its job starts the distro first, distro::wake_keepalive).
fn running_of(serving: bool, services: &[bool], docker: bool) -> Option<Running> {
    if services.is_empty() && !docker {
        return None;
    }
    Some(Running { serving, any_up: serving || services.iter().any(|up| *up) })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn service_buttons(
    theme: &gpui_kit::component::Theme,
    id: &str,
    busy: bool,
    running: Option<Running>,
    stop_label: &'static str,
    start: std::rc::Rc<dyn Fn(&mut Window, &mut App)>,
    restart: std::rc::Rc<dyn Fn(&mut Window, &mut App)>,
    stop: std::rc::Rc<dyn Fn(&mut Window, &mut App)>,
) -> Vec<AnyElement> {
    use gpui_kit::component::{Icon, IconName};
    let serving = running.is_some_and(|r| r.serving);
    let any_up = running.is_some_and(|r| r.any_up);
    let down = running.is_some_and(|r| !r.serving);
    let btn = |key: &str, label: &'static str, icon: IconName, primary: bool, on: bool| {
        let b = crate::ui::button(SharedString::from(format!("{id}{key}"))).label(label).icon(Icon::new(icon)).disabled(busy || running.is_none() || !on);
        if primary { b.primary() } else { b.outline() }
    };
    let (bg, border, fg) = ui::stop_hover(theme);
    // Each with a probe: the gate holds every service row's buttons to
    // one height (check.py, svc-button).
    let probe = |b: AnyElement| div().relative().child(b).child(ui::layout_probe("svc-button")).into_any_element();
    vec![
        // Secondary first, Start (the primary while stopped) rightmost.
        probe(btn("restart", t!("Restart"), IconName::RotateCw, false, any_up).on_click(move |_, w, cx| restart(w, cx)).into_any_element()),
        probe(btn("stop", stop_label, IconName::Square, false, any_up).hover_colors(bg, border, fg).on_click(move |_, w, cx| stop(w, cx)).into_any_element()),
        probe(btn("start", t!("Start"), IconName::Play, down, !serving).on_click(move |_, w, cx| start(w, cx)).into_any_element()),
    ]
}

/// The Logs button beside a service's controls (the same height, an icon).
pub(crate) fn logs_button(id: &str, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> AnyElement {
    let b = crate::ui::button(SharedString::from(format!("{id}logs"))).outline().label(t!("Logs")).icon(gpui_kit::component::Icon::new(gpui_kit::component::IconName::File)).on_click(on_click);
    div().relative().child(b).child(ui::layout_probe("svc-button")).into_any_element()
}

/// What the database details may offer, each where the page can do it.
pub(crate) struct DbActions {
    pub set_limit: Option<std::rc::Rc<dyn Fn(&mut App)>>,
    pub remove_kept: Option<std::rc::Rc<dyn Fn(&mut App)>>,
    pub back_up: Option<std::rc::Rc<dyn Fn(&mut App)>>,
    /// Open the list of ClickHouse parts set aside.
    pub broken_parts: Option<std::rc::Rc<dyn Fn(&mut App)>>,
    /// Open "Move data to another disk" (the low-disk warning's first way out).
    pub move_data: Option<std::rc::Rc<dyn Fn(&mut Window, &mut App)>>,
}

/// Reads the parts set aside; restores (true) or deletes them.
pub(crate) type PartsLoad = std::sync::Arc<dyn Fn() -> Result<Vec<crate::dbstatus::DetachedPart>, String> + Send + Sync>;
pub(crate) type PartsAct = std::sync::Arc<dyn Fn(bool, Vec<(String, String)>) -> Result<String, String> + Send + Sync>;

/// ClickHouse's parts set aside: grouped by table and month, with Try to
/// restore and Delete (confirmed). The same here and on a server.
pub(crate) struct BrokenParts {
    load: PartsLoad,
    act: PartsAct,
    list: Option<Result<Vec<crate::dbstatus::DetachedPart>, String>>,
    result: Option<(bool, String)>,
    busy: bool,
    confirm_delete: bool,
}

impl BrokenParts {
    pub(crate) fn open(load: PartsLoad, act: PartsAct, cx: &mut App) {
        let view = cx.new(|cx| {
            let mut v = BrokenParts { load, act, list: None, result: None, busy: false, confirm_delete: false };
            v.reload(cx);
            v
        });
        crate::modal::open(crate::modal::Modal { title: t!("ClickHouse parts set aside").into(), body: view.into(), width: 640., icon: None, on_close: None }, cx);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let load = self.load.clone();
        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { load() }).await;
            this.update(cx, |v, cx| {
                v.list = Some(got);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn run(&mut self, attach: bool, cx: &mut Context<Self>) {
        let Some(Ok(list)) = &self.list else { return };
        let parts: Vec<(String, String)> = list.iter().map(|p| (p.table.clone(), p.name.clone())).collect();
        let act = self.act.clone();
        self.busy = true;
        self.confirm_delete = false;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = cx.background_executor().spawn(async move { act(attach, parts) }).await;
            this.update(cx, |v, cx| {
                v.busy = false;
                v.result = Some(match r {
                    Ok(out) => (true, summarize(&out, attach)),
                    Err(e) => (false, summarize(&e, attach)),
                });
                v.reload(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// The agent's per-part lines ("ok x" / "failed x: why") as a short report.
fn summarize(out: &str, attach: bool) -> String {
    let ok = out.lines().filter(|l| l.starts_with("ok ")).count();
    let failed: Vec<&str> = out.lines().filter(|l| l.starts_with("failed ")).collect();
    let mut s = match (attach, ok) {
        (true, 1) => t!("1 part restored.").to_string(),
        (true, n) => t!("{n} parts restored.", n = n),
        (false, 1) => t!("1 part deleted.").to_string(),
        (false, n) => t!("{n} parts deleted.", n = n),
    };
    if !failed.is_empty() {
        let list = failed.iter().map(|l| l.trim_start_matches("failed ")).collect::<Vec<_>>().join("\n");
        s.push(' ');
        s.push_str(&if attach { t!("{n} could not be restored:\n{list}", n = failed.len(), list = list) } else { t!("{n} could not be deleted:\n{list}", n = failed.len(), list = list) });
    } else if ok == 0 && !out.trim().is_empty() {
        s = out.trim().to_string();
    }
    s
}

impl Render for BrokenParts {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut col = v_flex().gap_3().child(div().text_sm().text_color(theme.muted_foreground).child(
            t!("Parts of the telemetry history ClickHouse set aside after an unclean stop. Their readings are missing from the history. Try to restore brings back the ones it can read; Delete removes them for good."),
        ));
        match &self.list {
            None => col = col.child(ui::skeleton_card(&theme, "parts", None, &["", ""])),
            Some(Err(e)) => col = col.child(ui::notice(&theme, Tone::Bad, t!("The list could not be read.\n{error}", error = e))),
            Some(Ok(list)) if list.is_empty() => col = col.child(ui::notice(&theme, Tone::Good, t!("No parts are set aside."))),
            Some(Ok(list)) => {
                // Grouped by table and month.
                let mut groups: Vec<(String, String, usize, u64)> = Vec::new();
                for p in list {
                    match groups.iter_mut().find(|g| g.0 == p.table && g.1 == p.partition) {
                        Some(g) => {
                            g.2 += 1;
                            g.3 += p.bytes;
                        }
                        None => groups.push((p.table.clone(), p.partition.clone(), 1, p.bytes)),
                    }
                }
                let mut t = v_flex().gap_0();
                for (i, (table, part, n, bytes)) in groups.into_iter().enumerate() {
                    let month = if part == "tuple()" { t!("whole table").to_string() } else if part.len() == 6 { format!("{}-{}", &part[..4], &part[4..]) } else { part };
                    t = t.child(
                        h_flex()
                            .gap_3()
                            .py(px(6.))
                            .when(i > 0, |r| r.border_t_1())
                            .border_color(theme.border)
                            .text_sm()
                            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().child(table))
                            .child(div().w(px(80.)).child(month))
                            .child(div().w(px(80.)).text_right().child(if n == 1 { t!("1 part").to_string() } else { t!("{n} parts", n = n) }))
                            .child(div().w(px(80.)).text_right().child(crate::dbstatus::bytes_label(bytes))),
                    );
                }
                col = col.child(t);
            }
        }
        if let Some((ok, text)) = &self.result {
            col = col.child(ui::notice(&theme, if *ok { Tone::Good } else { Tone::Warn }, text.clone()));
        }
        let has = matches!(&self.list, Some(Ok(l)) if !l.is_empty());
        let busy = self.busy;
        col.child(
            h_flex()
                .gap(crate::ui::button_gap())
                .justify_end()
                .when(self.confirm_delete, |r| {
                    r.child(div().flex_1().text_sm().text_color(theme.danger).child(t!("Delete them for good? Their readings cannot come back.")))
                        .child(crate::ui::probed(crate::ui::button("parts-delete-no").outline().label(t!("Cancel")).on_click(cx.listener(|v, _, _, cx| {
                            v.confirm_delete = false;
                            cx.notify();
                        }))))
                        .child(crate::ui::probed(
                            div()
                                .id("parts-delete-yes")
                                .h(px(32.))
                                .px_3()
                                .flex()
                                .items_center()
                                .rounded(theme.radius)
                                .bg(theme.danger)
                                .text_color(gpui_kit::white())
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .cursor_pointer()
                                .child(t!("Delete"))
                                .on_click(cx.listener(|v, _, _, cx| v.run(false, cx))),
                        ))
                })
                .when(!self.confirm_delete, |r| {
                    r.child(crate::ui::probed(crate::ui::button("parts-delete").outline().text_color(theme.danger).label(t!("Delete")).disabled(!has || busy).on_click(cx.listener(|v, _, _, cx| {
                        v.confirm_delete = true;
                        cx.notify();
                    }))))
                    .child(crate::ui::probed(crate::ui::button("parts-restore").primary().label(t!("Try to restore")).loading(busy).disabled(!has || busy).on_click(cx.listener(|v, _, _, cx| v.run(true, cx)))))
                    .child(crate::ui::probed(crate::ui::button("parts-close").outline().label(t!("Close")).on_click(|_, _, cx| crate::modal::close(cx))))
                }),
        )
    }
}

/// The Database panel's body: the disk, growth, PostgreSQL and ClickHouse.
/// The same on this computer and on a remote server.
#[allow(clippy::too_many_arguments)]
pub(crate) fn db_details(
    theme: &gpui_kit::component::Theme,
    panel: Div,
    db: &crate::dbstatus::DbStatus,
    drive: &str,
    // None: not measured there (the line is left out).
    growth: Option<Option<(i64, i64)>>,
    last_backup: String,
    actions: DbActions,
    dark: bool,
) -> Div {
    use crate::dbstatus::{CRITICAL_DISK, LOW_DISK, bytes_label, count_label, month_label, plain_table};
    // SENTIENT stopped: nothing was read, and nothing failed.
    if db.stopped {
        return panel.child(div().text_sm().text_color(theme.muted_foreground).child(crate::dbstatus::stopped_text()));
    }
    let mut panel = panel;
        let pg_bytes = db.pg.as_ref().map(|p| p.db_bytes).unwrap_or(0);
    let ch_bytes = db.ch.as_ref().map(|c| c.disk_bytes).unwrap_or(0);
    let free = db.pg.as_ref().and_then(|p| p.free_bytes);
    let total = db.pg.as_ref().and_then(|p| p.disk_total);
    let lasts = match (free, growth.flatten()) {
        (Some(f), Some((per_day, _))) => crate::dbstatus::lasts_label(f, per_day),
        _ => None,
    };

    // G3: the disk is running low, with the two ways to free space.
    if let Some(f) = free.filter(|f| *f < LOW_DISK) {
        let tone = if f < CRITICAL_DISK { Tone::Bad } else { Tone::Warn };
        let (bg, fg) = match tone {
            Tone::Bad => (theme.danger, theme.danger_foreground),
            _ => (theme.warning, theme.warning_foreground),
        };
        let warning = match &lasts {
            Some(l) => t!(
                "{drive} is almost full ({free} free). At this rate it is full in {time}, and SENTIENT stops storing data when it is.",
                drive = drive,
                free = bytes_label(f),
                time = l.trim_start_matches("about ").replace("less than a day", "less than a day")
            ),
            None => t!("{drive} is almost full ({free} free). SENTIENT stops storing data when it is full.", drive = drive, free = bytes_label(f)),
        };
        let kept = db.kept_bytes.filter(|b| *b > 0);
        panel = panel.child(
            h_flex()
                .gap(crate::ui::button_gap())
                .items_center()
                .flex_wrap()
                .px_3()
                .py_2()
                .rounded(theme.radius)
                .bg(bg)
                .text_color(fg)
                .text_sm()
                .child(div().flex_1().min_w(px(240.)).child(warning))
                .when_some(actions.move_data.clone(), |r, open| {
                    r.child(crate::ui::probed(
                        crate::ui::button("low-move")
                            .primary()
                            .icon(gpui_kit::component::Icon::empty().path("icons/move-data.svg"))
                            .label(t!("Move data to another disk"))
                            .on_click(move |_, window, cx| open(window, cx)),
                    ))
                })
                .when(db.hybrid && actions.set_limit.is_some(), |r| {
                    let set_limit = actions.set_limit.clone().unwrap();
                    r.child(crate::ui::probed(crate::ui::button("low-limit").outline().label(t!("Set a history limit")).on_click({ let f = set_limit.clone(); move |_, _, cx| f(cx) })))
                })
                .when_some(kept.zip(actions.remove_kept.clone()), |r, (k, remove_kept)| {
                    r.child(crate::ui::probed(
                        crate::ui::button("low-kept")
                            .outline()
                            .label(t!("Remove kept copies ({size})", size = bytes_label(k)))
                            .on_click(move |_, _, cx| remove_kept(cx)),
                    ))
                }),
        );
    }

    // Who uses the disk.
    if let (Some(free), Some(total)) = (free, total.filter(|t| *t > 0)) {
        let other = total.saturating_sub(free).saturating_sub(pg_bytes).saturating_sub(ch_bytes);
        let frac = |b: u64| (b as f32 / total as f32).clamp(0.0, 1.0);
        // A blue that stands apart from the teal and the grey in both themes.
        let ch_color: Hsla = if dark { rgb(0x64b5f6).into() } else { rgb(0x1e6fb8).into() };
        let segs: Vec<(Hsla, u64, &str)> = [
            (theme.primary, pg_bytes, "PostgreSQL"),
            (ch_color, ch_bytes, "ClickHouse"),
            (theme.muted_foreground.opacity(0.45), other, t!("Other files")),
        ]
        .into_iter()
        .filter(|(_, b, name)| *b > 0 || *name == "PostgreSQL")
        .collect();
        let bar = ui::segment_bar(theme.secondary, 14., &segs.iter().map(|(c, b, _)| (*c, frac(*b))).collect::<Vec<_>>());
        let legend = h_flex()
            .gap_4()
            .flex_wrap()
            .text_size(px(13.))
            .text_color(theme.muted_foreground)
            .children(segs.iter().map(|(c, b, name)| {
                h_flex().gap_1p5().items_center().child(div().size(px(9.)).rounded_sm().bg(*c)).child(format!("{name} {}", bytes_label(*b)))
            }))
            .child(h_flex().gap_1p5().items_center().child(div().size(px(9.)).rounded_sm().bg(theme.secondary)).child(t!("Free {size}", size = bytes_label(free))));
        panel = panel
            .child(div().pt_1().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(theme.muted_foreground).child({
                // Sentence case, like "Largest tables".
                let mut d = drive.to_string();
                if let Some(f) = d.get(..1) {
                    d = format!("{}{}", f.to_uppercase(), &d[1..]);
                }
                format!("{d} ({})", bytes_label(total))
            }))
            .child(bar)
            .child(legend);
    } else if let Some(f) = free {
        panel = panel.child(ui::fact(theme, t!("Free disk"), bytes_label(f)));
    }
    panel = panel
        .when_some(growth, |p, growth| p.child(ui::fact(theme, t!("Growth"), match growth {
            Some((per_day, 1)) if per_day > 0 => t!("about {size} a day over the last 1 day", size = bytes_label(per_day as u64)),
            Some((per_day, days)) if per_day > 0 => t!("about {size} a day over the last {days} days", size = bytes_label(per_day as u64), days = days),
            Some((_, 1)) => t!("not growing over the last 1 day").to_string(),
            Some((_, days)) => t!("not growing over the last {days} days", days = days),
            None => t!("shown once a day of size readings is kept").into(),
        })))
        .when_some(lasts.clone(), |p, l| p.child(ui::fact(theme, t!("Disk lasts"), t!("{time} at this rate", time = l))));

    // PostgreSQL.
    let pg_col = {
        let mut col = v_flex().flex_1().min_w(px(280.)).gap_2();
        match (&db.pg, &db.pg_error) {
            (Some(pg), _) => {
                col = col
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(ui::database_logo("postgresql", 16.))
                            .when(pg.timescaledb.is_some(), |r| r.child(ui::database_logo("timescale", 16.)))
                            .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(theme.muted_foreground).child(match &pg.timescaledb {
                                Some(ts) => format!("PostgreSQL {} · TimescaleDB {ts}", pg.version),
                                None => format!("PostgreSQL {}", pg.version),
                            })),
                    )
                    .child(small_fact(theme, t!("Size"), bytes_label(pg.db_bytes)))
                    .child(small_fact(theme, t!("Connections"), t!("{open} open of {allowed} allowed", open = pg.connections, allowed = pg.max_connections)))
                    // Telemetry history kept in PostgreSQL: the same rows as
                    // ClickHouse shows (approximate count from statistics).
                    .when(!db.hybrid, |c| {
                        let ts_bytes = pg.tables.iter().find(|t| t.name == "ts_kv").map(|t| t.bytes);
                        c.when(pg.ts_rows.is_some() || ts_bytes.is_some(), |c| {
                            c.child(small_fact(theme, t!("Telemetry history"), match (pg.ts_rows, ts_bytes) {
                                (Some(r), Some(b)) => t!("about {count} values, {size}", count = count_label(r), size = bytes_label(b)),
                                (Some(r), None) => t!("about {count} values", count = count_label(r)),
                                (None, Some(b)) => bytes_label(b),
                                (None, None) => String::new(),
                            }))
                        })
                        .when_some(pg.ts_first_ms.zip(pg.ts_last_ms), |c, (a, b)| c.child(period_fact(theme, "pg", a, b)))
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_sm()
                            .child(div().w_32().flex_shrink_0().text_color(theme.muted_foreground).child(t!("Last backup")))
                            .child(div().flex_1().min_w_0().child(last_backup.clone()))
                            .when_some(actions.back_up.clone(), |r, f| r.child(crate::ui::button("backup-now").outline().label(t!("Back up now")).on_click(move |_, _, cx| f(cx)))),
                    )
                    .child(div().pt_1().text_size(px(13.)).text_color(theme.muted_foreground).child(t!("Largest tables")));
                let shown: Vec<&crate::dbstatus::Table> = pg.tables.iter().filter(|t| t.bytes > 0).take(5).collect();
                let max = shown.iter().map(|t| t.bytes).max().unwrap_or(1).max(1);
                for t in &shown {
                    let (name, hint) = plain_table(&t.name).unwrap_or(("", ""));
                    let name = if name.is_empty() { t.name.clone() } else { name.to_string() };
                    col = col.child(table_row(theme, name, hint.to_string(), t.bytes as f32 / max as f32, bytes_label(t.bytes)));
                }
                let shown_bytes: u64 = shown.iter().map(|t| t.bytes).sum();
                let rest = pg.db_bytes.saturating_sub(shown_bytes);
                let rest_count = (pg.table_count as usize).saturating_sub(shown.len());
                if rest_count > 0 {
                    col = col.child(table_row(theme, t!("Everything else").into(), t!("{n} tables", n = rest_count), rest as f32 / max as f32, bytes_label(rest)));
                }
            }
            (None, Some(e)) => col = col.child(ui::outcome(theme, Tone::Warn, t!("Could not read PostgreSQL: {error}", error = e))),
            (None, None) => {}
        }
        col
    };

    // ClickHouse.
    let ch_col = db.hybrid.then(|| {
        let mut col = v_flex().flex_1().min_w(px(280.)).gap_2();
        match (&db.ch, &db.ch_error) {
            (Some(ch), _) => {
                // Healthy (or not readable): no row at all. Parts set aside: a
                // pill that opens the list, with an (i) saying what they are.
                let broken = ch.broken_parts.filter(|n| *n > 0);
                col = col
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(ui::database_logo("clickhouse", 14.))
                            .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(theme.muted_foreground).child(format!("ClickHouse {}", ch.version))),
                    )
                    .child(small_fact(theme, t!("Size"), if ch.uncompressed_bytes > ch.disk_bytes {
                        t!("{size} on disk ({uncompressed} before compression)", size = bytes_label(ch.disk_bytes), uncompressed = bytes_label(ch.uncompressed_bytes))
                    } else {
                        t!("{size} on disk", size = bytes_label(ch.disk_bytes))
                    }))
                    .child(small_fact(theme, t!("Telemetry history"), t!("{count} values, {size}", count = count_label(ch.rows), size = bytes_label(ch.disk_bytes))))
                    .children(match (ch.first_ms, ch.last_ms) {
                        (Some(a), Some(b)) => Some(period_fact(theme, "ch", a, b)),
                        _ => None,
                    })
                    .when(ch.invalid_rows > 0, |c| {
                        c.child(div().pl(px(136.)).text_size(px(13.)).text_color(theme.muted_foreground).child(t!("{count} values with no valid time", count = count_label(ch.invalid_rows))))
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_sm()
                            .child(div().w_32().flex_shrink_0().text_color(theme.muted_foreground).child(t!("Kept for")))
                            .child(div().flex_1().child(match ch.ttl_days {
                                Some(d) => t!("{n} days", n = d),
                                None => t!("forever").into(),
                            }))
                            .when_some(actions.set_limit.clone(), |r, f| r.child(crate::ui::button("history-limit").outline().label(t!("Set a limit")).on_click(move |_, _, cx| f(cx)))),
                    )
                    .when_some(broken, |c, n| {
                        let open = actions.broken_parts.clone();
                        c.child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .text_sm()
                                .child(div().w_32().flex_shrink_0().text_color(theme.muted_foreground).child(t!("Health")))
                                .child(
                                    div()
                                        .id("broken-parts")
                                        .when(open.is_some(), |d| d.cursor_pointer())
                                        .child(ui::pill(theme, Tone::Warn, if n == 1 { t!("1 damaged part set aside ›").to_string() } else { t!("{n} damaged parts set aside ›", n = n) }))
                                        .when_some(open, |d, f| d.on_click(move |_, _, cx| f(cx))),
                                )
                                .child(ui::info(
                                    "broken-help".into(),
                                    t!("After an unclean stop (a power cut, a full disk) ClickHouse moves parts of the history it cannot read aside. They are kept, not deleted, but their readings are missing from the history until restored. Open the list to try to restore them or delete them.").into(),
                                )),
                        )
                    });
                if !ch.months.is_empty() {
                    col = col.child(div().pt_1().text_size(px(13.)).text_color(theme.muted_foreground).child(t!("History by month")));
                    let max = ch.months.iter().map(|(_, b)| *b).max().unwrap_or(1).max(1);
                    let this_month = chrono::Local::now().format("%Y%m").to_string();
                    for (p, b) in ch.months.iter().take(3) {
                        let label = if p.trim_matches('\'') == this_month { t!("{month} so far", month = month_label(p)) } else { month_label(p) };
                        col = col.child(table_row(theme, label, String::new(), *b as f32 / max as f32, bytes_label(*b)));
                    }
                    let older: Vec<&(String, u64)> = ch.months.iter().skip(3).collect();
                    if !older.is_empty() {
                        let bytes: u64 = older.iter().map(|(_, b)| *b).sum();
                        col = col.child(table_row(theme, t!("Older").into(), t!("{n} months", n = older.len()), bytes as f32 / max as f32, bytes_label(bytes)));
                    }
                }
            }
            (None, Some(e)) => col = col.child(ui::outcome(theme, Tone::Warn, t!("Could not read ClickHouse: {error}", error = e))),
            (None, None) => {}
        }
        col
    });
    panel.child(h_flex().pt_2().gap_8().items_start().flex_wrap().child(pg_col).children(ch_col))
    }

#[cfg(test)]
mod reopen_tests {
    use super::{record_key, take_kept, InstallationRecord, Kept, Snapshot};

    fn kept(record: Option<&InstallationRecord>) -> Kept {
        Kept { record: record_key(record), snapshot: Some(Snapshot::default()), shown_version: None, gateway: None, db: None, db_read_at: None, found: None, looked: Vec::new() }
    }

    /// Cold start: nothing read in this run, the loading skeleton.
    #[test]
    fn a_cold_start_has_nothing_to_draw() {
        assert!(take_kept(&mut None, None).is_none());
    }

    /// A window opened again: Status draws what it read, at once, once.
    #[test]
    fn a_reopened_window_draws_what_was_read() {
        let mut slot = Some(kept(None));
        assert!(take_kept(&mut slot, None).is_some_and(|k| k.snapshot.is_some()));
        assert!(slot.is_none());
    }

    /// The installation changed meanwhile (set up, migrated): read afresh.
    #[test]
    fn another_installation_is_read_afresh() {
        let mut k = kept(None);
        k.record = "{\"other\":1}".into();
        assert!(take_kept(&mut Some(k), None).is_none());
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_docker_stack_with_nothing_up_offers_start() {
        let r = super::running_of(false, &[], true).expect("Docker: Start offered");
        assert!(!r.serving && !r.any_up);
        assert!(super::running_of(false, &[], false).is_none());
        let r = super::running_of(false, &[true, false], false).unwrap();
        assert!(r.any_up && !r.serving);
    }
    use super::{Tone, overall_state};

    const APP: &str = "sentient.service";
    const PG: &str = "postgresql.service";
    const CH: &str = "clickhouse-server.service";

    #[test]
    fn stopped_sentient_with_its_database_up_reads_stopped() {
        // The owner's screen: SENTIENT stopped, PostgreSQL running.
        let (text, tone) = overall_state(false, &[(APP, false, false), (PG, true, false)], None);
        assert_eq!(text, "SENTIENT is stopped");
        assert!(matches!(tone, Tone::Bad));
        assert_eq!(overall_state(false, &[(APP, false, false), (PG, false, false)], None).0, "SENTIENT is stopped");
    }

    #[test]
    fn partly_running_only_when_sentient_runs_and_a_database_is_down() {
        assert_eq!(overall_state(true, &[(APP, true, false), (PG, true, false), (CH, false, false)], None).0, "Partly running");
        assert_eq!(overall_state(false, &[(APP, true, false), (PG, false, false)], None).0, "Partly running");
        assert_eq!(overall_state(true, &[(APP, true, false), (PG, true, false), (CH, true, false)], None).0, "SENTIENT is running");
        // A stopped gateway container is not SENTIENT's database.
        assert_eq!(overall_state(true, &[("sentient", true, false), ("sentient-postgres", true, false), ("st-gateway", false, false)], None).0, "SENTIENT is running");
    }

    #[test]
    fn starting_only_during_our_start() {
        assert_eq!(overall_state(false, &[(APP, false, false), (PG, true, false)], Some("start")).0, "Starting");
        assert_eq!(overall_state(true, &[(APP, true, false), (PG, true, false)], Some("stop")).0, "Stopping");
        // Its service runs but does not answer, without a start of ours.
        assert_eq!(overall_state(false, &[(APP, true, false), (PG, true, false)], None).0, "SENTIENT does not answer yet");
        assert_eq!(overall_state(false, &[("SentientServer", false, true), ("sentient-postgresql", true, false)], None).0, "SENTIENT is starting with Windows");
    }
}
