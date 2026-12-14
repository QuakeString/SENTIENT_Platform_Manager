//! Native Windows deployment — PostgreSQL + TimescaleDB + the SENTIENT server
//! installed directly on the host, with no WSL2 and no Docker.
//!
//! This is the second deployment mode alongside [`crate::distro`]. It exposes
//! deliberately the *same* surface (`is_ready`, `is_running`, `setup`, `deploy`,
//! `status`, `control`, `logs`, `update`, `uninstall`, `cleanup`) so the app
//! layer can dispatch on the user's chosen mode without special-casing either
//! one.
//!
//! Why it exists: an air-gapped plant network — the normal SCADA deployment —
//! cannot pull images. An offline bundle of the Docker mode has to carry a WSL2
//! distro plus Docker Engine plus the ~500 MB SENTIENT image; the native mode
//! carries a server binary, the UI and PostgreSQL, which is far smaller.
//!
//! Every step here was validated by hand on Windows 11 first; the notes below
//! record the traps that cost time, because each one silently produces a broken
//! install rather than an error.


pub mod adopt_windows;
pub mod safe_update;

use std::path::{Path, PathBuf};

use crate::progress::{Progress, ProgressFn};
use crate::stack::{self, ChTuning, ClickhouseConn, Flavor, PgTuning, Tuning};
use crate::sys;

// ---------------------------------------------------------------------------
// Pinned prerequisite versions
// ---------------------------------------------------------------------------

/// PostgreSQL **must be >= 18.6**. TimescaleDB 2.29.x imports `palloc_mul` and
/// `palloc0_mul`, which PostgreSQL 18.3's `postgres.exe` does not export — the
/// extension then fails to load with the extremely unhelpful "The specified
/// procedure could not be found". Verified with `dumpbin /imports` against
/// `dumpbin /exports`. Do not lower this pin without re-checking those symbols.
///
/// Note EDB publishes no 18.5 binaries zip (403); 18.4 and 18.6 exist.
pub const PG_VERSION: &str = "18.6-1";
pub const PG_ZIP: &str = "postgresql-18.6-1-windows-x64-binaries.zip";
pub const PG_URL: &str =
    "https://get.enterprisedb.com/postgresql/postgresql-18.6-1-windows-x64-binaries.zip";

pub const TSDB_VERSION: &str = "2.29.2";
pub const TSDB_ZIP: &str = "timescaledb-postgresql-18-windows-amd64.zip";
pub const TSDB_URL: &str = "https://github.com/timescale/timescaledb/releases/download/2.29.2/timescaledb-postgresql-18-windows-amd64.zip";

/// Windows service names we register.
pub const PG_SERVICE: &str = "sentient-postgresql";
pub const APP_SERVICE: &str = "SentientServer";

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Where the installer gets its payload.
///
/// This is the offline/online split, expressed at the only layer that should
/// care about it: everything above works the same either way.
#[derive(Debug, Clone)]
pub enum ArtifactSource {
    /// Offline bundle — every archive already sits next to the installer
    /// (shipped inside the Platform Manager package). Nothing touches the network.
    Bundled { dir: PathBuf },
    /// Online — fetch from a manifest-provided base URL, verifying SHA-256.
    Remote { base_url: String },
}

impl ArtifactSource {
    fn is_offline(&self) -> bool {
        matches!(self, ArtifactSource::Bundled { .. })
    }
}

#[derive(Debug, Clone)]
pub struct NativeConfig {
    /// Root of the SENTIENT install, e.g. `C:\Program Files\SENTIENT`.
    pub install_dir: PathBuf,
    /// Root of the bundled PostgreSQL, e.g. `C:\PostgreSQL\18`.
    pub pg_dir: PathBuf,
    /// Working/state directory for things the server writes at runtime.
    pub state_dir: PathBuf,
    pub db_name: String,
    pub db_user: String,
    pub db_password: String,
    /// Superuser password for the bundled PostgreSQL cluster.
    pub pg_superuser_password: String,
    pub http_port: u16,
    pub mqtt_port: u16,
    pub coap_port: u16,
    pub pg_port: u16,
    pub load_demo: bool,
    pub source: ArtifactSource,
    /// Licence server the installed instance phones home to. Written into
    /// the service environment explicitly rather than left to the binary's
    /// built-in default, so an operator can see and change it in
    /// conf/sentient.env. Defaults to production.
    pub license_server_url: String,
    /// Extra environment for the service, appended verbatim. What a test
    /// harness uses to shorten the heartbeat interval, and what an operator
    /// uses for the odd site-specific override without editing the XML.
    pub extra_env: Vec<(String, String)>,
    /// Secret for signing JWTs. Generated per install — never defaulted.
    pub jwt_secret: String,
    /// Where telemetry lives. TimescaleDB goes into PostgreSQL only when it
    /// is the choice here.
    pub flavor: Flavor,
    /// The same knobs the Docker engine writes into the compose file.
    pub tuning: Tuning,
    pub pg: PgTuning,
    /// ClickHouse (Linux, hybrid flavour only).
    pub ch: ChTuning,
    pub ch_db: String,
    pub ch_user: String,
    pub ch_password: String,
    pub ch_http_port: u16,
    pub ch_native_port: u16,
    /// Linux: what to do with a PostgreSQL data folder from an older major
    /// (crate::old_pg), chosen before the install.
    pub old_pg: crate::old_pg::OldPgChoice,
}

impl NativeConfig {
    fn pg_bin(&self) -> PathBuf {
        self.pg_dir.join("bin")
    }
    fn pg_data(&self) -> PathBuf {
        self.pg_dir.join("data")
    }
    fn app_bin(&self) -> PathBuf {
        self.install_dir.join("bin")
    }
    fn env_file(&self) -> PathBuf {
        self.install_dir.join("conf").join("sentient.env")
    }
    fn download_dir(&self) -> PathBuf {
        self.state_dir.join("downloads")
    }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn step(sink: &ProgressFn, name: &str) {
    sink(Progress::Step { name: name.to_string() });
}

fn log(sink: &ProgressFn, line: impl Into<String>) {
    sink(Progress::Log { line: line.into() });
}

fn bail_if_cancelled() -> Result<(), String> {
    if crate::cancel::is_cancelled() {
        return Err("Cancelled.".into());
    }
    Ok(())
}

/// Fetch one archive into `dest`, or copy it from the offline bundle.
///
/// `ureq` handles the online case; the offline case is a file copy. Either way
/// the caller gets a local path, so the extraction path below is identical.
fn obtain(sink: &ProgressFn, src: &ArtifactSource, name: &str, url: &str, dest: &Path) -> Result<PathBuf, String> {
    let out = dest.join(name);
    if out.exists() {
        log(sink, format!("using cached {name}"));
        return Ok(out);
    }
    std::fs::create_dir_all(dest).map_err(|e| format!("create {}: {e}", dest.display()))?;

    match src {
        ArtifactSource::Bundled { dir } => {
            let from = dir.join(name);
            if !from.exists() {
                return Err(format!(
                    "offline bundle is missing {name} (looked in {})",
                    dir.display()
                ));
            }
            log(sink, format!("copying {name} from the offline bundle"));
            std::fs::copy(&from, &out).map_err(|e| format!("copy {name}: {e}"))?;
        }
        ArtifactSource::Remote { base_url } => {
            let url = if base_url.is_empty() {
                url.to_string()
            } else {
                format!("{}/{}", base_url.trim_end_matches('/'), name)
            };
            log(sink, format!("downloading {url}"));
            let resp = crate::net::agent().get(&url)
                .call()
                .map_err(|e| format!("download {name}: {e}"))?;
            let mut reader = resp.into_reader();
            let mut file = std::fs::File::create(&out).map_err(|e| format!("create {name}: {e}"))?;
            std::io::copy(&mut reader, &mut file).map_err(|e| format!("write {name}: {e}"))?;
        }
    }
    Ok(out)
}

/// Extract a `.zip` using the `tar.exe` that ships with Windows 10+.
///
/// Deliberately not a Rust zip crate: `tar.exe` is always present, handles
/// these archives, and keeps the dependency surface small.
fn extract_zip(zip: &Path, into: &Path) -> Result<(), String> {
    std::fs::create_dir_all(into).map_err(|e| format!("create {}: {e}", into.display()))?;
    let (ok, _, err) = sys::output_tracked(
        "tar.exe",
        &["-xf", &zip.to_string_lossy(), "-C", &into.to_string_lossy()],
    )
    .ok_or_else(|| "could not run tar.exe".to_string())?;
    if !ok {
        return Err(format!("extract {}: {}", zip.display(), sys::decode(&err)));
    }
    Ok(())
}

/// Give the account running setup full control of `dir`.
///
/// Started by an elevated administrator, initdb re-launches itself under a
/// restricted token (PostgreSQL refuses to run with administrator rights).
/// That token loses the Administrators group, so on a folder setup created
/// under C:\ it may not change permissions: initdb then stops with "could not
/// change permissions of directory … Permission denied". Granting the user
/// itself, not the group, survives the restriction. (Run as SYSTEM, as the
/// headless harness does, the problem never shows.)
fn grant_current_user(dir: &Path) -> Result<(), String> {
    let who = sys::output("whoami.exe", &[])
        .filter(|(ok, _, _)| *ok)
        .map(|(_, out, _)| sys::decode(&out).trim().to_string())
        .filter(|w| !w.is_empty())
        .ok_or("could not determine the current account (whoami)")?;
    let grant = format!("{who}:(OI)(CI)F");
    match sys::output("icacls.exe", &[&dir.to_string_lossy(), "/grant", &grant, "/T", "/Q"]) {
        Some((true, _, _)) => Ok(()),
        Some((false, out, err)) => Err(format!(
            "could not give {who} access to {}: {} {}",
            dir.display(),
            sys::decode(&err).trim(),
            sys::decode(&out).trim()
        )),
        None => Err("could not run icacls.exe".into()),
    }
}

/// Run `psql` against the local cluster as the superuser.
fn psql(cfg: &NativeConfig, db: &str, sql: &str) -> Result<String, String> {
    let exe = cfg.pg_bin().join("psql.exe");
    let port = cfg.pg_port.to_string();
    let mut c = sys::command(&exe.to_string_lossy());
    // -w: never prompt for a password. Without it psql waits on a prompt
    // forever when the password is empty or not accepted (`--job install`
    // from a terminal); with it psql fails and the error says why.
    c.env("PGPASSWORD", &cfg.pg_superuser_password)
        .env("PGCONNECT_TIMEOUT", "10")
        .args(["-w", "-h", "127.0.0.1", "-p", &port, "-U", "postgres", "-d", db, "-tAc", sql]);
    let o = c.output().map_err(|e| format!("run psql: {e}"))?;
    let out = sys::decode(&o.stdout);
    if !o.status.success() {
        let err = sys::decode(&o.stderr).trim().to_string();
        if err.contains("password authentication failed") || err.contains("no password supplied") {
            return Err(format!(
                "psql: {err}. This computer's PostgreSQL was kept from an earlier install: enter that install's PostgreSQL admin password."
            ));
        }
        return Err(format!("psql: {err}"));
    }
    Ok(out.trim().to_string())
}

/// One SQL statement as the PostgreSQL superuser in `db`, its output
/// trimmed: for the kept-database checks (crate::kept_db).
pub fn superuser_sql(cfg: &NativeConfig, db: &str, sql: &str) -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        crate::native_linux::superuser_sql(cfg, db, sql)
    }
    #[cfg(not(target_os = "linux"))]
    {
        psql(cfg, db, sql)
    }
}

/// A PostgreSQL cluster an earlier install left: under `data_dir` on
/// Windows; the distribution's cluster on Linux (which may hold SENTIENT's
/// database or not: the install looks inside).
pub fn existing_cluster(data_dir: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let _ = data_dir;
        for dir in ["/var/lib/postgres/data", "/var/lib/pgsql/data"] {
            if Path::new(dir).exists() {
                return Some(PathBuf::from(dir));
            }
        }
        // Debian/Ubuntu: /var/lib/postgresql/<major>/main (not readable by
        // the user; its parent lists the versions).
        let base = Path::new("/var/lib/postgresql");
        std::fs::read_dir(base).ok()?.flatten().find(|e| e.path().join("main").exists() || e.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit())).map(|e| e.path())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let data = data_dir.join("data");
        data.join("PG_VERSION").exists().then_some(data)
    }
}

/// The kept-database step between setup and deploy: the cluster is up,
/// nothing of SENTIENT is laid down yet. Keep checks (and converts) the
/// database for this mode; Start fresh sets it aside, or with `delete`
/// drops it.
pub fn prepare_existing(sink: &ProgressFn, cfg: &NativeConfig, keep: bool, delete: bool) -> Result<(), String> {
    let sql = |db: &str, q: &str| superuser_sql(cfg, db, q);
    crate::kept_db::sync_role_password(&sql, &cfg.db_user, &cfg.db_password)?;
    let Some(existing) = crate::kept_db::inspect(&sql, &cfg.db_name)? else {
        return Ok(());
    };
    if keep {
        crate::kept_db::prepare_keep(&sql, &existing, cfg.flavor, crate::kept_db::TIMESCALE_SQL, sink)
    } else if delete {
        crate::kept_db::drop_database(&sql, &cfg.db_name, sink)
    } else {
        crate::kept_db::set_aside(&sql, &cfg.db_name, sink).map(|_| ())
    }
}

fn sc(args: &[&str]) -> Option<(bool, Vec<u8>, Vec<u8>)> {
    sys::output("sc.exe", args)
}

fn service_exists(name: &str) -> bool {
    sc(&["query", name]).map(|(ok, _, _)| ok).unwrap_or(false)
}

/// Seconds SENTIENT waits after Windows starts, unless the operator chose
/// otherwise.
pub const DEFAULT_START_DELAY_SECS: u32 = 10;

/// The scheduled task that starts SENTIENT a set time after Windows starts.
pub const DELAYED_START_TASK: &str = "SENTIENT delayed start";

/// How SENTIENT starts: with Windows, after `delay_secs` seconds (0: at once,
/// as plain automatic services), or by hand.
///
/// A delay is a scheduled task (at startup, with that delay, as SYSTEM) that
/// starts SENTIENT's service, with both services set to start on demand.
/// Windows' own "delayed start" is not used: its delay is about two minutes
/// and changing it (AutoStartDelay) would change it for every delayed
/// service on the computer. PostgreSQL still starts first: SENTIENT's
/// service depends on it, so starting SENTIENT starts PostgreSQL.
#[cfg(windows)]
pub fn set_start(automatic: bool, delay_secs: u32) -> Result<(), String> {
    let services = [PG_SERVICE, APP_SERVICE];
    let mode = if automatic && delay_secs == 0 { "auto" } else { "demand" };
    for s in services {
        match sc(&["config", s, "start=", mode]) {
            Some((true, _, _)) => {}
            Some((false, out, err)) => {
                return Err(format!("set how {s} starts: {}{}", sys::decode(&out).trim(), sys::decode(&err).trim()))
            }
            None => return Err("Could not run sc.exe.".into()),
        }
    }
    let _ = sys::output("schtasks.exe", &["/Delete", "/TN", DELAYED_START_TASK, "/F"]);
    if automatic && delay_secs > 0 {
        let delay = schtasks_delay(delay_secs);
        let command = format!("sc.exe start {APP_SERVICE}");
        match sys::output(
            "schtasks.exe",
            &["/Create", "/TN", DELAYED_START_TASK, "/SC", "ONSTART", "/DELAY", &delay, "/RU", "SYSTEM", "/RL", "HIGHEST", "/TR", &command, "/F"],
        ) {
            Some((true, _, _)) => {}
            Some((false, out, err)) => {
                return Err(format!("create the start task: {}{}", sys::decode(&out).trim(), sys::decode(&err).trim()))
            }
            None => return Err("Could not run schtasks.exe.".into()),
        }
    }
    Ok(())
}

/// Remove the start-delay task (used by uninstall).
#[cfg(windows)]
pub fn remove_start_task() {
    let _ = sys::output("schtasks.exe", &["/Delete", "/TN", DELAYED_START_TASK, "/F"]);
}

/// How SENTIENT starts now: (with Windows, delay in seconds). Windows' own
/// delayed start, from earlier Platform Managers, counts as with Windows
/// and no delay of ours.
#[cfg(windows)]
pub fn start_setting() -> (bool, u32) {
    if let Some((true, out, _)) = sys::output("schtasks.exe", &["/Query", "/TN", DELAYED_START_TASK, "/XML"]) {
        return (true, task_delay_secs(&sys::decode(&out)).unwrap_or(DEFAULT_START_DELAY_SECS));
    }
    (starts_with_windows(APP_SERVICE), 0)
}

/// `/DELAY` takes mmmm:ss.
pub fn schtasks_delay(secs: u32) -> String {
    format!("{:04}:{:02}", secs / 60, secs % 60)
}

/// The `<Delay>PT1M15S</Delay>` of a task's XML, in seconds.
pub fn task_delay_secs(xml: &str) -> Option<u32> {
    let start = xml.find("<Delay>")? + "<Delay>".len();
    let end = start + xml[start..].find("</Delay>")?;
    let d = xml[start..end].trim().strip_prefix("PT")?;
    let (mut total, mut num) = (0u32, String::new());
    for c in d.chars() {
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let n: u32 = num.parse().ok()?;
        num.clear();
        total += match c {
            'H' => n * 3600,
            'M' => n * 60,
            'S' => n,
            _ => return None,
        };
    }
    num.is_empty().then_some(total)
}

/// Windows started less than five minutes ago.
#[cfg(windows)]
fn just_booted() -> bool {
    // SAFETY: no arguments; reads the system's uptime.
    let up_ms = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
    up_ms < 5 * 60 * 1000 + start_delay_grace_ms()
}

/// A start delay longer than usual stretches the "just after a restart" window.
#[cfg(windows)]
fn start_delay_grace_ms() -> u64 {
    match sys::output("schtasks.exe", &["/Query", "/TN", DELAYED_START_TASK, "/XML"]) {
        Some((true, out, _)) => task_delay_secs(&sys::decode(&out)).unwrap_or(0) as u64 * 1000,
        _ => 0,
    }
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn just_booted() -> bool {
    false
}

/// The service is set to start with Windows (delayed or not).
#[cfg(not(target_os = "linux"))]
fn starts_with_windows(name: &str) -> bool {
    matches!(sc(&["qc", name]), Some((true, out, _)) if sys::decode(&out).contains("AUTO_START"))
        || matches!(sys::output("schtasks.exe", &["/Query", "/TN", DELAYED_START_TASK]), Some((true, _, _)))
}

fn service_state(name: &str) -> String {
    match sc(&["query", name]) {
        Some((true, out, _)) => {
            let s = sys::decode(&out);
            for token in ["RUNNING", "STOPPED", "START_PENDING", "STOP_PENDING", "PAUSED"] {
                if s.contains(token) {
                    return token.to_lowercase();
                }
            }
            "unknown".into()
        }
        _ => "absent".into(),
    }
}

// ---------------------------------------------------------------------------
// Readiness probes (mirrors distro.rs)
// ---------------------------------------------------------------------------

/// True when the prerequisites are provisioned: PostgreSQL present, its service
/// registered, and, for the TimescaleDB choice, its extension files in place.
pub fn is_ready(cfg: &NativeConfig) -> bool {
    #[cfg(target_os = "linux")]
    {
        return crate::native_linux::is_ready(cfg);
    }
    #[cfg(not(target_os = "linux"))]
    {
    cfg.pg_bin().join("psql.exe").exists()
        && (!cfg.flavor.uses_timescaledb()
            || cfg.pg_dir.join("share").join("extension").join("timescaledb.control").exists())
        && service_exists(PG_SERVICE)
    }
}

/// Is the platform actually serving? Same contract as `distro::is_running` — an
/// HTTP probe, not a process check, because a live port is the only thing that
/// proves the stack is usable.
pub fn is_running(http_port: u16) -> bool {
    http_answers(http_port)
}

/// SENTIENT answers HTTP on the port: any response, whatever its status. A
/// bare TCP connect is not enough: Docker's port proxy accepts connections
/// while nothing is serving behind it.
pub fn http_answers(http_port: u16) -> bool {
    http_answers_on("127.0.0.1", http_port)
}

/// [`http_answers`] on `host` (an IPv4 address of this computer).
pub fn http_answers_on(host: &str, http_port: u16) -> bool {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_millis(800))
        .timeout(std::time::Duration::from_secs(3))
        .build();
    match agent.get(&format!("http://{host}:{http_port}/")).call() {
        Ok(_) | Err(ureq::Error::Status(_, _)) => true,
        Err(ureq::Error::Transport(_)) => false,
    }
}

// ---------------------------------------------------------------------------
// Phase 1 — prerequisites (PostgreSQL, and TimescaleDB when chosen)
// ---------------------------------------------------------------------------

/// Install and start PostgreSQL with TimescaleDB.
///
/// Name of the redistributable as shipped in the offline bundle and as
/// published by Microsoft.
pub const VC_REDIST_EXE: &str = "vc_redist.x64.exe";
const VC_REDIST_URL: &str = "https://aka.ms/vs/17/release/vc_redist.x64.exe";

/// Install or upgrade the Visual C++ 2015–2022 x64 runtime when it is
/// missing or older than the toolset PostgreSQL was built with
/// ([`crate::vcrt::MIN_VC_RUNTIME`]).
///
/// Presence alone is not enough: an older msvcp140.dll (left by some other
/// program's redistributable) makes PostgreSQL 18's ICU crash with
/// 0xC0000005 during initdb's post-bootstrap step. `force` runs the
/// redistributable even when the files look right (a repair after such a
/// crash). Optional in the bundle — when it is absent and the runtime needs
/// work, the online path downloads it.
fn ensure_vc_runtime(sink: &ProgressFn, source: &ArtifactSource, dl: &Path, force: bool) -> Result<(), String> {
    let system32 = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let system32 = Path::new(&system32).join("System32");
    let problem = crate::vcrt::runtime_problem(&system32);
    if problem.is_none() && !force {
        return Ok(());
    }
    match &problem {
        Some(why) => log(sink, format!("Visual C++ runtime needs updating: {why}")),
        None => log(sink, "repairing the Visual C++ runtime"),
    }
    step(sink, "Installing the Visual C++ runtime (PostgreSQL needs it)");
    let exe = obtain(sink, source, VC_REDIST_EXE, VC_REDIST_URL, dl)?;
    // /install upgrades an older runtime in place; on the same version it is
    // a no-op, so a forced run uses /repair to rewrite the files.
    let mode = if force && problem.is_none() { "/repair" } else { "/install" };
    let res = sys::output_tracked(&exe.to_string_lossy(), &[mode, "/quiet", "/norestart"]);
    // 3010 = installed, reboot pending; the runtime is usable immediately.
    // 1638 = this or a newer version is already installed.
    let ok = matches!(res, Some((true, _, _)))
        || matches!(&res, Some((false, out, _)) if { let o = sys::decode(out); o.contains("3010") || o.contains("1638") });
    if let Some(still) = crate::vcrt::runtime_problem(&system32) {
        return Err(format!(
            "The Visual C++ runtime could not be updated ({still}). Install the latest \
             \"Microsoft Visual C++ 2015-2022 Redistributable (x64)\" from \
             {VC_REDIST_URL} and run setup again.{}",
            if ok { "" } else { " (The redistributable installer reported an error.)" }
        ));
    }
    Ok(())
}

/// PostgreSQL's programs are there and run: initdb starts postgres -V,
/// so a postgres.exe that does not answer fails the cluster set-up.
fn pg_binaries_work(bin: &Path) -> bool {
    if !(bin.join("postgres.exe").exists() && bin.join("initdb.exe").exists()) {
        return false;
    }
    matches!(
        sys::output_limited(&bin.join("postgres.exe").to_string_lossy(), &["-V"], std::time::Duration::from_secs(30)),
        Some((true, out, _)) if sys::decode(&out).contains("PostgreSQL")
    )
}

/// Run initdb once. The error text is initdb's own output.
fn run_initdb(sink: &ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    // A data folder without PG_VERSION is a failed earlier attempt;
    // initdb refuses a non-empty folder, so start clean.
    if cfg.pg_data().exists() {
        let _ = remove_tree_retrying(&cfg.pg_data());
    }
    std::fs::create_dir_all(cfg.pg_data())
        .map_err(|e| format!("create data dir: {e}"))?;
    grant_current_user(&cfg.pg_dir)?;
    // initdb reads the superuser password from a file rather than a prompt
    // or an argv entry (which would be visible in the process list).
    let pwfile = cfg.download_dir().join("pw.txt");
    std::fs::write(&pwfile, &cfg.pg_superuser_password)
        .map_err(|e| format!("write pwfile: {e}"))?;
    let initdb = cfg.pg_bin().join("initdb.exe");
    let res = sys::output_streamed_env(
        sink,
        &initdb.to_string_lossy(),
        &[
            "-D", &cfg.pg_data().to_string_lossy(),
            "-U", "postgres",
            &format!("--pwfile={}", pwfile.display()),
            "-E", "UTF8",
            "--locale=C",
            // initdb's default is "trust": any local program could log
            // in as the superuser without a password.
            "--auth=scram-sha-256",
        ],
        &[],
    );
    let _ = std::fs::remove_file(&pwfile);
    match res {
        Some((true, _, _)) => Ok(()),
        Some((false, out, err)) => Err(format!(
            "initdb failed: {} {}",
            sys::decode(&err).trim(),
            sys::decode(&out).trim()
        )),
        None => Err("could not run initdb".into()),
    }
}

/// **Uses the binaries ZIP, never the EDB graphical installer.** The GUI
/// installer cannot run in a service/session-0 context: it exits 1 and writes
/// no log at all, which is impossible to diagnose from a wizard. Extract +
/// `initdb` + `pg_ctl register` is deterministic and works unattended.
pub fn setup(sink: ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return crate::native_linux::setup(sink, cfg);
    }
    #[cfg(not(target_os = "linux"))]
    {
    let dl = cfg.download_dir();

    // ---- Visual C++ runtime ----
    // PostgreSQL 18's binaries need vcruntime140_1.dll, which a fresh
    // Windows install does not have (it arrives with Visual Studio, many
    // games, and most vendor apps — which is why a developer's machine
    // never shows the problem). Without it postgres.exe dies at load with
    // STATUS_DLL_NOT_FOUND before printing anything, and initdb reports
    // an empty error. Found on a clean Windows 10 box during testing.
    ensure_vc_runtime(&sink, &cfg.source, &dl, false)?;
    bail_if_cancelled()?;

    // ---- PostgreSQL ----
    // Present means it runs: psql, postgres and initdb are there and
    // `postgres -V` answers. Missing or broken binaries (an interrupted
    // copy, an antivirus quarantine) are put back from the archive below;
    // the data folder is never touched.
    let pg_present = cfg.pg_bin().join("psql.exe").exists();
    let pg_works = pg_present && pg_binaries_work(&cfg.pg_bin());
    if pg_present && !pg_works {
        log(&sink, "PostgreSQL is there but its programs do not run (postgres -V gave no answer): putting them back from the archive");
        let zip = obtain(&sink, &cfg.source, PG_ZIP, PG_URL, &dl)?;
        let tmp = dl.join("pg-extract");
        let _ = std::fs::remove_dir_all(&tmp);
        extract_zip(&zip, &tmp)?;
        let inner = tmp.join("pgsql");
        for part in ["bin", "lib", "share"] {
            if inner.join(part).exists() {
                copy_tree(&inner.join(part), &cfg.pg_dir.join(part))?;
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);
        if !pg_binaries_work(&cfg.pg_bin()) {
            return Err(format!(
                "PostgreSQL's programs in {} do not run (postgres -V gave no answer), also after putting them back. An antivirus may be blocking them.",
                cfg.pg_bin().display()
            ));
        }
    }
    if !pg_present {
        step(&sink, &format!("Installing PostgreSQL {PG_VERSION}"));
        let zip = obtain(&sink, &cfg.source, PG_ZIP, PG_URL, &dl)?;
        bail_if_cancelled()?;

        let tmp = dl.join("pg-extract");
        let _ = std::fs::remove_dir_all(&tmp);
        extract_zip(&zip, &tmp)?;
        // The archive contains a single top-level `pgsql` directory.
        let inner = tmp.join("pgsql");
        if !inner.exists() {
            return Err("unexpected PostgreSQL archive layout (no pgsql/ directory)".into());
        }
        if let Some(parent) = cfg.pg_dir.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        std::fs::rename(&inner, &cfg.pg_dir)
            .map_err(|e| format!("move PostgreSQL into {}: {e}", cfg.pg_dir.display()))?;
        let _ = std::fs::remove_dir_all(&tmp);
    } else if pg_works {
        log(&sink, "PostgreSQL already present");
    }
    bail_if_cancelled()?;

    // ---- initdb ----
    if !cfg.pg_data().join("PG_VERSION").exists() {
        step(&sink, "Initialising the database cluster");
        let mut res = run_initdb(&sink, cfg);
        // A crash code that points at the Visual C++ runtime: repair it and
        // try once more before giving up, so the user does not have to.
        if let Err(e) = &res {
            if crate::vcrt::is_runtime_crash(e) {
                log(&sink, "initdb crashed; repairing the Visual C++ runtime and trying again");
                ensure_vc_runtime(&sink, &cfg.source, &dl, true)?;
                bail_if_cancelled()?;
                res = run_initdb(&sink, cfg);
            }
        }
        if let Err(e) = res {
            return Err(match crate::vcrt::crash_hint(&e) {
                Some(hint) => format!("{hint}\n\n{e}"),
                None => e,
            });
        }
        // A zero exit is not proof: on Windows initdb re-launches itself
        // under a restricted token, and if that child never starts the
        // parent can still return quietly. The cluster is the evidence.
        if !cfg.pg_data().join("PG_VERSION").exists() {
            return Err(
                "initdb reported success but created no database cluster. On Windows this \
                 usually means postgres.exe cannot start at all, most often a missing \
                 Visual C++ runtime (vcruntime140_1.dll), or that initdb was run from a \
                 non-interactive session with an elevated token."
                    .into(),
            );
        }
    } else {
        log(&sink, "database cluster already initialised");
    }
    let port_changed = set_pg_port(cfg)?;
    bail_if_cancelled()?;

    // ---- TimescaleDB ----
    // Only for the TimescaleDB choice, or for a kept cluster that already
    // preloads it (PostgreSQL would not start without the library). Plain
    // PostgreSQL and PostgreSQL + ClickHouse never download or load it.
    let conf_path = cfg.pg_data().join("postgresql.conf");
    let timescale = wants_timescaledb(cfg.flavor, &std::fs::read_to_string(&conf_path).unwrap_or_default());
    let mut preload_added = false;
    let ext_dir = cfg.pg_dir.join("share").join("extension");
    if !timescale {
        log(&sink, format!("TimescaleDB not needed for {}", cfg.flavor.label()));
    } else if !ext_dir.join("timescaledb.control").exists() {
        step(&sink, &format!("Installing TimescaleDB {TSDB_VERSION}"));
        let zip = obtain(&sink, &cfg.source, TSDB_ZIP, TSDB_URL, &dl)?;
        let tmp = dl.join("tsdb-extract");
        let _ = std::fs::remove_dir_all(&tmp);
        extract_zip(&zip, &tmp)?;
        let src = tmp.join("timescaledb");
        if !src.exists() {
            return Err("unexpected TimescaleDB archive layout".into());
        }
        // Deliberately NOT running the bundled setup.exe: it is interactive and
        // does exactly this file placement. Copying is deterministic and works
        // unattended.
        let lib_dir = cfg.pg_dir.join("lib");
        for entry in std::fs::read_dir(&src).map_err(|e| format!("read {}: {e}", src.display()))? {
            let entry = entry.map_err(|e| format!("read entry: {e}"))?;
            let path = entry.path();
            let name = entry.file_name();
            match path.extension().and_then(|e| e.to_str()) {
                Some("dll") => {
                    std::fs::copy(&path, lib_dir.join(&name))
                        .map_err(|e| format!("copy {}: {e}", name.to_string_lossy()))?;
                }
                Some("sql") | Some("control") => {
                    std::fs::copy(&path, ext_dir.join(&name))
                        .map_err(|e| format!("copy {}: {e}", name.to_string_lossy()))?;
                }
                _ => {}
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);

    } else {
        log(&sink, "TimescaleDB already present");
    }
    if timescale {
        // TimescaleDB must be preloaded; without this line CREATE EXTENSION
        // fails and ts_kv silently never becomes a hypertable.
        let existing = std::fs::read_to_string(&conf_path).unwrap_or_default();
        if !preloads_timescaledb(&existing) {
            let addition = "\n# added by SENTIENT Platform Manager\nshared_preload_libraries = 'timescaledb'\n";
            std::fs::write(&conf_path, format!("{existing}{addition}"))
                .map_err(|e| format!("update postgresql.conf: {e}"))?;
            preload_added = true;
        }
    }
    bail_if_cancelled()?;

    // ---- service ----
    if !service_exists(PG_SERVICE) {
        step(&sink, "Registering the PostgreSQL service");
        let pg_ctl = cfg.pg_bin().join("pg_ctl.exe");
        match sys::output_tracked(
            &pg_ctl.to_string_lossy(),
            &["register", "-N", PG_SERVICE, "-D", &cfg.pg_data().to_string_lossy(), "-S", "auto"],
        ) {
            Some((true, _, _)) => {}
            Some((false, _, err)) => return Err(format!("pg_ctl register: {}", sys::decode(&err))),
            None => return Err("could not run pg_ctl".into()),
        }
    }

    step(&sink, "Starting PostgreSQL");
    // A kept cluster may already be running, on the port it had before; a
    // migration to TimescaleDB finds it running without the preload.
    if (port_changed || preload_added) && service_state(PG_SERVICE) != "stopped" {
        let _ = sc(&["stop", PG_SERVICE]);
        for _ in 0..60 {
            if service_state(PG_SERVICE) == "stopped" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    let _ = sc(&["start", PG_SERVICE]);
    wait_for_postgres(&sink, cfg)?;

    if timescale {
        step(&sink, "Enabling the TimescaleDB extension");
        psql(cfg, "postgres", "CREATE EXTENSION IF NOT EXISTS timescaledb CASCADE;")?;
        let ver = psql(
            cfg,
            "postgres",
            "SELECT extversion FROM pg_extension WHERE extname='timescaledb';",
        )?;
        if ver.is_empty() {
            return Err("TimescaleDB did not load. Check shared_preload_libraries and the PostgreSQL version pin (>= 18.6)".into());
        }
        log(&sink, format!("TimescaleDB {ver} active"));
    }

    sink(Progress::Done { message: "Database prerequisites ready".into() });
    Ok(())
    }
}

/// Clusters set up before `--auth=scram-sha-256` accept local connections
/// without a password ("trust"). Switch them to password checks, but only
/// when nothing would be locked out: the superuser password is known and
/// every role that logs in has a SCRAM password. If the superuser cannot
/// sign in afterwards, the old file goes back. Never fails the caller.
#[cfg(windows)]
fn require_password_auth(sink: &ProgressFn, cfg: &NativeConfig) {
    let hba = cfg.pg_data().join("pg_hba.conf");
    let Ok(text) = std::fs::read_to_string(&hba) else { return };
    let Some(secured) = pg_hba_without_trust(&text) else { return };
    if cfg.pg_superuser_password.is_empty() {
        log(sink, "PostgreSQL accepts local connections without a password; left as is because the superuser password is not known");
        return;
    }
    let unready = psql(
        cfg,
        "postgres",
        "SELECT string_agg(rolname, ', ') FROM pg_authid WHERE rolcanlogin AND (rolpassword IS NULL OR rolpassword NOT LIKE 'SCRAM-SHA-256$%');",
    );
    match unready {
        Ok(names) if names.is_empty() => {}
        Ok(names) => {
            log(sink, format!("PostgreSQL accepts local connections without a password; left as is because these logins have no SCRAM password: {names}"));
            return;
        }
        Err(e) => {
            log(sink, format!("could not check PostgreSQL logins ({e}); password checks left unchanged"));
            return;
        }
    }
    step(sink, "Requiring passwords for PostgreSQL");
    let backup = cfg.pg_data().join("pg_hba.conf.before-passwords");
    if std::fs::write(&backup, &text).is_err() || std::fs::write(&hba, &secured).is_err() {
        log(sink, "could not rewrite pg_hba.conf; password checks left unchanged");
        return;
    }
    let reload = || {
        let pg_ctl = cfg.pg_bin().join("pg_ctl.exe");
        let _ = sys::output(&pg_ctl.to_string_lossy(), &["reload", "-D", &cfg.pg_data().to_string_lossy()]);
        std::thread::sleep(std::time::Duration::from_secs(1));
    };
    reload();
    if psql(cfg, "postgres", "SELECT 1").is_ok() {
        log(sink, "PostgreSQL now checks passwords for every connection");
    } else {
        let _ = std::fs::write(&hba, &text);
        reload();
        log(sink, "the superuser could not sign in with password checks on; pg_hba.conf put back as it was");
    }
}

#[cfg(not(windows))]
#[allow(dead_code)]
fn require_password_auth(_sink: &ProgressFn, _cfg: &NativeConfig) {}

/// `pg_hba.conf` with every `trust` method replaced by `scram-sha-256`, or
/// `None` when no rule uses `trust`. Comments and layout are kept.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn pg_hba_without_trust(text: &str) -> Option<String> {
    let mut changed = false;
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let (rule, comment) = line.split_at(line.find('#').unwrap_or(line.len()));
        let mut field = 0;
        let mut rest = rule;
        while let Some(start) = rest.find(|c: char| !c.is_whitespace()) {
            out.push_str(&rest[..start]);
            rest = &rest[start..];
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            // type, database and user come first; the method follows them
            // (after the address on host rules).
            if field >= 3 && &rest[..end] == "trust" {
                out.push_str("scram-sha-256");
                changed = true;
            } else {
                out.push_str(&rest[..end]);
            }
            field += 1;
            rest = &rest[end..];
        }
        out.push_str(rest);
        out.push_str(comment);
    }
    changed.then_some(out)
}

#[cfg(test)]
mod pg_hba_tests {
    use super::pg_hba_without_trust;

    #[test]
    fn replaces_trust_methods_only() {
        let text = "# TYPE  DATABASE USER ADDRESS METHOD\n\
                    # \"trust\" in a comment stays\n\
                    local   all      all          trust\n\
                    host    all      all  127.0.0.1/32  trust # loopback\n\
                    host    all      all  ::1/128       scram-sha-256\n\
                    host    replication all 127.0.0.1/32 trust\n";
        let out = pg_hba_without_trust(text).expect("has trust rules");
        assert_eq!(
            out,
            "# TYPE  DATABASE USER ADDRESS METHOD\n\
             # \"trust\" in a comment stays\n\
             local   all      all          scram-sha-256\n\
             host    all      all  127.0.0.1/32  scram-sha-256 # loopback\n\
             host    all      all  ::1/128       scram-sha-256\n\
             host    replication all 127.0.0.1/32 scram-sha-256\n"
        );
    }

    #[test]
    fn none_without_trust() {
        assert!(pg_hba_without_trust("host all all 127.0.0.1/32 scram-sha-256\n# trust\n").is_none());
        // A database or user named "trust" is not a method.
        assert!(pg_hba_without_trust("host trust trust 127.0.0.1/32 md5\n").is_none());
    }
}

/// Make the cluster listen on `cfg.pg_port`: initdb leaves the default
/// (5432), so any other port was never reached. Returns whether the file
/// changed (a running server only picks it up on a restart).
fn set_pg_port(cfg: &NativeConfig) -> Result<bool, String> {
    let conf = cfg.pg_data().join("postgresql.conf");
    let existing = std::fs::read_to_string(&conf).map_err(|e| format!("read postgresql.conf: {e}"))?;
    let updated = with_port(&existing, cfg.pg_port);
    if updated == existing {
        return Ok(false);
    }
    std::fs::write(&conf, updated).map_err(|e| format!("update postgresql.conf: {e}"))?;
    Ok(true)
}

/// Does this install put TimescaleDB into PostgreSQL? Only the TimescaleDB
/// choice does, plus a kept cluster whose postgresql.conf already preloads
/// it: that PostgreSQL does not start without the library, and its old
/// hypertable stays readable.
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn wants_timescaledb(flavor: Flavor, postgresql_conf: &str) -> bool {
    flavor.uses_timescaledb() || preloads_timescaledb(postgresql_conf)
}

/// An active `shared_preload_libraries` line that names timescaledb.
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn preloads_timescaledb(postgresql_conf: &str) -> bool {
    postgresql_conf.lines().any(|l| {
        let active = l.split('#').next().unwrap_or("").trim_start();
        active.starts_with("shared_preload_libraries") && active.contains("timescaledb")
    })
}

/// `conf` with exactly one active `port = <port>` line, the last one.
fn with_port(conf: &str, port: u16) -> String {
    let wanted = format!("port = {port}");
    let active: Vec<&str> = conf
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            t.starts_with("port") && t["port".len()..].trim_start().starts_with('=')
        })
        .collect();
    if active.len() == 1 && active[0].trim() == wanted {
        return conf.to_string();
    }
    let mut out: String = conf
        .lines()
        .filter(|l| !active.contains(l))
        .map(|l| format!("{l}\n"))
        .collect();
    out.push_str(&format!("{wanted}\t# set by SENTIENT Platform Manager\n"));
    out
}

#[cfg(test)]
mod timescale_choice_tests {
    use super::{preloads_timescaledb, wants_timescaledb};
    use crate::stack::Flavor;

    const FRESH: &str = "#shared_preload_libraries = ''\t# (change requires restart)\nmax_connections = 100\n";
    const PRELOADED: &str = "max_connections = 100\n# added by SENTIENT Platform Manager\nshared_preload_libraries = 'timescaledb'\n";

    #[test]
    fn only_the_timescaledb_choice_installs_it_on_a_fresh_cluster() {
        assert!(wants_timescaledb(Flavor::Timescaledb, FRESH));
        assert!(!wants_timescaledb(Flavor::Stock, FRESH));
        assert!(!wants_timescaledb(Flavor::Clickhouse, FRESH));
        assert!(!wants_timescaledb(Flavor::Clickhouse, ""));
    }

    #[test]
    fn a_kept_cluster_that_preloads_it_keeps_it() {
        assert!(wants_timescaledb(Flavor::Clickhouse, PRELOADED));
        assert!(wants_timescaledb(Flavor::Stock, PRELOADED));
    }

    #[test]
    fn a_commented_preload_line_does_not_count() {
        assert!(!preloads_timescaledb(FRESH));
        assert!(!preloads_timescaledb("#shared_preload_libraries = 'timescaledb'\n"));
        assert!(preloads_timescaledb(PRELOADED));
        assert!(preloads_timescaledb("  shared_preload_libraries = 'pg_stat_statements,timescaledb' # x\n"));
    }
}

#[cfg(test)]
mod port_tests {
    use super::with_port;

    #[test]
    fn appends_to_initdb_default() {
        let conf = "#port = 5432\t\t\t\t# (change requires restart)\nmax_connections = 100\n";
        let out = with_port(conf, 5433);
        assert!(out.starts_with("#port = 5432"));
        assert!(out.ends_with("port = 5433\t# set by SENTIENT Platform Manager\n"));
    }

    #[test]
    fn replaces_an_earlier_port_and_is_stable() {
        let once = with_port("#port = 5432\n", 5433);
        let twice = with_port(&once, 5434);
        assert_eq!(twice.matches("\nport = ").count() + usize::from(twice.starts_with("port = ")), 1);
        assert!(twice.contains("port = 5434"));
        assert_eq!(with_port(&twice, 5434), twice);
    }

    #[test]
    fn ignores_names_that_only_start_with_port() {
        let out = with_port("portal_thing = 1\n", 5432);
        assert!(out.contains("portal_thing = 1"));
    }
}

/// Poll until the cluster accepts connections. `pg_ctl register` returns as soon
/// as the SCM accepts the start request, which is well before the postmaster is
/// listening.
fn wait_for_postgres(sink: &ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    let isready = cfg.pg_bin().join("pg_isready.exe");
    let port = cfg.pg_port.to_string();
    for attempt in 0..60 {
        bail_if_cancelled()?;
        if let Some((true, _, _)) = sys::output(
            &isready.to_string_lossy(),
            &["-h", "127.0.0.1", "-p", &port, "-U", "postgres"],
        ) {
            return Ok(());
        }
        if attempt == 5 {
            log(sink, "waiting for PostgreSQL to accept connections…");
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    Err("PostgreSQL did not start within 60s".into())
}

// ---------------------------------------------------------------------------
// Phase 2 — the SENTIENT platform itself
// ---------------------------------------------------------------------------

/// Lay down the platform, install its schema, register and start the service.
///
/// Assumes [`setup`] has run.
pub fn deploy(sink: ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return crate::native_linux::deploy(sink, cfg);
    }
    #[cfg(not(target_os = "linux"))]
    {
    if !is_ready(cfg) {
        return Err("database prerequisites are not installed. Run setup first".into());
    }

    stage_payload(&sink, cfg)?;

    step(&sink, "Creating the SENTIENT database");
    // Idempotent by tolerating "already exists" rather than probing first: the
    // probe is racy and the error is harmless.
    let _ = psql(cfg, "postgres", &format!(
        "CREATE USER {} WITH PASSWORD '{}' CREATEDB SUPERUSER;",
        cfg.db_user, cfg.db_password
    ));
    let _ = psql(cfg, "postgres", &format!(
        "CREATE DATABASE {} OWNER {};", cfg.db_name, cfg.db_user
    ));
    // Plain PostgreSQL keeps ts_kv as an ordinary partitioned table; only
    // the TimescaleDB tier gets the extension.
    if cfg.flavor == Flavor::Timescaledb {
        psql(cfg, &cfg.db_name, "CREATE EXTENSION IF NOT EXISTS timescaledb CASCADE;")?;
    }
    require_password_auth(&sink, cfg);
    bail_if_cancelled()?;

    step(&sink, "Writing the configuration");
    write_env_file(cfg)?;
    bail_if_cancelled()?;

    // Repair and reinstalls over a kept database run the same installer: it
    // creates what is missing and leaves what is there.
    let installed = psql(cfg, &cfg.db_name, "SELECT to_regclass('public.tb_user') IS NOT NULL;")
        .map(|v| v.trim() == "t")
        .unwrap_or(false);
    step(&sink, if installed {
        "Checking the SENTIENT database (nothing is changed when it is already installed)"
    } else {
        "Installing the SENTIENT schema (one-time)"
    });
    let installer = cfg.app_bin().join("sentient-install.exe");
    if !installer.exists() {
        return Err(format!("{} is missing from the package", installer.display()));
    }
    let db_url = format!(
        "postgresql://{}:{}@127.0.0.1:{}/{}",
        cfg.db_user, cfg.db_password, cfg.pg_port, cfg.db_name
    );
    let data_dir = cfg.install_dir.join("data");
    let mut args: Vec<String> = vec![
        "--database-url".into(), db_url.clone(),
        "--data-dir".into(), data_dir.to_string_lossy().into_owned(),
    ];
    if cfg.load_demo {
        args.push("--load-demo".into());
    }
    let argrefs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    // The schema installer creates the ts_kv hypertable unless told not to;
    // this choice cannot be changed in place later.
    let timescale = if cfg.flavor == Flavor::Timescaledb { "true" } else { "false" };
    // With ClickHouse the installer also creates the ClickHouse schema; it
    // takes the connection from the same variables the server reads.
    let ch = clickhouse_conn(cfg);
    let mut env: Vec<(&str, &str)> = vec![("SENTIENT_TIMESCALE_ENABLED", timescale)];
    if cfg.flavor == Flavor::Clickhouse {
        env.extend([
            ("CLICKHOUSE_URL", ch.url.as_str()),
            ("CLICKHOUSE_DATABASE", ch.database.as_str()),
            ("CLICKHOUSE_USER", ch.user.as_str()),
            ("CLICKHOUSE_PASSWORD", ch.password.as_str()),
        ]);
    }
    // Streamed: the schema install takes minutes and is otherwise silent.
    let shown = crate::schema_output::filter(sink.clone());
    match sys::output_streamed_env(&shown, &installer.to_string_lossy(), &argrefs, &env) {
        Some((true, _, _)) => {}
        // An existing database: the installer stops at the first row that is
        // there, and the filter has already logged that as kept.
        Some((false, _, err)) if crate::schema_output::is_existing_data(&sys::decode(&err)) => {}
        Some((false, _, err)) => {
            // A re-run against an installed database exits non-zero; that is
            // expected on repair/upgrade paths, so log rather than hard-fail and
            // let the readiness probe below be the real gate.
            log(&sink, format!(
                "note: the schema installer returned an error ({}). If the database was already installed this is expected. Continuing.",
                sys::decode(&err).trim()
            ));
        }
        None => return Err("could not run sentient-install.exe".into()),
    }
    if cfg.flavor == Flavor::Stock {
        psql(cfg, &cfg.db_name, &stock_ts_kv_sql(&cfg.db_user))?;
    }
    // The MQTT and CoAP ports chosen: SENTIENT reads them from its
    // connectivity settings at start.
    psql(cfg, &cfg.db_name, &connectivity_sql(cfg.mqtt_port, cfg.coap_port)).map_err(|e| format!("Setting SENTIENT's MQTT and CoAP ports: {e}"))?;
    bail_if_cancelled()?;

    step(&sink, "Registering the SENTIENT service");
    register_app_service(cfg)?;

    step(&sink, "Starting SENTIENT");
    let _ = sc(&["start", APP_SERVICE]);
    for _ in 0..90 {
        bail_if_cancelled()?;
        if is_running(cfg.http_port) {
            register_uninstall_entry(&sink, cfg);
            sink(Progress::Done {
                message: format!("SENTIENT is serving on http://localhost:{}", cfg.http_port),
            });
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    Err("SENTIENT did not start listening within 90s. Check the service log".into())
    }
}

/// Apply the PostgreSQL server parameters from `cfg.pg` and restart the
/// database so they take effect. One `ALTER SYSTEM` per psql call: it cannot
/// run inside the implicit transaction of a multi-statement command.
pub fn apply_pg_tuning(sink: &ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    step(sink, "Tuning PostgreSQL");
    let pg = &cfg.pg;
    let quote = |v: &str| format!("'{}'", v.replace('\'', "''"));
    let settings = [
        ("max_connections", pg.pg_max_connections.to_string()),
        ("shared_buffers", quote(&pg.pg_shared_buffers)),
        ("work_mem", quote(&pg.pg_work_mem)),
        ("effective_cache_size", quote(&pg.pg_effective_cache_size)),
    ];
    for (name, value) in settings {
        psql(cfg, "postgres", &format!("ALTER SYSTEM SET {name} = {value};"))?;
    }
    // max_connections and shared_buffers only change on a restart.
    let _ = sc(&["stop", PG_SERVICE]);
    std::thread::sleep(std::time::Duration::from_secs(3));
    let _ = sc(&["start", PG_SERVICE]);
    wait_for_postgres(sink, cfg)
}

/// Replace the sys-admin sign-in the schema installer creates
/// (`admin@sentient.local`) with the operator's choice. `password_hash` is an
/// Argon2 PHC string, the format SENTIENT's `PasswordService` verifies.
pub fn set_admin_account(cfg: &NativeConfig, email: &str, password_hash: &str) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return crate::native_linux::run_sql(cfg, &admin_account_sql(email, password_hash));
    }
    #[cfg(not(target_os = "linux"))]
    {
        psql(cfg, &cfg.db_name, &admin_account_sql(email, password_hash)).map(|_| ())
    }
}

/// The SQL that moves the default sys-admin to the operator's sign-in. Shared
/// by every engine (native Windows, native Linux, Docker).
pub(crate) fn admin_account_sql(email: &str, password_hash: &str) -> String {
    let lit = |v: &str| format!("'{}'", v.replace('\'', "''"));
    format!(
        "UPDATE user_credentials SET password = {hash} WHERE user_id = \
           (SELECT id FROM tb_user WHERE authority = 'SYS_ADMIN' AND email = 'admin@sentient.local'); \
         UPDATE tb_user SET email = {email} WHERE authority = 'SYS_ADMIN' AND email = 'admin@sentient.local'; \
         DO $sa$ BEGIN IF NOT EXISTS (SELECT 1 FROM tb_user WHERE authority = 'SYS_ADMIN' AND email = {email}) THEN \
           RAISE EXCEPTION 'no system administrator has the new sign-in'; END IF; END $sa$;",
        hash = lit(password_hash),
        email = lit(email),
    )
}

/// The SQL that gives SENTIENT's connectivity settings the chosen MQTT and
/// CoAP ports. A native SENTIENT listens where those settings say (they
/// live in its database, not in its environment); a Docker one keeps the
/// defaults inside and is published on the chosen ports. Fails when a port
/// other than the default could not be set.
pub(crate) fn connectivity_sql(mqtt: u16, coap: u16) -> String {
    const SYS: &str = "13814000-1dd2-11b2-8080-808080808080";
    format!(
        "UPDATE admin_settings SET json_value = (COALESCE(json_value, '{{}}')::jsonb \
           || jsonb_build_object('mqtt', COALESCE(json_value::jsonb -> 'mqtt', '{{}}'::jsonb) || jsonb_build_object('port', {mqtt}), \
                                 'coap', COALESCE(json_value::jsonb -> 'coap', '{{}}'::jsonb) || jsonb_build_object('port', {coap})))::text \
         WHERE key = 'connectivity' AND tenant_id = '{SYS}'; \
         DO $cn$ BEGIN IF ({mqtt} <> 1883 OR {coap} <> 5683) AND NOT EXISTS (SELECT 1 FROM admin_settings WHERE key = 'connectivity' AND tenant_id = '{SYS}' \
           AND (json_value::jsonb -> 'mqtt' ->> 'port')::int = {mqtt} AND (json_value::jsonb -> 'coap' ->> 'port')::int = {coap}) THEN \
           RAISE EXCEPTION 'SENTIENT''s connectivity settings could not be given MQTT port {mqtt} and CoAP port {coap}'; END IF; END $cn$;"
    )
}

/// The environment the server needs, in one place.
///
/// Returned as pairs rather than a file because the service wrapper injects
/// them as `<env>` elements — see [`register_app_service`] for why an env file
/// is not an option.
pub(crate) fn service_env(cfg: &NativeConfig) -> Vec<(String, String)> {
    let reports = cfg.state_dir.join("reports");
    let vc = cfg.state_dir.join("vc-repos");
    let _ = std::fs::create_dir_all(&reports);
    let _ = std::fs::create_dir_all(&vc);
    vec![
        ("DATABASE_URL".into(), format!(
            "postgresql://{}:{}@127.0.0.1:{}/{}",
            cfg.db_user, cfg.db_password, cfg.pg_port, cfg.db_name
        )),
        ("UI_DIR".into(), cfg.install_dir.join("ui").display().to_string()),
        ("REPORT_OUTPUT_DIR".into(), reports.display().to_string()),
        ("VC_REPOS_PATH".into(), vc.display().to_string()),
        ("JWT_SECRET".into(), cfg.jwt_secret.clone()),
        // The server binds SERVER__HOST:SERVER__PORT. (MQTT and CoAP listen
        // ports are Connectivity settings inside SENTIENT, not environment.)
        ("SERVER__HOST".into(), "0.0.0.0".into()),
        ("SERVER__PORT".into(), cfg.http_port.to_string()),
        ("LICENSE_SERVER_URL".into(), cfg.license_server_url.clone()),
    ]
    .into_iter()
    .chain(stack::storage_env(cfg.flavor, Some(&clickhouse_conn(cfg)), &cfg.tuning))
    .chain(stack::tuning_env(&cfg.tuning))
    .chain(cfg.extra_env.iter().cloned())
    .fold(Vec::new(), |mut env: Vec<(String, String)>, (k, v)| {
        // Later entries win, so an operator's override (extra_env, last)
        // replaces the value the engine derived instead of being written as
        // a second, ambiguous <env> element.
        match env.iter_mut().find(|(name, _)| *name == k) {
            Some(slot) => slot.1 = v,
            None => env.push((k, v)),
        }
        env
    })
}

/// How the server reaches a ClickHouse on the same machine (Linux hybrid).
/// Plain PostgreSQL: SENTIENT writes telemetry into monthly partitions
/// (`ts_kv_YYYY_MM`) but its schema installer creates `ts_kv` as a plain
/// table, so every write fails with "ts_kv is not partitioned". On a fresh,
/// empty install, replace it with the partitioned table the server expects.
pub(crate) fn stock_ts_kv_sql(owner: &str) -> String {
    format!(
        "DO $$ BEGIN \
           IF (SELECT relkind FROM pg_class WHERE oid = to_regclass('public.ts_kv')) = 'r' \
              AND NOT EXISTS (SELECT 1 FROM ts_kv) THEN \
             DROP TABLE ts_kv; \
             CREATE TABLE ts_kv (entity_id uuid NOT NULL, key int NOT NULL, ts bigint NOT NULL, \
               bool_v boolean, str_v varchar(10000000), long_v bigint, dbl_v double precision, json_v json, \
               CONSTRAINT ts_kv_pkey PRIMARY KEY (entity_id, key, ts)) PARTITION BY RANGE (ts); \
             ALTER TABLE ts_kv OWNER TO \"{owner}\"; \
           END IF; \
         END $$;"
    )
}

pub(crate) fn clickhouse_conn(cfg: &NativeConfig) -> ClickhouseConn {
    ClickhouseConn {
        url: format!("http://127.0.0.1:{}", cfg.ch_http_port),
        database: cfg.ch_db.clone(),
        user: cfg.ch_user.clone(),
        password: cfg.ch_password.clone(),
    }
}

/// Escape the few characters that would otherwise break the service XML.
fn xml_escape(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Also write the same settings to a plain file. Nothing reads it — it exists so
/// an operator can see the effective configuration without parsing the service
/// descriptor. The descriptor remains the source of truth.
fn write_env_file(cfg: &NativeConfig) -> Result<(), String> {
    let conf_dir = cfg.install_dir.join("conf");
    std::fs::create_dir_all(&conf_dir).map_err(|e| format!("create conf dir: {e}"))?;
    let body: String = service_env(cfg)
        .into_iter()
        .map(|(k, v)| format!("{k}={v}\n"))
        .collect();
    std::fs::write(
        cfg.env_file(),
        format!("# Effective SENTIENT configuration (read-only reference).\n\
                 # The service reads these from its descriptor in services\\, not from here.\n{body}"),
    )
    .map_err(|e| format!("write env file: {e}"))?;
    // It holds the database password and the JWT secret (audit I7).
    private_file(&cfg.env_file(), None)
}

/// Let only Administrators and SYSTEM (and `reader`, when named) open
/// `path`: a file holding passwords under Program Files or ProgramData
/// otherwise inherits read access for every user (audit I7, I9).
#[cfg(windows)]
pub fn private_file(path: &Path, reader: Option<&str>) -> Result<(), String> {
    let p = path.display().to_string();
    let extra = reader.map(|r| format!("{r}:(R)"));
    let mut args: Vec<&str> = vec![&p, "/inheritance:r", "/grant:r", "*S-1-5-32-544:(F)", "*S-1-5-18:(F)"];
    if let Some(e) = &extra {
        args.extend(["/grant:r", e.as_str()]);
    }
    match sys::output("icacls.exe", &args) {
        Some((true, _, _)) => Ok(()),
        Some((false, out, err)) => Err(format!("could not make {p} private: {} {}", sys::decode(&err).trim(), sys::decode(&out).trim())),
        None => Err("could not run icacls.exe".into()),
    }
}

#[cfg(not(windows))]
pub fn private_file(_path: &Path, _reader: Option<&str>) -> Result<(), String> {
    Ok(())
}

/// Register the server as a Windows service via the bundled WinSW wrapper.
///
/// WinSW rather than a bare `sc create` because the server is a console program:
/// WinSW gives log rotation, restart-on-failure and a graceful Ctrl+C stop
/// declaratively, and it already has a descriptor in the SENTIENT repo.
///
/// The environment goes in as individual `<env>` elements. An `<envfile>`
/// element is NOT an option: WinSW v2 ignores it silently, so the server starts
/// with no `DATABASE_URL`, falls back to a default connection string and dies
/// with `role "SYSTEM" does not exist` — the service account's name. Found the
/// hard way; the failure gives no hint that the config was simply never read.
fn register_app_service(cfg: &NativeConfig) -> Result<(), String> {
    let svc_dir = cfg.install_dir.join("services");
    std::fs::create_dir_all(&svc_dir).map_err(|e| format!("create services dir: {e}"))?;
    let winsw = svc_dir.join(format!("{APP_SERVICE}.exe"));
    if !winsw.exists() {
        return Err(format!("{} is missing from the package", winsw.display()));
    }

    let xml = format!(
        r#"<service>
  <id>{APP_SERVICE}</id>
  <name>SENTIENT Platform</name>
  <description>SENTIENT IIoT platform server (REST API, MQTT broker, rule engine).</description>
  <executable>{exe}</executable>
  <workingdirectory>{root}</workingdirectory>
{envs}
  <log mode="roll-by-size">
    <logpath>{logs}</logpath>
    <sizeThreshold>10240</sizeThreshold>
    <keepFiles>5</keepFiles>
  </log>
  <onfailure action="restart" delay="10 sec"/>
  <onfailure action="restart" delay="30 sec"/>
  <resetfailure>1 hour</resetfailure>
  <startmode>Automatic</startmode>
  <stoptimeout>20 sec</stoptimeout>
  <depend>{PG_SERVICE}</depend>
</service>
"#,
        exe = cfg.app_bin().join("sentient-server.exe").display(),
        root = cfg.install_dir.display(),
        envs = service_env(cfg)
            .into_iter()
            .map(|(k, v)| format!("  <env name=\"{}\" value=\"{}\"/>", k, xml_escape(&v)))
            .collect::<Vec<_>>()
            .join("\n"),
        logs = cfg.install_dir.join("logs").display(),
    );
    std::fs::create_dir_all(cfg.install_dir.join("logs")).ok();
    std::fs::write(svc_dir.join(format!("{APP_SERVICE}.xml")), xml)
        .map_err(|e| format!("write service descriptor: {e}"))?;
    // The descriptor carries the service's environment, passwords included.
    private_file(&svc_dir.join(format!("{APP_SERVICE}.xml")), None)?;

    if !service_exists(APP_SERVICE) {
        match sys::output_tracked(&winsw.to_string_lossy(), &["install"]) {
            Some((true, _, _)) => {}
            Some((false, _, err)) => return Err(format!("service install: {}", sys::decode(&err))),
            None => return Err("could not run the service wrapper".into()),
        }
    }
    Ok(())
}

/// Registry key backing the "Apps & features" entry.
const ARP_KEY: &str =
    r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\SENTIENT";

/// Register SENTIENT in Add/Remove Programs.
///
/// Without this the platform is invisible to Windows: services running, files
/// in Program Files, and nothing in "Apps & features" — so the only way to
/// remove it is to already know the Platform Manager exists. Every other
/// Windows product registers here, and operators reasonably expect it.
///
/// Uses `reg.exe` rather than a registry crate to avoid pulling a dependency
/// into the engine for six writes.
fn register_uninstall_entry(sink: &ProgressFn, cfg: &NativeConfig) {
    // Clicking "Uninstall" opens the Platform Manager, which owns the teardown
    // (it has to stop services and drop a database — not something to do from
    // a bare registry command with no confirmation).
    let manager = PathBuf::from(r"C:\Program Files\SENTIENT Platform Manager")
        .join("SENTIENT Platform Manager.exe");
    let icon = cfg.app_bin().join("sentient-server.exe");
    let size_kb = dir_size_kb(&cfg.install_dir);

    let mut values: Vec<(&str, &str, String)> = vec![
        ("DisplayName", "REG_SZ", "SENTIENT Platform".into()),
        ("Publisher", "REG_SZ", "INVENIA SYSTEMS".into()),
        ("URLInfoAbout", "REG_SZ", "https://inveniasystems.com".into()),
        ("InstallLocation", "REG_SZ", cfg.install_dir.display().to_string()),
        ("DisplayIcon", "REG_SZ", icon.display().to_string()),
        ("NoModify", "REG_DWORD", "1".into()),
        ("NoRepair", "REG_DWORD", "1".into()),
    ];
    if manager.exists() {
        values.push(("UninstallString", "REG_SZ", format!("\"{}\" --uninstall", manager.display())));
    }
    if size_kb > 0 {
        values.push(("EstimatedSize", "REG_DWORD", size_kb.to_string()));
    }

    for (name, kind, data) in values {
        let ok = sys::output(
            "reg.exe",
            &["add", ARP_KEY, "/v", name, "/t", kind, "/d", &data, "/f"],
        )
        .map(|(ok, _, _)| ok)
        .unwrap_or(false);
        if !ok {
            log(sink, format!("note: could not write the {name} uninstall entry"));
        }
    }
}

/// Remove the Add/Remove Programs entry. Best-effort: a stale entry pointing at
/// files that no longer exist is worse than none.
fn remove_uninstall_entry() {
    let _ = sys::output("reg.exe", &["delete", ARP_KEY, "/f"]);
}

/// Installed size in KB, for the size column in "Apps & features".
fn dir_size_kb(dir: &Path) -> u64 {
    fn walk(dir: &Path, total: &mut u64) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            match entry.metadata() {
                Ok(m) if m.is_dir() => walk(&entry.path(), total),
                Ok(m) => *total += m.len(),
                Err(_) => {}
            }
        }
    }
    let mut total = 0u64;
    walk(dir, &mut total);
    total / 1024
}

// ---------------------------------------------------------------------------
// Lifecycle (mirrors distro.rs so the app can dispatch uniformly)
// ---------------------------------------------------------------------------

/// One managed Windows service, shaped like `distro::ContainerStatus` so the
/// Status view can render either mode with the same component.
#[derive(serde::Serialize)]
pub struct ServiceStatus {
    pub name: String,
    pub state: String,
    pub status: String,
}

#[derive(serde::Serialize)]
pub struct NativeStatus {
    pub installed: bool,
    pub running: bool,
    pub services: Vec<ServiceStatus>,
}

pub fn status(cfg: &NativeConfig) -> NativeStatus {
    #[cfg(target_os = "linux")]
    {
        return crate::native_linux::status(cfg);
    }
    #[cfg(not(target_os = "linux"))]
    {
    let services = [PG_SERVICE, APP_SERVICE]
        .iter()
        .map(|n| {
            let mut state = service_state(n);
            // Just after a restart a service that starts with Windows has not
            // been started yet: say so, rather than "Stopped".
            if state == "stopped" && just_booted() && starts_with_windows(n) {
                state = "start_pending".into();
            }
            ServiceStatus {
                name: (*n).to_string(),
                status: match state.as_str() {
                    "running" => "Running".into(),
                    "start_pending" => "Starting".into(),
                    "stopped" => "Stopped".into(),
                    "absent" => "Not installed".into(),
                    other => other.to_string(),
                },
                state,
            }
        })
        .collect();
    NativeStatus {
        installed: is_ready(cfg) && service_exists(APP_SERVICE),
        running: is_running(cfg.http_port),
        services,
    }
    }
}

/// start | stop | restart, applied in dependency order.
/// Apply changed settings: rewrite SENTIENT's service environment and, when
/// `pg_changed`, PostgreSQL's parameters (which restarts the database), then
/// start SENTIENT again. Waiting for it to answer is the caller's.
pub fn reconfigure(sink: &ProgressFn, cfg: &NativeConfig, pg_changed: bool) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return crate::native_linux::reconfigure(sink, cfg, pg_changed);
    }
    #[cfg(not(target_os = "linux"))]
    {
    stop_server(sink, cfg)?;
    if pg_changed {
        apply_pg_tuning(sink, cfg)?;
    }
    step(sink, "Writing the SENTIENT configuration");
    write_env_file(cfg)?;
    register_app_service(cfg)?;
    step(sink, "Starting SENTIENT");
    let _ = sc(&["start", APP_SERVICE]);
    Ok(())
    }
}

/// Stop the SENTIENT service only, leaving PostgreSQL up, and wait until it
/// has stopped (database work that must not race the server follows).
pub fn stop_server(sink: &ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return crate::native_linux::stop_server(sink, cfg);
    }
    #[cfg(not(target_os = "linux"))]
    {
    step(sink, "Stopping SENTIENT");
    let _ = sc(&["stop", APP_SERVICE]);
    for _ in 0..60 {
        if service_state(APP_SERVICE) == "stopped" && !is_running(cfg.http_port) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    Err("SENTIENT did not stop within a minute".into())
    }
}

/// Start, stop or restart one service of the install (the caller checks it
/// is one of the install's own).
pub fn service_control(sink: ProgressFn, name: &str, action: &str) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return crate::native_linux::service_control(sink, name, action);
    }
    #[cfg(not(target_os = "linux"))]
    {
        match action {
            "start" | "stop" => {
                step(&sink, &format!("{action} {name}"));
                let _ = sc(&[action, name]);
            }
            "restart" => {
                step(&sink, &format!("restart {name}"));
                let _ = sc(&["stop", name]);
                std::thread::sleep(std::time::Duration::from_secs(2));
                let _ = sc(&["start", name]);
            }
            other => return Err(format!("unknown action: {other}")),
        }
        sink(Progress::Done { message: format!("{name}: {action} done.") });
        Ok(())
    }
}

pub fn control(sink: ProgressFn, cfg: &NativeConfig, action: &str) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return crate::native_linux::control(sink, cfg, action);
    }
    #[cfg(not(target_os = "linux"))]
    {
    let _ = cfg;
    let ordered: Vec<&str> = match action {
        // Bring the database up first and take it down last.
        "start" => vec![PG_SERVICE, APP_SERVICE],
        "stop" => vec![APP_SERVICE, PG_SERVICE],
        "restart" => {
            control(sink.clone(), cfg, "stop")?;
            std::thread::sleep(std::time::Duration::from_secs(2));
            return control(sink, cfg, "start");
        }
        other => return Err(format!("unknown action: {other}")),
    };
    for svc in ordered {
        if !service_exists(svc) {
            continue;
        }
        step(&sink, &format!("{action} {svc}"));
        let _ = sc(&[action, svc]);
    }
    Ok(())
    }
}

/// The PostgreSQL databases that are not SENTIENT's, where PostgreSQL may be
/// shared: the distribution's service on Linux. On Windows PostgreSQL is
/// SENTIENT's own service: none.
pub fn pg_other_databases(cfg: &NativeConfig) -> Result<Vec<String>, String> {
    #[cfg(target_os = "linux")]
    {
        crate::native_linux::pg_other_databases(cfg)
    }
    #[cfg(not(target_os = "linux"))]
    {
        // The bundled psql as SENTIENT's own database user (any user may
        // list pg_database, and its password is always in the config; the
        // superuser's often is not), its password in the environment only.
        // -w: never prompt (a prompt with no console waits for ever), and a
        // time limit on top.
        let psql = cfg.pg_dir.join("bin").join(if cfg!(windows) { "psql.exe" } else { "psql" });
        if !psql.exists() {
            return Err(format!("psql is not where PostgreSQL was installed ({})", psql.display()));
        }
        let mut c = crate::sys::host_command_env(&psql, &[("PGPASSWORD", cfg.db_password.as_str()), ("PGCONNECT_TIMEOUT", "10")]);
        c.args(["-w", "-h", "127.0.0.1", "-p", &cfg.pg_port.to_string(), "-U", &cfg.db_user, "-d", &cfg.db_name, "-XAtqc", "SELECT datname FROM pg_database"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        let mut child = c.spawn().map_err(|e| format!("psql: {e}"))?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(100)),
                _ => {
                    let _ = child.kill();
                    return Err("PostgreSQL did not answer within 15 seconds when asked which databases it holds".into());
                }
            }
        }
        let out = child.wait_with_output().map_err(|e| format!("psql: {e}"))?;
        if !out.status.success() {
            let why = String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("").trim().to_string();
            return Err(if why.is_empty() { "psql failed".into() } else { why });
        }
        let all: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        Ok(crate::stack_order::other_databases(&all, &cfg.db_name))
    }
}

/// PostgreSQL is there but not running (stopped, failed, or its state could
/// not be read): what else it holds cannot be listed now. A stack stop
/// rightly sees nothing to keep then ([`pg_other_databases`] lists none);
/// removing PostgreSQL must not (crate users: the uninstall facts). Linux:
/// the PostgreSQL unit; Windows: the sentient-postgresql service, which
/// can hold other databases too (a shared PostgreSQL).
pub fn pg_stopped() -> bool {
    #[cfg(target_os = "linux")]
    {
        let s = crate::native_linux::pg_unit_state();
        s != "running" && s != "absent"
    }
    #[cfg(not(target_os = "linux"))]
    {
        pg_state_says_stopped(&service_state(PG_SERVICE))
    }
}

/// A Windows service state (service_state) that means the databases it
/// holds cannot be listed now.
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn pg_state_says_stopped(state: &str) -> bool {
    state != "running" && state != "absent"
}

/// Start, stop or restart the whole stack in order (crate::stack_order).
/// `stop_shared_pg`: stop a shared PostgreSQL anyway (Linux).
pub fn control_stack(sink: ProgressFn, cfg: &NativeConfig, action: &str, stop_shared_pg: bool) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        crate::native_linux::control_stack(sink, cfg, action, stop_shared_pg)
    }
    #[cfg(not(target_os = "linux"))]
    {
        // A PostgreSQL other databases use stays up (as on Linux), unless
        // the stop asks for it too.
        let keep = if crate::stack_order::stops_postgres(action) && !stop_shared_pg {
            crate::stack_order::keep_postgres(&pg_other_databases(cfg), false)
        } else {
            None
        };
        let steps = crate::stack_order::plan(action, cfg.flavor == Flavor::Clickhouse, keep.clone())?;
        if let Some(why) = &keep {
            sink(Progress::Log { line: why.clone() });
        }
        for s in &windows_steps(&steps) {
            run_windows_step(&sink, cfg, s)?;
        }
        sink(Progress::Done { message: crate::stack_order::done_message(action, &steps) });
        Ok(())
    }
}

/// One Windows action of a stack plan.
#[cfg_attr(target_os = "linux", allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum WinStep {
    /// `sc stop`, then wait until it reports stopped.
    StopService(&'static str),
    StartService(&'static str),
    /// The keep-alive task stops ClickHouse in WSL2 cleanly.
    StopClickHouse,
    /// The keep-alive task starts ClickHouse in WSL2 again.
    StartClickHouse,
    WaitPostgres,
    WaitClickHouse,
    WaitSentient,
}

/// A stack plan as Windows runs it: services by name, ClickHouse through
/// its WSL2 keep-alive task.
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn windows_steps(steps: &[crate::stack_order::Step]) -> Vec<WinStep> {
    use crate::stack_order::{Part, Step};
    steps
        .iter()
        .filter_map(|s| match s {
            Step::Stop(Part::Sentient) => Some(WinStep::StopService(APP_SERVICE)),
            Step::Stop(Part::ClickHouse) => Some(WinStep::StopClickHouse),
            Step::Stop(Part::Postgres) => Some(WinStep::StopService(PG_SERVICE)),
            Step::Start(Part::Postgres) => Some(WinStep::StartService(PG_SERVICE)),
            Step::Start(Part::ClickHouse) => Some(WinStep::StartClickHouse),
            Step::Start(Part::Sentient) => Some(WinStep::StartService(APP_SERVICE)),
            Step::Ready(Part::Postgres) => Some(WinStep::WaitPostgres),
            Step::Ready(Part::ClickHouse) => Some(WinStep::WaitClickHouse),
            Step::Ready(Part::Sentient) => Some(WinStep::WaitSentient),
            Step::KeepPostgres(_) => None,
        })
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn run_windows_step(sink: &ProgressFn, cfg: &NativeConfig, s: &WinStep) -> Result<(), String> {
    use crate::stack_order::{SENTIENT_READY_SECS, wait_until};
    let label = |svc: &str| if svc == APP_SERVICE { "SENTIENT" } else { "PostgreSQL" };
    match *s {
        WinStep::StopService(svc) => {
            if !service_exists(svc) {
                return Ok(());
            }
            step(sink, &format!("Stopping {}", label(svc)));
            let _ = sc(&["stop", svc]);
            if !wait_until(90, || matches!(service_state(svc).as_str(), "stopped" | "absent")) {
                return Err(format!("{} did not stop within a minute and a half.", label(svc)));
            }
        }
        WinStep::StartService(svc) => {
            if !service_exists(svc) {
                return Ok(());
            }
            step(sink, &format!("Starting {}", label(svc)));
            let _ = sc(&["start", svc]);
        }
        WinStep::StopClickHouse => {
            #[cfg(windows)]
            {
                step(sink, "Stopping ClickHouse");
                if !crate::clickhouse_wsl::stop_clickhouse(cfg.ch_http_port, std::time::Duration::from_secs(150), |_| {}) {
                    return Err("ClickHouse did not stop cleanly in time.".into());
                }
            }
        }
        WinStep::StartClickHouse => {
            #[cfg(windows)]
            {
                step(sink, "Starting ClickHouse");
                let task = crate::clickhouse_wsl::KEEPALIVE_TASK;
                let _ = sys::output("schtasks.exe", &["/end", "/tn", task]);
                let _ = sys::output("schtasks.exe", &["/run", "/tn", task]);
            }
        }
        WinStep::WaitPostgres => {
            if service_exists(PG_SERVICE) {
                let addr = std::net::SocketAddr::from(([127, 0, 0, 1], cfg.pg_port));
                let answers = || std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(1)).is_ok();
                if !wait_until(120, answers) {
                    return Err(format!("PostgreSQL did not answer on port {} within 2 minutes.", cfg.pg_port));
                }
            }
        }
        WinStep::WaitClickHouse => {
            if !wait_until(240, || crate::distro::clickhouse_answers(cfg.ch_http_port)) {
                return Err("ClickHouse did not answer within 4 minutes.".into());
            }
        }
        WinStep::WaitSentient => {
            step(sink, "Waiting for SENTIENT to answer");
            if !wait_until(SENTIENT_READY_SECS, || is_running(cfg.http_port)) {
                return Err(format!(
                    "SENTIENT was started but does not answer on port {} after {} minutes. Its log says why.",
                    cfg.http_port,
                    SENTIENT_READY_SECS / 60
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod stack_tests {
    use super::*;
    use crate::stack_order::plan;

    #[test]
    fn windows_stops_and_starts_the_services_in_order() {
        use WinStep::*;
        assert_eq!(windows_steps(&plan("stop", true, None).unwrap()), [StopService(APP_SERVICE), StopClickHouse, StopService(PG_SERVICE)]);
        assert_eq!(
            windows_steps(&plan("start", true, None).unwrap()),
            [StartService(PG_SERVICE), WaitPostgres, StartClickHouse, WaitClickHouse, StartService(APP_SERVICE), WaitSentient]
        );
        assert_eq!(
            windows_steps(&plan("restart", false, None).unwrap()),
            [StopService(APP_SERVICE), StopService(PG_SERVICE), StartService(PG_SERVICE), WaitPostgres, StartService(APP_SERVICE), WaitSentient]
        );
    }
}

pub fn logs(cfg: &NativeConfig, tail: u32) -> String {
    #[cfg(target_os = "linux")]
    {
        return crate::native_linux::logs(cfg, tail);
    }
    #[cfg(not(target_os = "linux"))]
    {
    let path = cfg.install_dir.join("logs").join(format!("{APP_SERVICE}.out.log"));
    let Ok(text) = std::fs::read_to_string(&path) else {
        return format!("no log file yet at {}", path.display());
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(tail as usize);
    lines[start..].join("\n")
    }
}

/// Replace the platform binaries and UI in place, then restart.
///
/// The database is untouched: the server applies pending migrations itself at
/// boot, exactly as the Docker mode relies on.
pub fn update(sink: ProgressFn, cfg: &NativeConfig, payload: &Path) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return crate::native_linux::update(sink, cfg, payload);
    }
    #[cfg(not(target_os = "linux"))]
    {
    step(&sink, "Stopping SENTIENT");
    let _ = sc(&["stop", APP_SERVICE]);
    std::thread::sleep(std::time::Duration::from_secs(3));

    step(&sink, "Replacing the platform files");
    for item in ["bin", "ui", "data"] {
        let from = payload.join(item);
        if !from.exists() {
            continue;
        }
        let to = cfg.install_dir.join(item);
        let _ = std::fs::remove_dir_all(&to);
        copy_tree(&from, &to)?;
    }

    step(&sink, "Starting SENTIENT");
    let _ = sc(&["start", APP_SERVICE]);
    sink(Progress::Done { message: "Update applied".into() });
    Ok(())
    }
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| format!("create {}: {e}", to.display()))?;
    for entry in std::fs::read_dir(from).map_err(|e| format!("read {}: {e}", from.display()))? {
        let entry = entry.map_err(|e| format!("read entry: {e}"))?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            copy_tree(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst).map_err(|e| format!("copy {}: {e}", src.display()))?;
        }
    }
    Ok(())
}

/// The Windows Firewall rules' group: SENTIENT's ports, open to other
/// computers (a service gets no "allow access" prompt, so without them
/// Windows Firewall drops every connection from the network).
pub const FIREWALL_GROUP: &str = "SENTIENT";

/// PowerShell that replaces the group's rules with one inbound rule per
/// port: `tcp` (web, MQTT) and `udp` (CoAP).
pub fn firewall_script(tcp: &[u16], udp: &[u16]) -> String {
    let mut s = format!("Remove-NetFirewallRule -Group '{FIREWALL_GROUP}' -ErrorAction SilentlyContinue; ");
    for (proto, ports) in [("TCP", tcp), ("UDP", udp)] {
        for p in ports.iter().filter(|p| **p > 0) {
            s.push_str(&format!(
                "New-NetFirewallRule -Group '{FIREWALL_GROUP}' -DisplayName 'SENTIENT {proto} {p}' -Direction Inbound -Action Allow -Protocol {proto} -LocalPort {p} | Out-Null; "
            ));
        }
    }
    s
}

/// PowerShell that writes the group's rules ([`firewall_script`]) only
/// when one is missing, off, or for another port, and prints "present" or
/// "added": what Repair and an update run on an install from before the
/// rules (idempotent: a second run finds them present).
pub fn ensure_firewall_script(tcp: &[u16], udp: &[u16]) -> String {
    let want: Vec<String> = [("TCP", tcp), ("UDP", udp)]
        .iter()
        .flat_map(|(proto, ports)| ports.iter().filter(|p| **p > 0).map(move |p| format!("'SENTIENT {proto} {p}'")))
        .collect();
    format!(
        "$want = @({}); $have = @(Get-NetFirewallRule -Group '{FIREWALL_GROUP}' -ErrorAction SilentlyContinue | Where-Object {{ $_.Enabled -eq 'True' -and $_.Action -eq 'Allow' -and $_.Direction -eq 'Inbound' }} | ForEach-Object {{ $_.DisplayName }}); \
         if (@($want | Where-Object {{ $have -notcontains $_ }}).Count -eq 0 -and $have.Count -eq $want.Count) {{ 'present' }} else {{ {}'added' }}",
        want.join(", "),
        firewall_script(tcp, udp)
    )
}

/// The ports [`open_firewall`] opens: (TCP: web and MQTT, UDP: CoAP).
#[cfg_attr(not(windows), allow(dead_code))]
fn firewall_ports(cfg: &NativeConfig) -> ([u16; 2], [u16; 1]) {
    ([cfg.http_port, cfg.mqtt_port], [cfg.coap_port])
}

#[cfg(windows)]
fn firewall_ps(script: &str) -> Result<String, String> {
    match sys::output_limited("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", script], std::time::Duration::from_secs(60)) {
        Some((true, out, _)) => Ok(sys::decode(&out)),
        Some((false, out, err)) => Err(format!("{} {}", sys::decode(&err).trim(), sys::decode(&out).trim())),
        None => Err("could not run powershell.exe".into()),
    }
}

/// Open SENTIENT's ports in Windows Firewall (web and MQTT over TCP,
/// CoAP over UDP).
#[cfg(windows)]
pub fn open_firewall(cfg: &NativeConfig) -> Result<(), String> {
    let (tcp, udp) = firewall_ports(cfg);
    firewall_ps(&firewall_script(&tcp, &udp)).map(|_| ())
}

/// [`open_firewall`] when a rule is missing (an install from before 0.9.2,
/// or rules removed by hand); true when it added them.
#[cfg(windows)]
pub fn ensure_firewall(cfg: &NativeConfig) -> Result<bool, String> {
    let (tcp, udp) = firewall_ports(cfg);
    let out = firewall_ps(&ensure_firewall_script(&tcp, &udp))?;
    Ok(out.trim().ends_with("added"))
}

/// Remove [`open_firewall`]'s rules.
#[cfg(windows)]
pub fn close_firewall() {
    let script = format!("Remove-NetFirewallRule -Group '{FIREWALL_GROUP}' -ErrorAction SilentlyContinue");
    let _ = sys::output_limited("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", &script], std::time::Duration::from_secs(60));
}

/// Stop and remove the SENTIENT service and its program folders; the
/// database is left to the caller.
#[cfg(not(target_os = "linux"))]
fn remove_platform(sink: &ProgressFn, cfg: &NativeConfig) {
    step(sink, "Stopping and removing the SENTIENT service");
    remove_uninstall_entry();
    #[cfg(windows)]
    close_firewall();
    let _ = sc(&["stop", APP_SERVICE]);
    std::thread::sleep(std::time::Duration::from_secs(2));
    let winsw = cfg.install_dir.join("services").join(format!("{APP_SERVICE}.exe"));
    if winsw.exists() {
        let _ = sys::output_limited(&winsw.to_string_lossy(), &["uninstall"], std::time::Duration::from_secs(60));
    } else if service_exists(APP_SERVICE) {
        let _ = sc(&["delete", APP_SERVICE]);
    }
    for item in ["bin", "ui", "conf", "services", "logs"] {
        let _ = remove_tree_retrying(&cfg.install_dir.join(item));
    }
}

/// Remove the platform but KEEP the database cluster and its data.
pub fn uninstall(sink: ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return crate::native_linux::uninstall(sink, cfg);
    }
    #[cfg(not(target_os = "linux"))]
    {
    remove_platform(&sink, cfg);
    // The kept cluster stays registered for a new install to reuse, but not
    // running: left on its port, it made that install refuse the port as
    // taken. The install starts it again and sets how it starts.
    if service_exists(PG_SERVICE) {
        step(&sink, "Stopping PostgreSQL (its data is kept)");
        let _ = sc(&["stop", PG_SERVICE]);
        for _ in 0..60 {
            if service_state(PG_SERVICE) == "stopped" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        let _ = sc(&["config", PG_SERVICE, "start=", "demand"]);
    }
    sink(Progress::Done {
        message: "SENTIENT removed. The database cluster was left in place.".into(),
    });
    Ok(())
    }
}

/// Full teardown, including PostgreSQL and every byte of data. Destructive.
pub fn cleanup(sink: ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return crate::native_linux::cleanup(sink, cfg);
    }
    #[cfg(not(target_os = "linux"))]
    {
    remove_platform(&sink, cfg);
    step(&sink, "Removing PostgreSQL");
    let _ = sc(&["stop", PG_SERVICE]);
    // `sc stop` only asks: the server keeps its files open until it has
    // shut down, and deleting them before that leaves the cluster behind.
    for _ in 0..60 {
        if matches!(service_state(PG_SERVICE).as_str(), "stopped" | "absent") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    std::thread::sleep(std::time::Duration::from_secs(2));
    let pg_ctl = cfg.pg_bin().join("pg_ctl.exe");
    if pg_ctl.exists() {
        let _ = sys::output_limited(
            &pg_ctl.to_string_lossy(),
            &["unregister", "-N", PG_SERVICE],
            std::time::Duration::from_secs(60),
        );
    } else if service_exists(PG_SERVICE) {
        let _ = sc(&["delete", PG_SERVICE]);
    }
    // Windows can still hold handles for a moment after a service stops, so a
    // single remove_dir_all can leave the tree half-deleted. Retry briefly.
    let left: Vec<String> = [&cfg.pg_dir, &cfg.install_dir, &cfg.state_dir]
        .into_iter()
        .filter(|dir| !remove_tree_retrying(dir))
        .map(|dir| dir.display().to_string())
        .collect();
    if !left.is_empty() {
        return Err(format!(
            "Could not delete {} (still in use). Restart Windows and delete it by hand: a new install would otherwise reuse the old database.",
            left.join(" and ")
        ));
    }
    sink(Progress::Done { message: "Everything removed.".into() });
    Ok(())
    }
}

/// Uninstall, part by part (crate::removal): SENTIENT's service and program
/// folders only. Its database stays as it is.
pub fn remove_sentient_only(sink: ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        crate::native_linux::uninstall(sink, cfg)
    }
    #[cfg(not(target_os = "linux"))]
    {
        remove_platform(&sink, cfg);
        let _ = remove_tree_retrying(&cfg.state_dir.join("downloads"));
        Ok(())
    }
}

/// The folders under the bundled PostgreSQL that are its program (all but
/// `data`): removed with it, the data folder only when it is not kept.
pub fn pg_program_entries(entries: &[String], keep_data: bool) -> Vec<String> {
    entries.iter().filter(|e| !(keep_data && e.eq_ignore_ascii_case("data"))).cloned().collect()
}

/// Windows: remove the bundled PostgreSQL. Stop its service and wait, end a
/// `postgres.exe` of this cluster still running, unregister the service,
/// delete the program and (unless `keep_data`) the data folder.
#[cfg(not(target_os = "linux"))]
pub fn remove_postgres_windows(sink: &ProgressFn, cfg: &NativeConfig, keep_data: bool) -> Result<(), String> {
    step(sink, "Stopping and removing PostgreSQL");
    let _ = sc(&["stop", PG_SERVICE]);
    for _ in 0..60 {
        if matches!(service_state(PG_SERVICE).as_str(), "stopped" | "absent") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    // A postgres.exe of this cluster that outlived its service.
    let ps = format!(
        "Get-Process postgres -ErrorAction SilentlyContinue | Where-Object {{ $_.Path -like '{}*' }} | Stop-Process -Force -ErrorAction SilentlyContinue",
        cfg.pg_dir.display().to_string().replace('\'', "''")
    );
    let _ = sys::output("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", &ps]);
    std::thread::sleep(std::time::Duration::from_secs(2));
    let pg_ctl = cfg.pg_bin().join("pg_ctl.exe");
    if pg_ctl.exists() {
        let _ = sys::output_limited(&pg_ctl.to_string_lossy(), &["unregister", "-N", PG_SERVICE], std::time::Duration::from_secs(60));
    }
    if service_exists(PG_SERVICE) {
        let _ = sc(&["delete", PG_SERVICE]);
    }
    let names: Vec<String> = std::fs::read_dir(&cfg.pg_dir)
        .map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    let left: Vec<String> = pg_program_entries(&names, keep_data)
        .into_iter()
        .map(|n| cfg.pg_dir.join(n))
        .filter(|p| if p.is_dir() { !remove_tree_retrying(p) } else { std::fs::remove_file(p).is_err() })
        .map(|p| p.display().to_string())
        .collect();
    if !keep_data {
        let _ = std::fs::remove_dir(&cfg.pg_dir);
    }
    if !left.is_empty() {
        return Err(format!("Could not delete {} (still in use). Restart Windows and delete it by hand.", left.join(" and ")));
    }
    log(sink, if keep_data { "PostgreSQL's data folder is kept." } else { "PostgreSQL and its data are removed." });
    Ok(())
}

/// Windows: the bundled PostgreSQL stays installed but stopped and not
/// started with Windows (a new install starts it again and reuses it).
#[cfg(not(target_os = "linux"))]
pub fn park_postgres_windows(sink: &ProgressFn) {
    if service_exists(PG_SERVICE) {
        step(sink, "Stopping PostgreSQL (it stays installed)");
        let _ = sc(&["stop", PG_SERVICE]);
        for _ in 0..60 {
            if service_state(PG_SERVICE) == "stopped" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        let _ = sc(&["config", PG_SERVICE, "start=", "demand"]);
    }
}

/// What an earlier SENTIENT install left of its own services and PostgreSQL
/// cluster (no installation record any more), for Setup's "Remove the
/// earlier install". Descriptions, empty when there is nothing.
#[cfg(windows)]
pub fn leftovers(default_pg_dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    if service_exists(APP_SERVICE) {
        found.push(format!("SENTIENT service ({APP_SERVICE}): installed, {}", state_words(&service_state(APP_SERVICE))));
    }
    let pg = leftover_pg_dir().unwrap_or_else(|| default_pg_dir.to_path_buf());
    if service_exists(PG_SERVICE) {
        let state = service_state(PG_SERVICE);
        let port = cluster_port(&pg.join("data"));
        found.push(if state == "running" {
            format!("PostgreSQL service ({PG_SERVICE}): running, holds port {port}")
        } else {
            format!("PostgreSQL service ({PG_SERVICE}): {}", state_words(&state))
        });
    }
    if pg.join("data").join("PG_VERSION").exists() {
        found.push(format!("PostgreSQL data in {} ({})", pg.display(), size_words(dir_size_kb(&pg) * 1024)));
    } else if pg.join("bin").exists() || pg.join("data").exists() {
        // An install that stopped before its database was created.
        found.push(format!("A PostgreSQL folder in {} without a database, from an install that did not finish", pg.display()));
    }
    found
}

/// "running" → "running"; "stopped" → "stopped, does not run".
#[cfg_attr(not(windows), allow(dead_code))]
fn state_words(state: &str) -> String {
    match state {
        "running" => "running".into(),
        "stopped" => "stopped".into(),
        "start_pending" => "starting".into(),
        "stop_pending" => "stopping".into(),
        other => other.replace('_', " "),
    }
}

/// The port a cluster's `postgresql.conf` names (5432 when it does not).
#[cfg_attr(not(windows), allow(dead_code))]
fn cluster_port(data: &Path) -> u16 {
    let conf = std::fs::read_to_string(data.join("postgresql.auto.conf")).unwrap_or_default()
        + &std::fs::read_to_string(data.join("postgresql.conf")).unwrap_or_default();
    conf.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter_map(|l| l.strip_prefix("port"))
        .filter_map(|rest| rest.trim_start().strip_prefix('=').map(|v| v.trim().trim_matches('\'')))
        .find_map(|v| v.parse().ok())
        .unwrap_or(5432)
}

/// "1.2 GB", "310 MB", "12 KB".
pub fn size_words(bytes: u64) -> String {
    crate::size::label(bytes)
}

/// The PostgreSQL folder the leftover service runs from (`-D <pg>\data`).
#[cfg(windows)]
fn leftover_pg_dir() -> Option<PathBuf> {
    let (ok, out, _) = sc(&["qc", PG_SERVICE])?;
    if !ok {
        return None;
    }
    pg_dir_from_qc(&sys::decode(&out))
}

/// The folder above `-D <data>` in `sc qc` output.
#[cfg_attr(not(windows), allow(dead_code))]
fn pg_dir_from_qc(text: &str) -> Option<PathBuf> {
    let line = text.lines().find(|l| l.contains("BINARY_PATH_NAME"))?;
    let after = line.split(" -D ").nth(1)?.trim();
    let data = if let Some(rest) = after.strip_prefix('"') { rest.split('"').next()? } else { after.split_whitespace().next()? };
    let data = data.replace('\\', "/");
    Path::new(&data).parent().map(|p| PathBuf::from(p.to_string_lossy().replace('/', "\\")))
}

#[cfg(test)]
mod leftover_tests {
    #[test]
    fn a_clusters_port_comes_from_its_configuration() {
        let dir = std::env::temp_dir().join(format!("spm-port-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(super::cluster_port(&dir), 5432);
        std::fs::write(dir.join("postgresql.conf"), "#port = 1\nport = 5433   # chosen\n").unwrap();
        assert_eq!(super::cluster_port(&dir), 5433);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(super::size_words(1 << 30), "1.0 GB");
        assert_eq!(super::size_words(310 << 20), "310 MB");
    }

    #[test]
    fn the_cluster_folder_comes_from_the_service_command_line() {
        let qc = "SERVICE_NAME: sentient-postgresql\r\n        BINARY_PATH_NAME   : \"C:\\PostgreSQL\\18\\bin\\pg_ctl.exe\" runservice -N \"sentient-postgresql\" -D \"C:\\PostgreSQL\\18\\data\" -w\r\n";
        assert_eq!(super::pg_dir_from_qc(qc).unwrap().to_string_lossy(), r"C:\PostgreSQL\18");
        assert!(super::pg_dir_from_qc("BINARY_PATH_NAME : x.exe").is_none());
    }
}

/// Remove what [`leftovers`] found: both services, then the PostgreSQL
/// folder (the whole folder only when it is the bundled one, with its
/// `bin\pg_ctl.exe`; otherwise its `data` alone). Destructive.
#[cfg(windows)]
pub fn remove_leftovers(sink: &ProgressFn, default_pg_dir: &Path) -> Result<(), String> {
    let pg = leftover_pg_dir().unwrap_or_else(|| default_pg_dir.to_path_buf());
    if service_exists(APP_SERVICE) {
        step(sink, "Removing the earlier SENTIENT service");
        let _ = sc(&["stop", APP_SERVICE]);
        std::thread::sleep(std::time::Duration::from_secs(3));
        let _ = sc(&["delete", APP_SERVICE]);
    }
    if service_exists(PG_SERVICE) {
        step(sink, "Removing the earlier PostgreSQL service");
        let _ = sc(&["stop", PG_SERVICE]);
        for _ in 0..60 {
            if matches!(service_state(PG_SERVICE).as_str(), "stopped" | "absent") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
        let pg_ctl = pg.join("bin").join("pg_ctl.exe");
        if pg_ctl.exists() {
            let _ = sys::output_limited(&pg_ctl.to_string_lossy(), &["unregister", "-N", PG_SERVICE], std::time::Duration::from_secs(60));
        }
        if service_exists(PG_SERVICE) {
            let _ = sc(&["delete", PG_SERVICE]);
        }
    }
    // The whole cluster folder when it is SENTIENT's (its programs are in
    // it, or there is no database in it: an install that did not finish);
    // otherwise only its data folder.
    let target = if pg.join("bin").join("pg_ctl.exe").exists() || !pg.join("data").join("PG_VERSION").exists() { pg.clone() } else { pg.join("data") };
    if target.exists() {
        step(sink, &format!("Deleting {}", target.display()));
        if !remove_tree_retrying(&target) {
            return Err(format!("Could not delete {} (still in use). Restart Windows and press Remove again.", target.display()));
        }
    }
    Ok(())
}

/// Delete a directory tree, tolerating the handles Windows may still hold for a
/// short while after a service stops. Without the retry the first pass deletes
/// most of the tree and leaves the root behind, which then reads as "the
/// uninstall did not work".
/// Returns whether the tree is gone.
fn remove_tree_retrying(dir: &Path) -> bool {
    for attempt in 0..10 {
        if !dir.exists() {
            return true;
        }
        if std::fs::remove_dir_all(dir).is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(500 * (attempt + 1)));
    }
    !dir.exists()
}

/// What an offline bundle has to contain for [`setup`] and [`deploy`] to run
/// with no network at all. Surfaced so the packaging step and the preflight
/// check agree on one list instead of drifting apart.
pub fn required_bundle_files() -> Vec<String> {
    if cfg!(windows) {
        vec![PG_ZIP.into(), TSDB_ZIP.into(), WINDOWS_PAYLOAD.into()]
    } else {
        // Databases come from the distribution's packages on Linux; only the
        // platform itself has to be carried.
        vec![linux_payload_name()]
    }
}

/// The Windows payload (server, tools, UI, data, service wrapper), named
/// like the Linux one from SENTIENT 4.4.1.3 on.
pub const WINDOWS_PAYLOAD: &str = "sentient-payload-windows-x86_64.tar";
/// Its name in releases and packages before 4.4.1.3.
pub const WINDOWS_PAYLOAD_OLD: &str = "sentient-payload.tar";

/// The names a required file may have, the current one first: the Windows
/// payload also under its old name (releases and packages made before the
/// rename), every other file under its one name.
pub fn names_of(file: &str) -> Vec<&str> {
    if file == WINDOWS_PAYLOAD || file == WINDOWS_PAYLOAD_OLD {
        vec![WINDOWS_PAYLOAD, WINDOWS_PAYLOAD_OLD]
    } else {
        vec![file]
    }
}

/// Which name of `file` (see [`names_of`]) `has` says is there, the current
/// one preferred.
pub fn present_name<'a>(file: &'a str, has: impl Fn(&str) -> bool) -> Option<&'a str> {
    names_of(file).into_iter().find(|n| has(n))
}

/// Whether `dir` holds every file of an offline bundle (under any of its names).
pub fn bundle_complete(dir: &Path) -> bool {
    required_bundle_files().iter().all(|f| present_name(f, |n| dir.join(n).exists()).is_some())
}

/// The Windows payload in `dir`, under its current or its old name.
pub fn windows_payload_in(dir: &Path) -> Option<PathBuf> {
    present_name(WINDOWS_PAYLOAD, |n| dir.join(n).exists()).map(|n| dir.join(n))
}

/// `sentient-payload-linux-<arch>.tar` — the Linux counterpart of
/// [`WINDOWS_PAYLOAD`], arch-tagged because a Pi and a PC need different
/// binaries and one bundle directory may hold both.
pub fn linux_payload_name() -> String {
    format!("sentient-payload-linux-{}.tar", std::env::consts::ARCH)
}

/// Where a bundled payload lives: a `payload` directory beside the Platform
/// Manager's own executable, which is what the installer lays down for an
/// offline install. Returns None when this is an online build.
pub fn bundled_payload_dir() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(beside) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("payload"))) {
        candidates.push(beside);
    }
    // A Linux package installs the binary in /usr/bin; its payload lives in
    // the package's own share directory instead.
    #[cfg(not(windows))]
    {
        candidates.push(PathBuf::from("/usr/share/sentient-platform-manager/payload"));
        candidates.push(PathBuf::from("/opt/sentient-platform-manager/payload"));
    }
    candidates.into_iter().find(|dir| bundle_complete(dir))
}

/// Unpack the SENTIENT payload (server, installer, UI, data, service wrapper)
/// into the install directory.
///
/// The engine downloads PostgreSQL and TimescaleDB from their vendors, but
/// SENTIENT itself has to come from us — from the bundle for an offline
/// install, or later from a release manifest for an online one. Without this
/// step `deploy` would reach the schema installer and find nothing to run.
fn stage_payload(sink: &ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    let staged = cfg.app_bin().join("sentient-install.exe").exists();
    let ArtifactSource::Bundled { dir } = &cfg.source else {
        if staged {
            return Ok(());                  // nothing to compare against
        }
        return Err(
            "The SENTIENT program files are missing and this is not an offline \
             bundle. Use the offline installer, or configure a release manifest."
                .into(),
        );
    };
    let tar = windows_payload_in(dir).ok_or_else(|| format!("the offline bundle is missing {}", dir.join(WINDOWS_PAYLOAD).display()))?;
    // Already staged only when the files came from THIS payload: program
    // files left by an earlier install (4.4.3.10 on a machine installing
    // 4.4.3.17) were kept before, and the old server ran under the new
    // version number.
    let marker = cfg.install_dir.join(STAGED_PAYLOAD_MARKER);
    let payload_sha = crate::manifest::sha256_file(&tar)?;
    if staged && std::fs::read_to_string(&marker).is_ok_and(|m| m.trim().eq_ignore_ascii_case(&payload_sha)) {
        return Ok(());
    }
    if staged {
        sink(Progress::Log { line: "Program files from another SENTIENT version are here: replacing them with this one".into() });
        // Windows will not overwrite a running sentient-server.exe (a Repair
        // of an install from before the marker gets here with it running).
        if service_exists(APP_SERVICE) && service_state(APP_SERVICE) != "stopped" {
            stop_server(sink, cfg)?;
        }
    }
    step(sink, "Unpacking the SENTIENT program files");
    std::fs::create_dir_all(&cfg.install_dir)
        .map_err(|e| format!("create {}: {e}", cfg.install_dir.display()))?;
    let (ok, _, err) = sys::output_tracked(
        "tar.exe",
        &["-xf", &tar.to_string_lossy(), "-C", &cfg.install_dir.to_string_lossy()],
    )
    .ok_or_else(|| "could not run tar.exe".to_string())?;
    if !ok {
        return Err(format!("unpacking the payload failed: {}", sys::decode(&err)));
    }
    if !cfg.app_bin().join("sentient-install.exe").exists() {
        return Err("the payload unpacked but sentient-install.exe is not where expected".into());
    }
    std::fs::write(&marker, format!("{payload_sha}\n")).map_err(|e| format!("write {}: {e}", marker.display()))?;
    Ok(())
}

/// In the install directory: the SHA-256 of the payload its program files
/// were unpacked from.
const STAGED_PAYLOAD_MARKER: &str = ".payload-sha256";

/// Preflight for the offline path: report anything the bundle is missing before
/// the user commits to an install, rather than failing halfway through.
pub fn verify_bundle(src: &ArtifactSource) -> Result<(), String> {
    let ArtifactSource::Bundled { dir } = src else {
        return Ok(());
    };
    let missing: Vec<String> = required_bundle_files()
        .into_iter()
        .filter(|f| present_name(f, |n| dir.join(n).exists()).is_none())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the offline bundle is incomplete, missing: {}",
            missing.join(", ")
        ))
    }
}

/// A new secret (JWT signing key, database and ClickHouse passwords): 32
/// bytes from the operating system's random source, as URL-safe base64
/// without padding (43 characters of `A-Z a-z 0-9 - _`).
pub fn generate_secret() -> String {
    use base64::Engine;
    let mut bytes = [0u8; 32];
    // The OS random source (getrandom(2) / BCryptGenRandom). Without it no
    // secret is safe to make, so failing loudly is the only right answer.
    getrandom::getrandom(&mut bytes).expect("the operating system's random source is not available");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod secret_tests {
    use super::generate_secret;

    #[test]
    fn a_secret_is_32_random_bytes_in_url_safe_base64() {
        let a = generate_secret();
        // 32 bytes → 43 characters without padding.
        assert_eq!(a.len(), 43);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'), "{a}");
        assert_ne!(a, generate_secret());
    }
}

/// True when this build can offer the native mode at all.
pub fn supported() -> bool {
    cfg!(any(windows, target_os = "linux"))
}

#[allow(dead_code)]
fn _assert_offline_helper_used(s: &ArtifactSource) -> bool {
    s.is_offline()
}

#[cfg(test)]
mod start_delay_tests {
    #[test]
    fn a_stopped_or_unknown_windows_postgres_service_counts_as_stopped() {
        assert!(!super::pg_state_says_stopped("running"));
        assert!(!super::pg_state_says_stopped("absent"));
        for s in ["stopped", "stop_pending", "start_pending", "paused", "unknown"] {
            assert!(super::pg_state_says_stopped(s), "{s}");
        }
    }

    use super::*;

    #[test]
    fn delays_go_to_schtasks_and_back() {
        assert_eq!(schtasks_delay(15), "0000:15");
        assert_eq!(schtasks_delay(75), "0001:15");
        assert_eq!(schtasks_delay(3600), "0060:00");
        let xml = |d: &str| format!("<Triggers><BootTrigger><Enabled>true</Enabled><Delay>{d}</Delay></BootTrigger></Triggers>");
        assert_eq!(task_delay_secs(&xml("PT15S")), Some(15));
        assert_eq!(task_delay_secs(&xml("PT1M15S")), Some(75));
        assert_eq!(task_delay_secs(&xml("PT1H")), Some(3600));
        assert_eq!(task_delay_secs("<Triggers/>"), None);
        assert_eq!(task_delay_secs(&xml("P1D")), None);
    }
}

#[cfg(test)]
mod firewall_tests {
    use super::*;

    #[test]
    fn the_firewall_script_replaces_the_group_with_one_rule_per_port() {
        let s = firewall_script(&[8080, 1883, 0], &[5683]);
        assert!(s.starts_with("Remove-NetFirewallRule -Group 'SENTIENT'"));
        assert!(s.contains("-DisplayName 'SENTIENT TCP 8080' -Direction Inbound -Action Allow -Protocol TCP -LocalPort 8080"));
        assert!(s.contains("-Protocol TCP -LocalPort 1883"));
        assert!(s.contains("-Protocol UDP -LocalPort 5683"));
        assert!(!s.contains("LocalPort 0"));
    }

    #[test]
    fn repair_and_update_add_the_rules_only_when_one_is_missing() {
        let s = ensure_firewall_script(&[8080, 1883], &[5683]);
        assert!(s.starts_with("$want = @('SENTIENT TCP 8080', 'SENTIENT TCP 1883', 'SENTIENT UDP 5683');"));
        assert!(s.contains("Get-NetFirewallRule -Group 'SENTIENT'"));
        // Present: nothing is written; else the whole group, then "added".
        let (check, write) = s.split_once("{ 'present' } else { ").unwrap();
        assert!(!check.contains("New-NetFirewallRule") && !check.contains("Remove-NetFirewallRule"));
        assert!(write.starts_with("Remove-NetFirewallRule -Group 'SENTIENT'") && write.ends_with("'added' }"));
        assert!(write.contains("-Protocol UDP -LocalPort 5683"));
    }
}

#[cfg(test)]
mod payload_name_tests {
    use super::*;

    #[test]
    fn the_windows_payload_has_two_names_the_new_one_first() {
        assert_eq!(names_of(WINDOWS_PAYLOAD), vec![WINDOWS_PAYLOAD, WINDOWS_PAYLOAD_OLD]);
        assert_eq!(names_of(WINDOWS_PAYLOAD_OLD), vec![WINDOWS_PAYLOAD, WINDOWS_PAYLOAD_OLD]);
        assert_eq!(names_of(PG_ZIP), vec![PG_ZIP]);
        // Both there: the new one; only the old one (a release or package
        // from before 4.4.1.3): that one; neither: none.
        assert_eq!(present_name(WINDOWS_PAYLOAD, |_| true), Some(WINDOWS_PAYLOAD));
        assert_eq!(present_name(WINDOWS_PAYLOAD, |n| n == WINDOWS_PAYLOAD_OLD), Some(WINDOWS_PAYLOAD_OLD));
        assert_eq!(present_name(WINDOWS_PAYLOAD, |_| false), None);
    }

    #[test]
    fn a_bundle_folder_takes_the_payload_under_either_name() {
        let dir = std::env::temp_dir().join(format!("spm-payload-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(windows_payload_in(&dir), None);
        std::fs::write(dir.join(WINDOWS_PAYLOAD_OLD), b"x").unwrap();
        assert_eq!(windows_payload_in(&dir), Some(dir.join(WINDOWS_PAYLOAD_OLD)));
        std::fs::write(dir.join(WINDOWS_PAYLOAD), b"x").unwrap();
        assert_eq!(windows_payload_in(&dir), Some(dir.join(WINDOWS_PAYLOAD)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod connectivity_tests {
    /// The chosen MQTT and CoAP ports go into the connectivity settings,
    /// checked after; a non-default port that did not land fails.
    #[test]
    fn the_ports_go_into_the_connectivity_settings() {
        let sql = super::connectivity_sql(11883, 15683);
        assert!(sql.contains("jsonb_build_object('port', 11883)") && sql.contains("jsonb_build_object('port', 15683)"), "{sql}");
        assert!(sql.contains("key = 'connectivity'") && sql.contains("RAISE EXCEPTION"), "{sql}");
        assert!(!sql.contains("{{"), "braces escaped once: {sql}");
    }
}
