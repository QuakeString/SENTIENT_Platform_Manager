// Copyright © 2016-2026 The SENTIENT Authors

//! The Platform Manager window and its background part in the app
//! (crate::background, crate::tray).
//!
//! With the tray on, the app keeps running when the window closes: the tray
//! opens it again, and the instances are checked every few minutes (a
//! server that stops answering, SENTIENT stopping or running again) into
//! the bell, with a desktop notification while no window is open. Closing
//! the window while a job runs minimizes it instead, so the job's progress
//! is not lost (GPUI cannot hide a window). With the tray off, or "Closing
//! the window quits", closing quits as before.

use std::collections::HashMap;
use std::time::Duration;

use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui_kit::*;

use crate::background::{Command, Prefs};
use crate::manager::Manager;

/// How often the menu's notifications, instances and state are read again.
const TRAY_EVERY: Duration = Duration::from_secs(15);
/// How often the instances are checked for the bell.
const CHECK_EVERY: Duration = Duration::from_secs(300);
/// …and while one of them has a problem, to see it end soon.
const PROBLEM_CHECK_EVERY: Duration = Duration::from_secs(60);

struct Bg {
    prefs: Prefs,
    tray: Option<crate::tray::Tray>,
    tx: UnboundedSender<Command>,
    manager: Option<WeakEntity<Manager>>,
    window: Option<AnyWindowHandle>,
    options: fn(&mut App) -> WindowOptions,
    /// An unelevated tray started its elevated copy at this time and waits
    /// for it to take over; requests that come meanwhile wait in `queued`.
    takeover_since: Option<std::time::Instant>,
    queued: Vec<String>,
}

/// How long a started elevated copy has to take over before another click
/// starts a new one (the UAC prompt may sit unanswered).
const TAKEOVER_WAIT: Duration = Duration::from_secs(30);

/// A click on an unelevated tray that needs the elevated copy: start one,
/// or, while one is on its way, keep the request for it.
#[derive(Debug, PartialEq)]
enum Click {
    Launch,
    Queue,
}

fn tray_click(pending_for: Option<Duration>) -> Click {
    match pending_for {
        Some(d) if d < TAKEOVER_WAIT => Click::Queue,
        _ => Click::Launch,
    }
}

impl Global for Bg {}

/// What the background checks see now, per instance (None: this computer):
/// name, colour, and the problem while there is one. The bell and the tray
/// list problems as conditions (not clearable; gone when it runs again).
#[derive(Default)]
struct Health(HashMap<Option<String>, (String, String, Seen)>);

impl Global for Health {}

/// Whether SENTIENT runs on that instance (None: this computer) as the
/// last check found; None when not checked or the server did not answer.
pub fn serving(inst: Option<&str>, cx: &App) -> Option<bool> {
    let h = cx.try_global::<Health>()?;
    match h.0.get(&inst.map(str::to_string))?.2 {
        Seen::Running => Some(true),
        Seen::Stopped => Some(false),
        Seen::NoAnswer => None,
    }
}

/// A problem the checks found: instance, its name and colour, and whether
/// the server does not answer (else SENTIENT is stopped).
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub instance: Option<String>,
    pub name: String,
    pub color: String,
    pub no_answer: bool,
}

impl Problem {
    pub fn title(&self) -> &'static str {
        if self.no_answer { t!("The server does not answer") } else { t!("SENTIENT stopped") }
    }

    pub fn detail(&self) -> String {
        let on = if self.instance.is_none() { t!("this computer").to_string() } else { self.name.clone() };
        if self.no_answer { t!("{name} could not be reached over SSH.", name = self.name) } else { t!("SENTIENT on {name} does not answer on its web port.", name = on) }
    }
}

/// The problems now, this computer first.
pub fn problems(cx: &App) -> Vec<Problem> {
    let Some(h) = cx.try_global::<Health>() else { return Vec::new() };
    let mut v: Vec<Problem> = h
        .0
        .iter()
        .filter(|(_, (_, _, s))| *s != Seen::Running)
        .map(|(id, (name, color, s))| Problem { instance: id.clone(), name: name.clone(), color: color.clone(), no_answer: *s == Seen::NoAnswer })
        .collect();
    v.sort_by(|a, b| a.instance.is_some().cmp(&b.instance.is_some()).then(a.name.cmp(&b.name)));
    v
}

/// The background part runs (the tray is up and closing does not quit).
fn keeps_running(cx: &App) -> bool {
    cx.try_global::<Bg>().is_some_and(|b| b.has_tray() && !b.prefs.close_quits)
}

impl Bg {
    /// The tray is up, or (reopen tests, a debug build under Xvfb with no
    /// desktop tray) SPM_DEBUG_FAKE_TRAY behaves as if it were: closing
    /// the window keeps the app running, and the test opens it again with
    /// the tray icon's own command (crate::background::listen, `toggle`).
    fn has_tray(&self) -> bool {
        self.tray.is_some() || (cfg!(debug_assertions) && std::env::var_os("SPM_DEBUG_FAKE_TRAY").is_some())
    }
}

/// Start the manager: the background part when the tray is on, and the
/// window unless started with `--background`.
pub fn start(options: fn(&mut App) -> WindowOptions, open_window: bool, request: String, cx: &mut App) {
    // GPUI quits by itself when the last window closes (Linux, Windows);
    // here closing the window keeps the tray, so quitting is ours alone
    // (on_window_closed below, Exit).
    cx.set_quit_mode(QuitMode::Explicit);
    let prefs = Prefs::load();
    let (tx, mut rx) = unbounded::<Command>();
    crate::timing::mark("bg-start");
    let tray = if prefs.show_tray {
        crate::background::listen(tx.clone());
        crate::timing::mark("bg-listening");
        let t = crate::tray::spawn(tx.clone(), crate::tray::Model::read(None));
        crate::timing::mark("bg-tray-up");
        t
    } else {
        None
    };
    let running = tray.is_some();
    cx.set_global(Bg { prefs, tray, tx, manager: None, window: None, options, takeover_since: None, queued: Vec::new() });
    // The bell's strip lives as long as the app (jobs survive a closed window).
    crate::manager::strip::install(cx);
    // Screens: problems as the checks would find them.
    #[cfg(debug_assertions)]
    if std::env::var_os("SPM_DEBUG_PROBLEMS").is_some() {
        let mut h = HashMap::new();
        h.insert(Some("plantb".to_string()), ("Plant B server".to_string(), "#6b4fa0".to_string(), Seen::NoAnswer));
        h.insert(None, (t!("This computer").to_string(), crate::remote::LOCAL_COLOR.to_string(), Seen::Stopped));
        cx.set_global(Health(h));
    }

    cx.spawn(async move |cx| {
        while let Some(cmd) = rx.next().await {
            cx.update(|cx| handle(cmd, cx));
        }
    })
    .detach();

    // Start at sign-in as set: the entry is written (or removed) on every
    // start, so a default ON, an update, or a removed file never leaves the
    // switch ON without it (rc12-19: ON by default, no entry).
    {
        let on = cx.global::<Bg>().prefs.start_at_signin && cx.global::<Bg>().prefs.show_tray;
        std::thread::spawn(move || {
            if let Err(e) = crate::background::set_autostart(on) {
                crate::maintenance_ops::log_line(&format!("Start at sign-in could not be set: {e}"));
                eprintln!("Start at sign-in could not be set: {e}");
            }
        });
    }
    // Started at sign-in before the desktop's tray is up: wait for it
    // (every 3 s for 2 minutes) without a window; only then fall back to
    // the window.
    let wait_for_tray = !open_window && !running && cx.global::<Bg>().prefs.show_tray;
    if wait_for_tray {
        crate::maintenance_ops::log_line("Started in the background; no tray yet, waiting for the desktop's");
        let tx = cx.global::<Bg>().tx.clone();
        cx.spawn(async move |cx| {
            for _ in 0..40 {
                cx.background_executor().timer(std::time::Duration::from_secs(3)).await;
                let up = cx.update(|cx| {
                    if cx.global::<Bg>().tray.is_some() {
                        return true;
                    }
                    let Some(tray) = crate::tray::spawn(tx.clone(), crate::tray::Model::read(None)) else { return false };
                    cx.global_mut::<Bg>().tray = Some(tray);
                    crate::maintenance_ops::log_line("The tray is up");
                    refresh_tray(cx);
                    check_instances(cx);
                    true
                });
                if up {
                    return;
                }
            }
            cx.update(|cx| {
                crate::maintenance_ops::log_line("No tray after 2 minutes: opening the window");
                show(cx);
            });
        })
        .detach();
    } else if open_window || !running {
        show(cx);
        if let Some(a) = request.strip_prefix("action ") {
            act(a, cx);
        }
    }
    if running {
        refresh_tray(cx);
        check_instances(cx);
    }
    cx.on_window_closed(|cx, _| {
        if let Some(b) = cx.try_global::<Bg>() {
            if b.window.is_some_and(|w| !cx.windows().iter().any(|x| x.window_id() == w.window_id())) {
                cx.global_mut::<Bg>().window = None;
                cx.global_mut::<Bg>().manager = None;
            }
        }
        if cx.windows().is_empty() && !keeps_running(cx) {
            crate::maintenance_ops::log_line("The window closed and there is no tray: quitting");
            crate::background::release();
            cx.quit();
        }
    })
    .detach();
}

/// The request an unelevated tray hands to its elevated copy for `cmd`
/// (Windows: the window and every action run elevated). None: the tray
/// does it itself.
fn needs_elevated_copy(cmd: &Command, admin: bool, window_needs_admin: bool) -> Option<String> {
    if admin || !window_needs_admin {
        return None;
    }
    match cmd {
        Command::Show | Command::Toggle => Some("show".into()),
        Command::Action(a) => Some(format!("action {a}")),
        Command::Exit | Command::Handover | Command::TakeoverDeclined => None,
    }
}

/// Start the elevated copy (one UAC prompt) that takes over with `request`.
/// Declined: the tray stays as it is, and says so in its log.
fn hand_over(request: String, tx: UnboundedSender<Command>) {
    std::thread::spawn(move || {
        let args = vec!["--manager".to_string(), "--takeover".to_string(), "--request".to_string(), request];
        if !crate::elevate::relaunch_elevated(&args) {
            crate::maintenance_ops::log_line("Administrator rights were not given: the window stays closed");
            let _ = tx.unbounded_send(Command::TakeoverDeclined);
        }
    });
}

fn handle(cmd: Command, cx: &mut App) {
    if let Some(request) = needs_elevated_copy(&cmd, crate::elevate::is_admin(), cfg!(windows)) {
        let b = cx.global_mut::<Bg>();
        match tray_click(b.takeover_since.map(|t| t.elapsed())) {
            Click::Launch => {
                b.takeover_since = Some(std::time::Instant::now());
                b.queued.clear();
                hand_over(request, b.tx.clone());
            }
            // One elevated copy is on its way: it gets this request too.
            Click::Queue => {
                if !b.queued.contains(&request) {
                    b.queued.push(request);
                }
            }
        }
        return;
    }
    match cmd {
        Command::TakeoverDeclined => {
            let b = cx.global_mut::<Bg>();
            b.takeover_since = None;
            b.queued.clear();
        }
        Command::Handover => {
            // The elevated copy is the one copy from now on. Requests clicked
            // while it was on its way follow it once it listens.
            crate::maintenance_ops::log_line("Handing over to the elevated Platform Manager");
            crate::background::release();
            let queued = std::mem::take(&mut cx.global_mut::<Bg>().queued);
            cx.global_mut::<Bg>().tray = None;
            cx.spawn(async move |cx| {
                if !queued.is_empty() {
                    cx.background_executor()
                        .spawn(async move {
                            let up = sentient_installer_core::stack_order::wait_until(15, || crate::background::running() == Some(true));
                            if up {
                                for r in &queued {
                                    let _ = crate::background::forward(r);
                                }
                            }
                        })
                        .await;
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        }
        Command::Show => show(cx),
        Command::Toggle => {
            if let Some(w) = cx.global::<Bg>().window {
                // Open: close it (the tray stays); a running job keeps it, minimized.
                let _ = w.update(cx, |_, window, cx| {
                    if crate::manager::strip::busy(cx) {
                        window.minimize_window();
                    } else {
                        window.remove_window();
                    }
                });
            } else {
                show(cx);
            }
        }
        Command::Action(a) => {
            show(cx);
            act(&a, cx);
        }
        Command::Exit => {
            crate::background::release();
            cx.quit();
        }
    }
}

/// Open the window, or bring it to the front.
fn show(cx: &mut App) {
    if let Some(w) = cx.global::<Bg>().window {
        if w.update(cx, |_, window, _| window.activate_window()).is_ok() {
            return;
        }
    }
    crate::timing::mark("show-window");
    let options = (cx.global::<Bg>().options)(cx);
    crate::timing::mark("window-options");
    let Ok((handle, manager)) = crate::open_manager_window(options, cx) else { return };
    let b = cx.global_mut::<Bg>();
    b.window = Some(handle);
    b.manager = Some(manager.downgrade());
    // Closing: quits when asked to; with a job running only minimizes.
    let _ = handle.update(cx, |_, window, cx| {
        window.on_window_should_close(cx, |window, cx| {
            if cx.try_global::<Bg>().is_some_and(|b| b.prefs.close_quits || !b.has_tray()) {
                return true;
            }
            if crate::manager::strip::busy(cx) {
                window.minimize_window();
                return false;
            }
            true
        });
    });
}

fn act(action: &str, cx: &mut App) {
    let Some(m) = cx.global::<Bg>().manager.as_ref().and_then(|m| m.upgrade()) else { return };
    let action = action.to_string();
    m.update(cx, |m, cx| m.act(&action, cx));
}

/// The preferences changed (About): save, start or stop at sign-in, and
/// put the tray up or take it down now.
pub fn set_prefs(prefs: Prefs, cx: &mut App) -> Result<(), String> {
    prefs.save()?;
    crate::background::set_autostart(prefs.start_at_signin && prefs.show_tray)?;
    let Some(b) = cx.try_global::<Bg>() else { return Ok(()) };
    let had = b.tray.is_some();
    let tx = b.tx.clone();
    if prefs.show_tray && !had {
        crate::background::listen(tx.clone());
        let tray = crate::tray::spawn(tx, crate::tray::Model::read(None));
        let up = tray.is_some();
        cx.global_mut::<Bg>().tray = tray;
        if up {
            refresh_tray(cx);
            check_instances(cx);
        }
    } else if !prefs.show_tray && had {
        cx.global_mut::<Bg>().tray = None;
        crate::background::release();
    }
    cx.global_mut::<Bg>().prefs = prefs;
    Ok(())
}

pub fn prefs(cx: &App) -> Prefs {
    cx.try_global::<Bg>().map(|b| b.prefs.clone()).unwrap_or_else(Prefs::load)
}

/// The tray is up (About shows when the desktop has none).
pub fn tray_up(cx: &App) -> bool {
    cx.try_global::<Bg>().is_some_and(|b| b.tray.is_some())
}

/// This computer's SENTIENT for the menu: None when not installed.
fn local_state() -> Option<bool> {
    let record = crate::installation::InstallationRecord::load()?;
    // A read: SENTIENT's stopped WSL distro stays stopped (Windows).
    Some(sentient_installer_core::distro::idle::reading(|| record.platform().snapshot().serving))
}

fn refresh_tray(cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            let mut model = cx.background_executor().spawn(async { crate::tray::Model::read(local_state()) }).await;
            let alive = cx.update(|cx| match cx.try_global::<Bg>().and_then(|b| b.tray.as_ref()) {
                Some(t) => {
                    model.conditions = problems(cx).into_iter().map(|p| (p.instance.clone().unwrap_or_default(), format!("{}: {}", p.name, p.title()))).collect();
                    t.update(model);
                    true
                }
                None => false,
            });
            if !alive {
                break;
            }
            cx.background_executor().timer(TRAY_EVERY).await;
        }
    })
    .detach();
}

/// What a check found for one instance.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Seen {
    Running,
    Stopped,
    NoAnswer,
}

/// Check every instance now and then; a change goes to the bell (and the
/// desktop's notifications while no window is open). The first reading is
/// only remembered.
fn check_instances(cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut last: HashMap<Option<String>, Seen> = HashMap::new();
        #[allow(unused_mut)]
        let mut first = Duration::from_secs(60);
        #[cfg(debug_assertions)]
        if let Some(s) = std::env::var("SPM_DEBUG_CHECK_EVERY").ok().and_then(|v| v.parse().ok()) {
            first = Duration::from_secs(s);
        }
        cx.background_executor().timer(first).await;
        loop {
            let found = cx
                .background_executor()
                .spawn(async {
                    let mut v: Vec<(Option<(String, String, String)>, Seen)> = Vec::new();
                    if let Some(running) = local_state() {
                        v.push((None, if running { Seen::Running } else { Seen::Stopped }));
                    }
                    for inst in crate::remote::load() {
                        use crate::manager::server_card::{self as sc, Power};
                        // Restarting or shutting down from the Server card:
                        // not answering (and SENTIENT stopped meanwhile) is
                        // expected, no alarm; its last state stays, so no
                        // "answers again" line either once it is back.
                        if matches!(sc::power_state(&inst.id), Some(Power::Restarting | Power::ShuttingDown)) {
                            continue;
                        }
                        // The Instances cards' reading when it is recent (one
                        // request per server, crate::remote::status_cache).
                        let status = crate::remote::status_cache::fetch(&inst, Duration::from_secs(30));
                        // Shut down from here: off is not a problem; once it
                        // answers it is on again.
                        if sc::power_state(&inst.id) == Some(Power::Off) {
                            if status.is_err() {
                                continue;
                            }
                            sc::answered(&inst.id);
                        }
                        let seen = match status {
                            Ok(s) if !s.installed => continue,
                            Ok(s) if s.serving => Seen::Running,
                            Ok(_) => Seen::Stopped,
                            Err(e) if crate::remote::needs_setup(&e) || e == crate::remote::NOT_ADDED => continue,
                            Err(_) => Seen::NoAnswer,
                        };
                        v.push((Some((inst.id.clone(), inst.name.clone(), inst.color.clone())), seen));
                    }
                    v
                })
                .await;
            let alive = cx.update(|cx| {
                if !keeps_running(cx) {
                    return false;
                }
                let mut health = HashMap::new();
                for (inst, seen) in found {
                    let key = inst.as_ref().map(|i| i.0.clone());
                    let name = inst.as_ref().map(|i| i.1.clone()).unwrap_or_else(|| t!("This computer").into());
                    let color = inst.as_ref().map(|i| i.2.clone()).unwrap_or_else(|| crate::remote::LOCAL_COLOR.into());
                    health.insert(key.clone(), (name.clone(), color, seen));
                    let before = last.insert(key, seen);
                    // Once when a problem starts, once when it ends: plain
                    // lines in the bell (clearing one does not bring it back);
                    // the live state is the tray's and the pages'.
                    if let Some(note) = transition(before, seen, &name, inst.is_none()) {
                        if note.failed && cx.global::<Bg>().window.is_none() {
                            desktop_notification(&format!("{name}: {}", note.title), &note.detail);
                        }
                        crate::manager::strip::push_condition(inst, note.failed, note.title, note.detail, cx);
                    }
                }
                cx.set_global(Health(health));
                cx.refresh_windows();
                true
            });
            if !alive {
                break;
            }
            // Every minute while something is wrong, else every five; at once
            // when a job ended (request_check).
            let mut wait = if last.values().any(|s| *s != Seen::Running) { PROBLEM_CHECK_EVERY } else { CHECK_EVERY };
            // Screens of real checker events: a short interval.
            #[cfg(debug_assertions)]
            if let Some(s) = std::env::var("SPM_DEBUG_CHECK_EVERY").ok().and_then(|v| v.parse().ok()) {
                wait = Duration::from_secs(s);
            }
            let mut waited = Duration::ZERO;
            while waited < wait && !RECHECK.swap(false, std::sync::atomic::Ordering::Relaxed) {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                waited += Duration::from_secs(2);
            }
        }
    })
    .detach();
}

/// Check the instances again now (a job ended: a migration, an update, a
/// takeover may have changed what runs where).
pub fn request_check() {
    RECHECK.store(true, std::sync::atomic::Ordering::Relaxed);
}

static RECHECK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What the bell says when an instance's state changes: nothing for the
/// first reading or no change.
#[derive(Debug, PartialEq)]
struct Note {
    failed: bool,
    title: String,
    detail: String,
}

/// `local`: the instance is this computer (`name` is then "This computer").
fn transition(before: Option<Seen>, now: Seen, name: &str, local: bool) -> Option<Note> {
    let before = before.filter(|b| *b != now)?;
    let on = if local { t!("this computer").to_string() } else { name.to_string() };
    Some(match now {
        Seen::Stopped => Note { failed: true, title: t!("SENTIENT stopped").into(), detail: t!("SENTIENT on {name} does not answer on its web port.", name = on) },
        Seen::NoAnswer => Note { failed: true, title: t!("The server does not answer").into(), detail: t!("{name} could not be reached over SSH.", name = name) },
        Seen::Running if before == Seen::NoAnswer => Note { failed: false, title: t!("The server answers again").into(), detail: t!("{name} is reachable again; SENTIENT runs.", name = name) },
        Seen::Running => Note { failed: false, title: t!("SENTIENT answers again").into(), detail: t!("SENTIENT on {name} answers again.", name = on) },
    })
}

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui's own `test` attribute would shadow the standard one.
    use super::{Click, Seen, TAKEOVER_WAIT, needs_elevated_copy, transition, tray_click};
    use std::time::Duration;

    /// Two quick clicks: the first starts the elevated copy, the next ones
    /// wait for it; after the wait (the prompt left unanswered) a click
    /// starts a new one.
    #[test]
    fn a_second_click_waits_for_the_coming_copy() {
        assert_eq!(tray_click(None), Click::Launch);
        assert_eq!(tray_click(Some(Duration::from_millis(300))), Click::Queue);
        assert_eq!(tray_click(Some(TAKEOVER_WAIT - Duration::from_secs(1))), Click::Queue);
        assert_eq!(tray_click(Some(TAKEOVER_WAIT)), Click::Launch);
    }
    use crate::background::Command;

    /// An unelevated Windows tray hands the window and actions to an
    /// elevated copy; Exit and a handover it does itself; elsewhere, or
    /// elevated, it does everything itself.
    #[test]
    fn the_tray_hands_window_and_actions_to_an_elevated_copy() {
        assert_eq!(needs_elevated_copy(&Command::Show, false, true).as_deref(), Some("show"));
        assert_eq!(needs_elevated_copy(&Command::Toggle, false, true).as_deref(), Some("show"));
        assert_eq!(needs_elevated_copy(&Command::Action("control:stop".into()), false, true).as_deref(), Some("action control:stop"));
        assert_eq!(needs_elevated_copy(&Command::Exit, false, true), None);
        assert_eq!(needs_elevated_copy(&Command::Handover, false, true), None);
        assert_eq!(needs_elevated_copy(&Command::Show, true, true), None);
        assert_eq!(needs_elevated_copy(&Command::Show, true, false), None);
    }

    /// A problem is raised once and cleared once; a first reading or the
    /// same state again says nothing.
    #[test]
    fn a_problem_is_raised_and_cleared() {
        assert_eq!(transition(None, Seen::Stopped, "NORTHWIND", false), None);
        let raised = transition(Some(Seen::Running), Seen::Stopped, "NORTHWIND", false).unwrap();
        assert!(raised.failed && raised.title == "SENTIENT stopped");
        assert_eq!(transition(Some(Seen::Stopped), Seen::Stopped, "NORTHWIND", false), None);
        let cleared = transition(Some(Seen::Stopped), Seen::Running, "NORTHWIND", false).unwrap();
        assert!(!cleared.failed && cleared.title == "SENTIENT answers again");
        assert_eq!(transition(Some(Seen::NoAnswer), Seen::Running, "NORTHWIND", false).unwrap().title, "The server answers again");
        assert!(transition(Some(Seen::Running), Seen::Stopped, "This computer", true).unwrap().detail.contains("on this computer"));
    }
}

pub(crate) fn desktop_notification(summary: &str, body: &str) {
    #[cfg(target_os = "linux")]
    {
        let _ = notify_rust::Notification::new().appname("SENTIENT Platform Manager").icon("sentient-platform-manager").summary(summary).body(body).show();
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Windows: the tray's tooltip carries the count; toasts follow.
        let _ = (summary, body);
    }
}
