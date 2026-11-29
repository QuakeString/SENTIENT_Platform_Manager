// Copyright © 2016-2026 The SENTIENT Authors

//! Every long job's steps, declared before it starts (`Progress::Plan`):
//! the job view (crate::manager::jobview) shows them all from its first
//! frame. One place for the window (`Job::set_plan`) and for the agent on
//! a server or a root job (`--job`, crate::headless), so both list the same
//! steps. Each step names the engine's own step that starts it (`when`);
//! the engine's steps inside it show under it while it runs.
//!
//! tests/layout/jobview.sh checks that every long job declares its steps.

use sentient_backup_core::restore_scope::Scope;
use sentient_installer_core::distro::move_data::{Move, Overview, Store};
use sentient_installer_core::progress::PlanStep;

use crate::backups::{self, BackupPrefs, History, Preset};
use crate::installation::{Engine, InstallationRecord};
use crate::restore_flow as rf;

/// What a plan depends on about the installation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shape {
    pub docker: bool,
    pub windows: bool,
}

impl Shape {
    pub fn of(record: &InstallationRecord) -> Self {
        Self { docker: record.engine == Engine::Docker, windows: cfg!(windows) }
    }
}

/// A step shown as `shown` (in the window's language) that a Step named
/// `name` starts: the English the work sends, so a job's steps match its
/// plan whatever language either side shows.
fn step(name: &str, shown: impl Into<String>) -> PlanStep {
    PlanStep::new(shown).also(&[name])
}

/// [`PlanStep::when`], adding to the step names it already matches.
trait Also {
    fn also(self, starts: &[&str]) -> Self;
}

impl Also for PlanStep {
    fn also(mut self, starts: &[&str]) -> Self {
        self.when.extend(starts.iter().map(|s| s.to_string()));
        self
    }
}

/// The first step of a job on a server: reaching it and its agent.
pub const CONNECT: &str = "Connect to the server";

pub fn connect() -> PlanStep {
    step(CONNECT, t!("Connect to the server")).detail(t!("SSH, and the Platform Manager there brought up to date")).weight(0.5)
}

/// A backup with the saved settings (`backups::run`).
pub fn backup(prefs: &BackupPrefs, automatic: bool, encrypted: bool) -> Vec<PlanStep> {
    let mut v = vec![step("Connect to the database", t!("Connect to the database")).detail(t!("Reads what there is to back up")).also(&[backups::STEP_WRITE, "Connecting and inspecting"]).weight(0.5)];
    v.push(step("Dump the database", t!("Dump the database")).detail(if prefs.preset == Preset::Configuration { "Configuration only" } else { "Devices, dashboards, users, alarms and settings" }).also(&["Dumping database"]).weight(4.));
    if prefs.preset == Preset::Everything && prefs.history != History::None {
        let what = match prefs.history {
            History::LastDays(d) => t!("The last {days} days", days = d),
            _ => t!("All of it").into(),
        };
        v.push(step("Copy the telemetry history", t!("Copy the telemetry history")).detail(what).also(&["Exporting telemetry", "Exporting ClickHouse telemetry"]).weight(4.));
    }
    if prefs.preset == Preset::Everything {
        v.push(step("Archive the file stores", t!("Archive the file stores")).detail(t!("Reports and version control")).also(&["Archiving file store"]));
    }
    let mut how = vec![t!("Compressed").to_string()];
    if prefs.part_gb > 0 {
        how.push(t!("split over {size} GB", size = prefs.part_gb));
    }
    if encrypted {
        how.push(t!("encrypted").into());
    }
    v.push(step("Write the backup file", t!("Write the backup file")).detail(how.join(", ")).also(&["Writing manifest and archive"]).weight(2.));
    v.push(step("Read the file back to check it", t!("Read the file back to check it")).detail(t!("SHA-256 of every part")).also(&[backups::STEP_CHECK]).weight(2.));
    if let Some(to) = &prefs.copy_to {
        v.push(step("Copy it to the second location", t!("Copy it to the second location")).detail(to.display().to_string()).also(&[backups::STEP_COPY]));
    }
    if automatic {
        v.push(step("Remove older automatic backups", t!("Remove older automatic backups")).detail(t!("Keeps the newest {count}", count = prefs.keep.max(1))).also(&[backups::STEP_PRUNE]).weight(0.5));
    }
    v
}

/// A backup into one file (`backup <file>`, the engine's own steps).
pub fn backup_file() -> Vec<PlanStep> {
    vec![
        step("Connect to the database", t!("Connect to the database")).also(&["Connecting and inspecting"]).weight(0.5),
        step("Dump the database", t!("Dump the database")).also(&["Dumping database"]).weight(4.),
        step("Copy the telemetry history", t!("Copy the telemetry history")).also(&["Exporting telemetry", "Exporting ClickHouse telemetry"]).weight(4.),
        step("Archive the file stores", t!("Archive the file stores")).also(&["Archiving file store"]),
        step("Write the backup file", t!("Write the backup file")).also(&["Writing manifest and archive"]).weight(2.),
    ]
}

/// A restore (crate::restore_flow::run), as its request asks.
pub fn restore(req: &rf::Request) -> Vec<PlanStep> {
    let file = req.file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    rf::planned_steps(req)
        .into_iter()
        .map(|name| {
            let n = req.use_from_backup.len();
            let (shown, detail, weight) = match name.as_str() {
                rf::STEP_SAFETY => (t!("Backing up the current data").to_string(), t!("Everything, before anything changes").to_string(), 3.),
                rf::STEP_CHECK => (t!("Checking the backup file and its passphrase").to_string(), file.clone(), 1.),
                rf::STEP_RESTORE => (
                    t!("Restoring the backup beside the live data (and converting it)").to_string(),
                    if req.scope == Scope::Configuration { t!("Configuration only").into() } else { t!("PostgreSQL, telemetry and file stores").into() },
                    5.,
                ),
                rf::STEP_INTO_LIVE => (t!("Adding the backup's telemetry to the running data").to_string(), req.scope.label(), 5.),
                rf::STEP_KEEP => (t!("Carrying this server's telemetry into the restored data").to_string(), t!("This server's telemetry stays").into(), 2.),
                rf::STEP_SCHEMA => (t!("Bringing the data up to this SENTIENT's schema").to_string(), String::new(), 1.),
                rf::STEP_SWITCH => (t!("Switching SENTIENT to the restored data and checking it answers").to_string(), t!("SENTIENT restarts on it; the previous data comes back if it does not answer").into(), 2.),
                rf::STEP_SETTINGS => (t!("Applying the settings taken from the backup").to_string(), if n == 1 { t!("1 setting").to_string() } else { t!("{n} settings", n = n) }, 1.),
                rf::STEP_DELETE => (t!("Deleting the data from before").to_string(), String::new(), 1.),
                _ => (name.clone(), String::new(), 1.),
            };
            step(&name, shown).detail(detail).weight(weight)
        })
        .collect()
}

/// An update of SENTIENT (crate::updating::run_to); `download`: the
/// release downloaded first (native).
pub fn update(shape: Shape, download: Option<&str>, to: Option<&str>) -> Vec<PlanStep> {
    let mut v = Vec::new();
    if shape.docker {
        v.push(step("Getting the new SENTIENT image", t!("Getting the new SENTIENT image")).detail(to.map(|t| format!("SENTIENT {t}")).unwrap_or_default()).weight(3.));
        v.push(step("Stopping SENTIENT", t!("Stopping SENTIENT")));
    } else {
        if let Some(d) = download {
            v.push(PlanStep::new(t!("Downloading SENTIENT {version}", version = d)).detail(t!("Checked against its SHA-256 and signature")).also(&["Downloading SENTIENT"]).weight(3.));
        }
        v.push(step("Unpacking the new SENTIENT", t!("Unpacking the new SENTIENT")).also(&["Unpacking"]));
        v.push(step("Stopping SENTIENT", t!("Stopping SENTIENT")).also(&["Stopping"]));
    }
    v.push(step("Checking the new version's database changes (dry run)", t!("Checking the new version's database changes (dry run)")).detail(t!("Nothing changes if they would fail")).weight(2.));
    v.push(step("Copying the database before the update", t!("Copying the database before the update")).detail(t!("Kept until the next update, to go back to")).also(&["Copying the database"]).weight(3.));
    if !shape.docker {
        v.push(step("Replacing the program files", t!("Replacing the program files")));
    }
    v.push(step("Applying the database changes", t!("Applying the database changes")).weight(2.));
    v.push(step("Starting SENTIENT", t!("Starting SENTIENT")).detail(t!("And checking it stays up")).also(&["Starting SENTIENT", "Checking SENTIENT stays up", "Waiting for SENTIENT"]).weight(2.));
    v
}

/// A Docker install moved to the release `to` (crate::updating::docker_step):
/// the update, the update then the new image tag, or the tag alone.
pub fn docker_to(shape: Shape, to: &str, how: crate::updating::DockerStep) -> Vec<PlanStep> {
    use crate::updating::DockerStep;
    let tag = PlanStep::new(t!("Setting the image tag to {tag}", tag = to)).detail(t!("The compose file names this release from now on")).also(&["Setting the image tag", "Tagging the image SENTIENT runs", "Writing "]);
    match how {
        DockerStep::Update | DockerStep::AlreadyRunning => update(shape, None, Some(to)),
        DockerStep::UpdateAndPin => {
            let mut v = update(shape, None, Some(to));
            v.push(tag);
            v
        }
        DockerStep::QuickPin => vec![
            tag,
            step("Starting SENTIENT", t!("Starting SENTIENT")).detail(t!("Under the new tag, and checking it stays up")).also(&["Starting SENTIENT", "Checking SENTIENT stays up", "Waiting for SENTIENT"]).weight(2.),
        ],
    }
}

/// Going back to the version the last update replaced.
pub fn rollback(shape: Shape) -> Vec<PlanStep> {
    vec![
        step("Stopping SENTIENT", t!("Stopping SENTIENT")).also(&["Stopping"]),
        if shape.docker { step("Putting the previous image back", t!("Putting the previous image back")) } else { step("Putting the previous program files back", t!("Putting the previous program files back")) },
        step("Putting the database from before the update back", t!("Putting the database from before the update back")).detail(t!("The one in use now is kept aside")).also(&["Putting the database from before the update back"]).weight(3.),
        step("Starting SENTIENT", t!("Starting SENTIENT")).also(&["Starting SENTIENT", "Checking SENTIENT stays up", "Waiting for SENTIENT"]).weight(2.),
    ]
}

/// The repair (crate::maintenance_ops::run_repair).
pub const STEP_REPAIR: &str = "Repairing SENTIENT";

pub fn repair(shape: Shape, clickhouse_wsl: bool) -> Vec<PlanStep> {
    let mut v = Vec::new();
    if shape.windows && !shape.docker && clickhouse_wsl {
        v.push(step("Making ClickHouse safe against unclean stops", t!("Making ClickHouse safe against unclean stops")).also(&["Stopping ClickHouse cleanly"]));
    }
    v.push(step(STEP_REPAIR, t!("Repairing SENTIENT")).detail(if shape.docker { t!("Its compose file written again, the containers started") } else { t!("Its service and configuration written again, then started") }).weight(4.));
    v.push(step("Restoring the Platform Manager", t!("Restoring the Platform Manager")).detail(t!("Its program, menu entry and operator screen")));
    v
}

/// The uninstall (crate::maintenance_ops::run_uninstall).
pub const STEP_UNINSTALL: &str = "Removing SENTIENT";

pub fn uninstall(keep_data: bool) -> Vec<PlanStep> {
    vec![
        step(STEP_UNINSTALL, t!("Removing SENTIENT")).detail(if keep_data { t!("The database is kept for a new install") } else { t!("With its database and telemetry") }).weight(4.),
        step("Removing SENTIENT's shortcuts", t!("Removing SENTIENT's shortcuts")).detail(t!("Menu entries, the operator screen and sign-in")),
    ]
}

/// The change of database type (crate::migration::run).
pub fn migration() -> Vec<PlanStep> {
    vec![
        step("A full backup, history included", t!("A full backup, history included")).also(&["Backing up"]).weight(3.),
        step("SENTIENT stops", t!("SENTIENT stops")).also(&["Stopping", "Preparing ClickHouse", "Preparing the database"]),
        step("SENTIENT starts on the new type", t!("SENTIENT starts on the new type")).also(&["Starting SENTIENT on"]).weight(2.),
        step("The history is copied month by month", t!("The history is copied month by month")).also(&["Copying the history"]).weight(4.),
    ]
}

/// Taking over a compose file someone else wrote (crate::adopt).
pub fn takeover() -> Vec<PlanStep> {
    vec![
        step("Writing the Platform Manager's compose file", t!("Writing the Platform Manager's compose file")).also(&["Writing the Platform Manager's compose file"]),
        step("Stopping SENTIENT", t!("Stopping SENTIENT")).detail(t!("Its containers are kept until the new ones answer")).also(&["Stopping SENTIENT"]),
        step("Starting SENTIENT from the Platform Manager's compose file", t!("Starting SENTIENT from the Platform Manager's compose file")).weight(3.),
        step("Saving the installation record", t!("Saving the installation record")).also(&["Looking at the instance again", "Checking the Platform Manager can reach", "Saving the installation record"]),
    ]
}

/// Moving data to other folders: (what is shown, the start of the engine
/// step that is it), in order.
pub fn move_steps(moves: &[Move], ov: Option<&Overview>, windows: bool) -> Vec<(String, String)> {
    let mut v = Vec::new();
    let stops = moves.iter().any(|m| m.store.stops());
    if windows {
        let to = moves.first().map(|m| m.to.clone()).unwrap_or_default();
        return vec![
            (t!("Stop the SENTIENT service").into(), "Stopping SENTIENT".into()),
            (t!("Shut down the WSL distribution sentient (wsl --terminate, as sentient-clickhouse)").into(), "Shutting down".into()),
            (t!("Copy ext4.vhdx to {folder} and compare SHA-256", folder = to), "Copying".into()),
            (t!("Point the distribution at the new file (wsl --manage sentient --move; export and import on WSL before 2.0)").into(), "Pointing".into()),
            (t!("Start ClickHouse, then the SENTIENT service").into(), "Starting".into()),
            (t!("Check SENTIENT and ClickHouse answer").into(), "Checking".into()),
        ];
    }
    if stops {
        v.push((t!("Stop SENTIENT").to_string(), "Stopping SENTIENT".to_string()));
    }
    for m in moves {
        v.push((t!("Copy {store} data to {folder}", store = m.store.label(), folder = m.to), format!("Copying {} data", m.store.label())));
    }
    for m in moves {
        v.push((
            if moves.len() == 1 { t!("Verify sizes and checksums").to_string() } else { t!("Verify {store} (sizes and checksums)", store = m.store.label()) },
            format!("Verifying {}", m.store.label()),
        ));
    }
    for m in moves.iter().filter(|m| m.store != Store::Backups) {
        let vol = ov.and_then(|ov| ov.places.iter().find(|p| p.store == m.store)).map(|p| p.volume.clone()).unwrap_or_default();
        let key = if vol.is_empty() { format!("Pointing the {}", m.store.label()) } else { format!("Pointing the {vol} volume") };
        v.push((t!("Point the {volume} volume at the new folder (bind mount)", volume = if vol.is_empty() { m.store.label() } else { vol.as_str() }), key));
    }
    if stops {
        v.push((t!("Start SENTIENT").to_string(), "Starting SENTIENT".to_string()));
        let dbs: Vec<&str> = moves.iter().filter(|m| m.store.is_database()).map(|m| m.store.label()).collect();
        let t = match dbs.as_slice() {
            [] => t!("Check SENTIENT answers").to_string(),
            [one] => t!("Check SENTIENT answers and {database} holds the same rows", database = one),
            [first, second] => t!("Check SENTIENT answers and {first} and {second} hold the same rows", first = first, second = second),
            more => t!("Check SENTIENT answers and {databases} hold the same rows", databases = more.join(" and ")),
        };
        v.push((t, "Checking SENTIENT answers".to_string()));
    }
    v
}

pub fn move_data(moves: &[Move], ov: Option<&Overview>, windows: bool) -> Vec<PlanStep> {
    move_steps(moves, ov, windows)
        .into_iter()
        .map(|(title, key)| {
            let w = if key.starts_with("Copying") || key.starts_with("Verifying") { 4. } else { 1. };
            PlanStep::new(title).also(&[key.as_str()]).weight(w)
        })
        .collect()
}

/// The changes a newer Platform Manager makes in the installation.
pub fn changes(pending: &[crate::changes::Change]) -> Vec<PlanStep> {
    use crate::changes::{START, STOP};
    let restarts = pending.iter().any(|c| c.restarts);
    let mut v = Vec::new();
    if restarts {
        v.push(step(STOP, t!("Stopping SENTIENT")));
    }
    v.extend(pending.iter().map(|c| step(c.step, c.shown_step)));
    if restarts {
        v.push(step(START, t!("Starting SENTIENT")));
    }
    v
}

/// Restarting a server (crate::manager::server_card): the window drives
/// these steps itself; the server is down for most of them. The mockup's
/// six steps, all shown up front.
pub const STEP_RESTART_SENT: &str = "Restart sent";
pub const STEP_WENT_DOWN: &str = "Server went down";
pub const STEP_COMING_BACK: &str = "Waiting for the server to come back";
pub const STEP_RESTARTED: &str = "Check it really restarted";
pub const STEP_RUNNING: &str = "SENTIENT and database running";
pub const STEP_ANSWERS: &str = "SENTIENT answers on its web address";
pub const STEP_SHUTDOWN_SENT: &str = "Shut down sent";

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn server_restart(windows: bool) -> Vec<PlanStep> {
    vec![
        step(STEP_RESTART_SENT, t!("Restart sent")).detail(t!("SENTIENT and its database stopped cleanly first, then {command}", command = if windows { "shutdown /r" } else { "systemctl reboot" })).weight(1.),
        step(STEP_WENT_DOWN, t!("Server went down")).detail(t!("Until the connection really drops")).weight(0.5),
        step(STEP_COMING_BACK, t!("Waiting for the server to come back")).detail(t!("Reconnecting; gives up after 10 min")).weight(3.),
        step(STEP_RESTARTED, t!("Check it really restarted")).detail(t!("Its start time is new")).weight(0.5),
        step(STEP_RUNNING, t!("SENTIENT and database running")).weight(2.),
        step(STEP_ANSWERS, t!("SENTIENT answers on its web address")).weight(1.),
    ]
}

/// Shutting a server down: sent, then confirmed down (it shows as off).
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn server_shutdown(windows: bool) -> Vec<PlanStep> {
    vec![
        step(STEP_SHUTDOWN_SENT, t!("Shut down sent")).detail(t!("SENTIENT and its database stopped cleanly first, then {command}", command = if windows { "shutdown /s" } else { "systemctl poweroff" })),
        step(STEP_WENT_DOWN, t!("Server went down")).detail(t!("Until the connection really drops")).weight(0.5),
    ]
}

/// Restarting Docker (crate::server_ops).
pub fn docker_restart(sentient_on_docker: bool) -> Vec<PlanStep> {
    use crate::server_ops as so;
    let mut v = vec![step(so::STEP_DOCKER_RESTART, t!("Restart Docker")).detail(t!("Its containers stop and start with it")), step(so::STEP_DOCKER_WAIT, t!("Wait for Docker to answer")).weight(0.5)];
    if sentient_on_docker {
        v.push(step(so::STEP_DOCKER_SENTIENT, t!("SENTIENT running again")).detail(t!("Its containers started")).weight(2.));
    }
    v
}

/// Installing the system's updates (crate::server_ops).
pub fn system_updates() -> Vec<PlanStep> {
    use crate::server_ops as so;
    vec![
        step(so::STEP_UPD_LOOK, t!("Look for updates")).detail(t!("The package lists read again")),
        step(so::STEP_UPD_INSTALL, t!("Download and install the updates")).weight(6.),
        step(so::STEP_UPD_CHECK, t!("Check whether a restart is needed")).weight(0.3),
    ]
}

/// A `--job` run's steps (the agent on a server, a root job), sent before
/// it starts; None for a job too short to have steps.
pub fn for_job(record: &InstallationRecord, args: &[String]) -> Option<Vec<PlanStep>> {
    let shape = Shape::of(record);
    let has = |f: &str| args.iter().any(|a| a == f);
    Some(match args.first()?.as_str() {
        "backup-now" => backup(&BackupPrefs::load(), false, has("--passphrase-stdin")),
        "scheduled-backup" => backup(&BackupPrefs::load(), true, false),
        "backup" => backup_file(),
        "update" => {
            let version = args.windows(2).find(|w| w[0] == "--version").map(|w| w[1].clone());
            if let (true, Some(v)) = (shape.docker, &version) {
                let running = crate::installation::running_version(record);
                let tag = sentient_installer_core::distro::docker_ops::image_tag(&record.stack.image);
                return Some(docker_to(shape, v, crate::updating::docker_step(v, running.as_deref(), tag, record.stack.external.is_some())));
            }
            let download = (!shape.docker).then(|| version.clone().or_else(|| has("--latest").then(|| "(newest)".to_string()))).flatten();
            update(shape, download.as_deref(), version.as_deref())
        }
        "rollback" => rollback(shape),
        "repair" => repair(shape, record.flavor() == sentient_installer_core::stack::Flavor::Clickhouse),
        "uninstall" => uninstall(!has("--delete-data")),
        "migrate" | "resume-migration" => migration(),
        "take-over-compose" => takeover(),
        "move-data" => {
            let moves = crate::movedata::parse_moves(args.get(1)?).ok()?;
            let ov = crate::movedata::local_overview().ok();
            move_data(&moves, ov.as_ref(), cfg!(windows) && record.engine == Engine::Native)
        }
        "apply-changes" => changes(&crate::changes::pending(record)),
        _ => return None,
    })
}

/// A job on a server before its agent answers with its own steps: the same
/// plans with what is known here (the agent's replaces it).
pub fn guess(args: &[String], docker: bool, windows: bool) -> Vec<PlanStep> {
    let shape = Shape { docker, windows };
    let has = |f: &str| args.iter().any(|a| a == f);
    let mut v = vec![connect()];
    v.extend(match args.first().map(String::as_str).unwrap_or("") {
        "backup-now" => backup(&BackupPrefs::default(), false, has("--passphrase-stdin")),
        "backup" => backup_file(),
        "update" => {
            let version = args.windows(2).find(|w| w[0] == "--version").map(|w| w[1].clone());
            update(shape, (!docker).then_some(version.as_deref()).flatten(), version.as_deref())
        }
        "rollback" => rollback(shape),
        "repair" => repair(shape, false),
        "uninstall" => uninstall(!has("--delete-data")),
        "migrate" => migration(),
        "take-over-compose" => takeover(),
        "move-data" => args.get(1).and_then(|a| crate::movedata::parse_moves(a).ok()).map(|m| move_data(&m, None, windows && !docker)).unwrap_or_default(),
        "docker-restart" => docker_restart(docker),
        "system-updates" => system_updates(),
        _ => Vec::new(),
    });
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backup_lists_its_steps_with_the_engine_words() {
        let prefs = BackupPrefs::default();
        let p = backup(&prefs, true, true);
        assert!(p.first().unwrap().matches(backups::STEP_WRITE));
        assert!(p.iter().any(|s| s.matches("Dumping database (full)")));
        assert!(p.iter().any(|s| s.matches(backups::STEP_CHECK)));
        assert!(p.last().unwrap().matches(backups::STEP_PRUNE));
        assert!(p.iter().any(|s| s.detail.contains("encrypted")));
    }

    #[test]
    fn an_update_names_the_engine_steps() {
        let d = update(Shape { docker: true, windows: false }, None, Some("4.4.0.3"));
        for name in ["Getting the new SENTIENT image", "Stopping SENTIENT", "Checking the new version's database changes (dry run)", "Copying the database (12 MB) to x", "Applying the database changes", "Checking SENTIENT stays up"] {
            assert!(d.iter().any(|s| s.matches(name)), "{name}");
        }
        let n = update(Shape { docker: false, windows: true }, Some("4.4.0.3"), None);
        assert!(n[0].matches("Downloading SENTIENT 4.4.0.3 (1 of 2: x, 4 MB)"));
        assert!(n.iter().any(|s| s.matches("Replacing the program files")));
    }

    #[test]
    fn a_server_job_starts_with_the_connection() {
        let g = guess(&["backup-now".into()], true, false);
        assert_eq!(g[0].name, CONNECT);
        assert!(g.len() > 3);
        assert_eq!(guess(&["control".into(), "start".into()], true, false).len(), 1);
    }
}
