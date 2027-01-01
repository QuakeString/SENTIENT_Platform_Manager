// Copyright © 2016-2026 The SENTIENT Authors

//! `--job …`: the maintenance work without a window, for servers without a
//! desktop and for scripts. Progress goes to standard output, one line per
//! step or log line; the exit code is 0 on success.
//!
//! `--json` first writes progress as JSON lines instead (the manager reads
//! them when it runs a job as root on Linux, crate::rootjob).
//!
//! ```text
//! --job [--json] install <plan.json> [--staged]
//!                                       (unattended install; the wizard's plan. --staged: its
//!                                       passwords from install-secrets, the plan file removed)
//! --job install-secrets                 (an install's passwords, one JSON line on standard input)
//! --job install-facts-json [<port>:<name>,…] (what can be installed on this server)
//! --job diagnose-fix <fix json>         (a failure's one-click fix, as the error panel offers it)
//! --job install-manager [--no-shortcuts] (the Platform Manager alone)
//! --job remove-manager                  (the Platform Manager installed alone)
//! --job [--json] migrate <stock|timescaledb|clickhouse>
//! --job resume-migration
//! --job update [<package folder> | --latest | --version <release>] [--accept-breaking]
//! --job rollback                        (back to what the last update replaced)
//! --job rollback-info
//! --job find-existing                   (SENTIENT instances the Platform Manager does not manage yet)
//! --job add-existing [<n> | --native] [--pg-admin-password-stdin]
//!                                       (add the n-th one found, 1 by default, or the native one;
//!                                       the PostgreSQL admin password as one line on standard input.
//!                                       Without it, an unknown one is replaced by a new one)
//! --job add-if-one [--pg-admin-password-stdin]
//!                                       (add the one SENTIENT found; when it needs the PostgreSQL
//!                                       admin password, a "@@NEEDS-PG-ADMIN <kind> | <location>"
//!                                       log line and exit 0, crate::adopt::NEEDS_PG_ADMIN)
//! --job open-at-signin <kiosk|window|off> (open SENTIENT when someone signs in)
//! --job auto-signin <account|off>       (sign in by itself after a restart; on Windows
//!                                       the password comes from SPM_AUTOSIGNIN_PASSWORD)
//! --job take-over-compose               (an added Docker instance: use SPM's compose file)
//! --job agent-info                      (version, commit and agent PROTOCOL, as JSON)
//! --job serve                           (requests on standard input, answers on standard output,
//!                                       one JSON line each: crate::remote::serve)
//! --job agents                          (the server agents this package carries, written out)
//! --job kept
//! --job remove-kept <name>
//! --job uninstall [--delete-data]       (everything Setup installed but the Platform Manager;
//!                                       the data kept unless --delete-data)
//! --job package-identity [<label>]    (Microsoft Store build: the package identity, and where
//!                                       writes to ProgramData, HKLM and HKCU really land)
//! --job msix-manifest --template <file> --out <file> --version <v> --identity-name <name>
//!       --publisher <CN=...> --publisher-display-name <name>
//!                                       (the Store package's AppxManifest.xml)
//! --job uninstall --parts sentient,postgres,clickhouse,gateway,shortcuts,manager
//!       [--keep-files] [--keep-pg-data] [--keep-ch-data] [--delete-recordings] [--wsl-distro] [--wsl]
//!                                       (the parts picked; pg-database / ch-database drop only
//!                                       SENTIENT's database in one Setup did not install)
//! ```

use std::path::PathBuf;
use std::sync::Arc;

use sentient_installer_core::progress::{Progress, ProgressFn};
use sentient_installer_core::stack::Flavor;

use sentient_installer_core::native::safe_update::RollbackPoint;

use crate::installation::InstallationRecord;

/// `--file <path>`: a gateway file at hand instead of a release.
fn file_arg(args: &[String]) -> Option<&String> {
    args.windows(2).find(|w| w[0] == "--file").map(|w| &w[1])
}

/// The gateway in that file, when this computer can take it.
fn gateway_file_offer(args: &[String]) -> Result<sentient_installer_core::gateway::Offer, String> {
    use sentient_installer_core::{gateway, gateway_file};
    let f = gateway_file::read(std::path::Path::new(file_arg(args).ok_or(USAGE)?))?;
    let can = gateway::can_run();
    let here = gateway_file::Target { windows: cfg!(windows), machine: std::env::consts::ARCH.into(), native: Some(can.native), docker: Some(can.docker) };
    match f.unfit(&here) {
        Some(why) => Err(why),
        None => Ok(gateway::Offer::of_file(f)),
    }
}

/// Removes a file a Platform Manager copied here for this job, however the
/// job ends. Only its own: by the name it gives them.
struct Uploaded(Option<std::path::PathBuf>);

impl Uploaded {
    fn of(args: &[String]) -> Self {
        Uploaded(file_arg(args).map(std::path::PathBuf::from).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(crate::remote::GATEWAY_FILE))))
    }
}

impl Drop for Uploaded {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

const USAGE: &str = "usage: --job install <plan.json> [--staged] | install-secrets (one JSON line on stdin) | install-facts-json [<port>:<name>,…] | diagnose-fix <fix json> | install-manager [--no-shortcuts] | remove-manager | migrate <stock|timescaledb|clickhouse> | resume-migration | migrate-preflight | movedata-json | movedata-check <store> <folder> | movedata-estimate <store=folder,…> | move-data <store=folder,…> | move-data-remove-old <folder> | move-data-cancel | \
update [<package folder> | --latest | --version <release>] [--accept-breaking] [--no-delta] | rollback | rollback-info | backup <file> | restore <file> <database> [<key file>] | \
use-restored <database> | restore-inspect <backup> [--passphrase-file <file> | --passphrase-stdin] | restore-precheck <request.json> [--passphrase-file <file>] | restore-run <request.json> [--passphrase-file <file> | --passphrase-stdin] | restore-history-json | restore-log <id> | restore-cancel | restore-remove-db <name> | backup-list <folder> | find-existing | add-if-one [--pg-admin-password-stdin] | add-existing [<n> | --native] [--pg-admin-password-stdin] | take-over-compose [--compose <file>] [--db-password-file <file>] [--ch-password-file <file>] | takeover-plan [--compose <file>] | takeover-check-password [--clickhouse] --db-password-file <file> | open-at-signin <kiosk|window|off> | auto-signin <account|off> | repair | control <start|stop|restart> [--stop-shared-pg] | service <start|stop|restart> <name> | uninstall [--delete-data] | uninstall --parts <sentient,postgres,pg-database,clickhouse,ch-database,gateway,shortcuts,wsl-distro,wsl,manager> [--keep-files] [--keep-pg-data] [--keep-ch-data] [--delete-recordings] [--wsl-distro] [--wsl] | uninstall-facts-json | apply-settings <file.json> | apply-changes | scheduled-backup | backup-schedule | backup-auto <off|HH:MM> <keep> <everything|last90|configuration> | backup-verify <backup> | backup-delete <backup> | backup-folder <folder> <move|leave> | dir-list <folder> | dir-mkdir <folder> <name> | dir-make-writable <folder> [<uid>] | licence-api --request-stdin | --request-file <file> | admin <sentient-admin args> | replace <backup> [--delete-old] [--passphrase-stdin] | status-json | monitor-json | stats-live [system|services|db] | stats-sample | stats-history <seconds> | stats-install | server-info-json | server-boot-json | server-power <reboot|poweroff> | docker-restart | system-updates | services-json | dbstatus-json | backups-json | backup-details <file> | settings-json | logs [<lines>] | kept | remove-kept <name> | agent-info | agents | serve | pg-others-json | \
gateway-status | gateway-install-secrets (one JSON line on stdin) | gateway-install <host> <port> [--version <release> | --file <path>] [--staged] | gateway-install-native <host> <port> [--version <release>] [--staged | --secrets-stdin] | gateway-add <host> <port> [--native] [--version <release>] [--staged | --secrets-stdin] | gateway-list-json | gateway-one <id> <gateway job> | gateway-update-each <version> <id>... | gateway-rename (the name on stdin) | gateway-update [<version>] [--no-delta] | gateway-control <start|stop|restart> | gateway-remove [--delete-data] [--remove-image] | gateway-adopt | gateway-take-over [--warn-only] [--container <name>] | gateway-settings-json | gateway-apply <plan.json> | gateway-ui-password (the password on stdin) | gateway-test

Administrator password (native Linux): a job typed in a terminal may ask for it, once for the
whole job. Started without a terminal (a script, a timer, a service), a job never asks: a step
that needs root then fails and says so. Run such a job from a terminal, or as root.";

/// A console for the output, only when there is nowhere else to write: a
/// windowed build started from a console with its output not redirected.
/// The agent (a console program) already has the console, and a piped
/// run (crate::remote) has its pipes: both are left as they are, so the
/// agent never takes over the console it shares with the shell that
/// started it (a windowed program attached to it wrote over the lines
/// that shell printed after it).
fn attach_console() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn AttachConsole(process_id: u32) -> i32;
            fn GetConsoleWindow() -> *mut core::ffi::c_void;
            fn GetStdHandle(which: u32) -> *mut core::ffi::c_void;
        }
        const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
        // SAFETY: plain queries; ATTACH_PARENT_PROCESS fails harmlessly with
        // no parent console.
        unsafe {
            let out = GetStdHandle(STD_OUTPUT_HANDLE);
            let no_output = out.is_null() || out as isize == -1;
            if no_output && GetConsoleWindow().is_null() {
                AttachConsole(u32::MAX);
            }
        }
    }
}

/// The job's last output lines, for the diagnosis of a failure.
static TAIL: std::sync::Mutex<std::collections::VecDeque<String>> = std::sync::Mutex::new(std::collections::VecDeque::new());

fn remember(p: &Progress) {
    if let Progress::Log { line } = p {
        if let Ok(mut t) = TAIL.lock() {
            if t.len() >= 200 {
                t.pop_front();
            }
            t.push_back(line.clone());
        }
    }
}

/// A failed job: what went wrong and the fix
/// (sentient_installer_core::diagnose), then the error. With `--json` the
/// diagnosis is one `DIAG\t<json>` line the window reads (and shows in its
/// error panel); a root copy of this program that already sent one is not
/// diagnosed twice.
/// Whether a failed job printed nothing but its own error: every line it
/// printed is part of the message `error` (or it printed none).
pub(crate) fn own_message_only(error: &str, shown: &[String]) -> bool {
    shown.iter().map(|l| l.trim()).filter(|l| !l.is_empty()).all(|l| error.contains(l.trim_start_matches("!! ")))
}

fn report_failure(e: String, json: bool, sink: &ProgressFn) {
    use sentient_installer_core::diagnose::{self, Diagnosis, Fix};
    if cancelled() {
        let message = sentient_installer_core::cancel::MESSAGE.to_string();
        return if json { sink(Progress::Error { message }) } else { failed(message) };
    }
    let lines: Vec<String> = TAIL.lock().map(|t| t.iter().cloned().collect()).unwrap_or_default();
    let d = match lines.iter().rev().find_map(|l| Diagnosis::decode(l)) {
        Some(d) => Some(d).filter(|_| !json),
        None => {
            let shown: Vec<String> = lines.into_iter().filter(|l| !l.starts_with(diagnose::DIAG_PREFIX)).collect();
            let d = diagnose::diagnose_failure(&e, &shown, crate::online::downloads_dir("").parent());
            // The job's own message with nothing else printed is its cause as
            // it is: no "not a cause the Platform Manager knows" around it.
            let own = !d.is_known() && own_message_only(&e, &shown);
            if own {
                None
            } else if json {
                sink(Progress::Log { line: d.encode() });
                None
            } else {
                Some(d)
            }
        }
    };
    if json {
        sink(Progress::Error { message: e });
        return;
    }
    failed(format!("{e}"));
    if let Some(d) = d {
        eprintln!("  Cause: {}", d.cause);
        if !d.why.trim().is_empty() {
            eprintln!("  Why:   {}", d.why);
        }
        for f in &d.fixes {
            match f {
                Fix::Action { label, action } => eprintln!("  Fix:   {label}  (--job diagnose-fix '{}')", serde_json::to_string(action).unwrap_or_default()),
                Fix::Command { label, command } => eprintln!("  Fix:   {label}: {command}"),
                Fix::Steps { text } => eprintln!("  Fix:   {text}"),
            }
        }
        if !d.is_known() {
            for l in &d.last_lines {
                eprintln!("  | {l}");
            }
        }
    }
}

fn printer() -> ProgressFn {
    Arc::new(|p| {
        remember(&p);
        print_plain(p)
    })
}

fn print_plain(p: Progress) {
    match p {
        Progress::Plan { .. } => {}
        Progress::Step { name } => println!("== {name}"),
        // Data lines of a root job (crate::kept::encode) are printed decoded.
        Progress::Log { line } if line.starts_with("KEPT\t") || line.starts_with("ROLLBACK\t") || line.starts_with("FOUND\t") || line.starts_with(sentient_installer_core::diagnose::DIAG_PREFIX) || crate::restore_flow::is_data(&line) => {}
        // Uninstall's check of what is left (crate::uninstall).
        Progress::Log { line } if sentient_installer_core::removal::Check::decode(&line).is_some() => {
            if let Some(c) = sentient_installer_core::removal::Check::decode(&line) {
                match (c.ok, c.fix) {
                    (true, _) => println!("   ok    {}", c.what),
                    (false, Some(fix)) => println!("   LEFT  {}\n         remove it with: {fix}", c.what),
                    (false, None) => println!("   LEFT  {}", c.what),
                }
            }
        }
        Progress::Log { line } => println!("   {}", crate::maintenance_ops::strip_ansi(&line)),
        Progress::Percent { .. } => {}
        Progress::Done { message } => println!("✓ {message}"),
        Progress::Error { message } => eprintln!("✗ {message}"),
        Progress::Warning { message, .. } => println!("! {message}"),
    }
}

/// The start of `gateway-settings-json`'s one line (the JSON follows).
pub const GW_SETTINGS_LINE: &str = "@@GW-SETTINGS ";
/// The same for `gateway-list-json` (crate::gateways::List).
pub const GW_LIST_LINE: &str = "@@GW-LIST ";

/// The error a job ended with, as it was told on standard error (for the
/// --json answer when the job printed none on standard output).
static LAST_FAILURE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// A --json job printed its Error line already.
static ERROR_SENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A job's failure: on standard error (a person reads it), and remembered
/// for [`run`], which also answers it as JSON for a window on another
/// computer (its follower reads only the job's standard output).
fn failed(message: String) {
    eprintln!("✗ {message}");
    if let Ok(mut f) = LAST_FAILURE.lock() {
        *f = Some(message);
    }
}

fn json_printer() -> ProgressFn {
    Arc::new(|p| {
        if matches!(p, Progress::Error { .. }) {
            ERROR_SENT.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        remember(&p);
        if let Ok(line) = serde_json::to_string(&p) {
            println!("{line}");
        }
    })
}

/// [`run`] until `file` is there, as long as the job can still be
/// cancelled: it says on its output when it no longer can.
pub fn run_cancellable(args: &[String], file: std::path::PathBuf) -> i32 {
    use sentient_installer_core::cancel;
    let json = args.iter().any(|a| a == "--json");
    let asked = file.clone();
    let token = cancel::Token::with_file(file, move || {
        if let (true, Ok(line)) = (json, serde_json::to_string(&Progress::Log { line: cancel::MARK.into() })) {
            println!("{line}");
        }
    });
    // A step that waits for a program (docker pull) does not look for the
    // file itself: looking here stops the program.
    let watching = token.clone();
    std::thread::spawn(move || {
        while watching.is_open() && !watching.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    });
    let code = cancel::scope(&token, || run(args));
    // Read: nobody else takes it away on a server.
    let _ = std::fs::remove_file(asked);
    code
}

/// The job was cancelled in time: that is its answer, whatever the step it
/// stopped in said.
fn cancelled() -> bool {
    sentient_installer_core::cancel::current().is_some_and(|t| t.is_cancelled())
}

pub fn run(args: &[String]) -> i32 {
    let code = run_job(args);
    // A --json job that failed answers its failure as JSON, always: a window
    // on another computer follows only the job's standard output, and a
    // failure told only on standard error looked like success there.
    if code != 0 && args.first().is_some_and(|a| a == "--json") && !ERROR_SENT.load(std::sync::atomic::Ordering::SeqCst) {
        let message = if cancelled() { Some(sentient_installer_core::cancel::MESSAGE.to_string()) } else { None }.or_else(|| LAST_FAILURE.lock().ok().and_then(|f| f.clone())).unwrap_or_else(|| format!("The job stopped (exit code {code})."));
        if let Ok(line) = serde_json::to_string(&Progress::Error { message }) {
            println!("{line}");
        }
    }
    // Tests count the password prompts a job causes.
    if std::env::var_os("SPM_ELEVATION_STATS").is_some() {
        use sentient_installer_core::elevation;
        eprintln!("elevation: {} password prompt(s), {} root step(s)", elevation::prompts(), elevation::steps());
    }
    code
}

/// The jobs that only read this computer's state, asked for again and
/// again (an instance card, the tray, the statistics and their sampler):
/// on Windows they never start SENTIENT's stopped WSL distro
/// (sentient_installer_core::distro::idle).
fn reading_job(args: &[String]) -> bool {
    let args = if args.first().is_some_and(|a| a == "--json") { &args[1..] } else { args };
    matches!(
        crate::gateways::inner(args).first().map(String::as_str),
        Some("status-json" | "monitor-json" | "stats-live" | "stats-sample" | "services-json" | "dbstatus-json" | "gateway-status" | "gateway-settings-json" | "gateway-list-json" | "server-info-json")
    )
}

fn run_job(args: &[String]) -> i32 {
    attach_console();
    if reading_job(args) {
        sentient_installer_core::distro::idle::reading_process();
    }
    let json = args.first().is_some_and(|a| a == "--json");
    let args = if json { &args[1..] } else { args };
    // One of several gateways here: `gateway-one <id> <job>…`, and a log's
    // `--gateway <id>`. That one or none, never another
    // (sentient_installer_core::gateway_many).
    let id = if args.first().is_some_and(|a| a == "gateway-one") {
        args.get(1)
    } else if args.first().is_some_and(|a| a.starts_with("logs")) {
        args.windows(2).find(|w| w[0] == "--gateway").map(|w| &w[1])
    } else {
        None
    };
    let named = args.first().is_some_and(|a| a == "gateway-one").then(|| id.cloned().unwrap_or_default());
    let _gateway = id.map(|id| sentient_installer_core::gateway_many::enter(Some(id)));
    let args = crate::gateways::inner(args);
    let _uploaded = Uploaded::of(args);
    if let Some(id) = named {
        if !sentient_installer_core::gateway_many::all().iter().any(|s| s.id() == id) {
            let e = format!("There is no gateway {id} here any more.");
            failed(e);
            return 1;
        }
    }
    // Which Platform Manager this is (crate::remote::reuse): read-only, so
    // before the administrator check; any account may ask.
    if args.first().map(String::as_str) == Some("agent-info") {
        println!("{}", serde_json::to_string(&crate::remote::reuse::AgentInfo::this()).unwrap_or_default());
        return 0;
    }
    // A delta update of the agent (crate::remote::delta): the new program
    // made from this one's file and a patch; any account, its own files.
    if args.first().map(String::as_str) == Some("apply-delta") {
        return match (args.get(1), args.get(2), args.get(3)) {
            (Some(old), Some(patch), Some(out)) => match crate::remote::delta::apply(old.as_ref(), patch.as_ref(), out.as_ref()) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            },
            _ => {
                eprintln!("usage: --job apply-delta <old program> <patch> <new program>");
                2
            }
        };
    }
    // The server agents this package carries, written out where Set up
    // copies them from (a package check: version and size of each).
    if args.first().map(String::as_str) == Some("agents") {
        for (system, file) in crate::remote::carried_agents() {
            match file {
                Ok(Some(path)) => println!("{}\t{}\t{}", system.label(), std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0), path.display()),
                Ok(None) => println!("{}\tnot carried", system.label()),
                Err(e) => println!("{}\t{e}", system.label()),
            }
        }
        return 0;
    }
    // The one connection a Platform Manager keeps to this server
    // (crate::remote::serve): requests on standard input, each answered by
    // a job run as its own process; those check the rights themselves.
    if args.first().map(String::as_str) == Some("serve") {
        return crate::remote::serve::run();
    }
    // The Microsoft Store build's checks (crate::store), any account: what
    // Windows does with this process's writes, and the package manifest.
    if args.first().map(String::as_str) == Some("package-identity") {
        return crate::store::probe_job(args);
    }
    if args.first().map(String::as_str) == Some("msix-manifest") {
        return match crate::store::manifest_job(&args[1..]) {
            Ok(version) => {
                println!("{version}");
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    if !crate::elevate::is_admin() {
        eprintln!("Run this from an elevated prompt (Run as administrator).");
        return 2;
    }
    // Typed in a terminal, the job is the user's own action: its root steps
    // may ask for the password (once, sentient_installer_core::elevation).
    // A timer's job (stats-sample, scheduled-backup) never asks.
    {
        use std::io::IsTerminal as _;
        if std::io::stdin().is_terminal() || std::io::stderr().is_terminal() {
            sentient_installer_core::elevation::allow_in_process();
        }
    }
    let job = args.first().map(String::as_str).unwrap_or("");
    // A fresh SENTIENT on this server from a Platform Manager over SSH
    // (crate::remote::install): what can be installed here, one JSON line
    // (`install-facts-json [<port>:<name>,…]`, the ports checked free).
    if job == "install-facts-json" {
        let ports = args.get(1).map(|a| crate::remote::install::parse_ports(a)).unwrap_or_default();
        println!("{}", serde_json::to_string(&crate::remote::install::gather(&ports)).unwrap_or_default());
        return 0;
    }
    // Its passwords: one JSON line on standard input, kept in a file only
    // root reads until `install <plan> --staged` takes them. Never on a
    // command line or in a log.
    if job == "install-secrets" {
        let sink = if json { json_printer() } else { printer() };
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        let r = serde_json::from_str::<crate::installer::InstallSecrets>(line.trim())
            .map_err(|_| "The passwords did not reach the server.".to_string())
            .and_then(|s| crate::remote::install::stage(&s));
        drop(line);
        return match r {
            Ok(()) => {
                sink(Progress::Done { message: "The passwords are on the server.".into() });
                0
            }
            Err(e) => {
                report_failure(e, json, &sink);
                1
            }
        };
    }
    if job == "install" {
        let sink = if json { json_printer() } else { printer() };
        // --staged: a server's install (the plan file without passwords,
        // removed once read; the passwords from install-secrets), which
        // declares its steps first for the window that follows it.
        let staged = args.iter().any(|a| a == "--staged");
        let result = args
            .get(1)
            .ok_or_else(|| USAGE.to_string())
            .and_then(|path| {
                if staged {
                    crate::remote::install::staged_plan(path)
                } else {
                    std::fs::read_to_string(path)
                        .map_err(|e| format!("read {path}: {e}"))
                        .and_then(|text| serde_json::from_str::<crate::installer::InstallPlan>(&text).map_err(|e| format!("the plan: {e}")))
                }
            })
            .and_then(|plan| {
                if staged {
                    sink(Progress::Plan { steps: crate::installer::plan_steps_on(&plan, crate::installer::PlanHost { windows: cfg!(windows), wsl_ready: true, manager_in_place: true }) });
                }
                crate::installer::run_install(plan, sink.clone())
            });
        return match result {
            Ok(()) => 0,
            Err(e) => {
                report_failure(e, json, &sink);
                1
            }
        };
    }
    // One of the error panel's one-click fixes, on this computer (the
    // window sends it to a server's agent the same way):
    // diagnose-fix '{"do":"upgrade-pg-data","family":"arch"}'.
    if job == "diagnose-fix" {
        use sentient_installer_core::diagnose;
        let sink = if json { json_printer() } else { printer() };
        let result = args
            .get(1)
            .ok_or_else(|| USAGE.to_string())
            .and_then(|j| serde_json::from_str::<diagnose::FixAction>(j).map_err(|e| format!("the fix: {e}")))
            .and_then(|a| diagnose::apply(&a, &sink))
            .map(|message| sink(Progress::Done { message }));
        return match result {
            Ok(()) => 0,
            Err(e) => {
                report_failure(e, json, &sink);
                1
            }
        };
    }
    // The gateway on this computer (crate::manager::gateway's actions):
    // gateway-status | gateway-install <host> <port> (token and page
    // password from gateway-install-secrets with --staged, else in
    // SPM_GATEWAY_TOKEN and SPM_GATEWAY_PAGE_PASSWORD): Docker on Linux,
    // the installer on Windows | gateway-install-native, the same from the
    // gateway's Linux package (as root; the window's root job sends the
    // secrets on standard input, --secrets-stdin) |
    // gateway-update | gateway-control <start|stop|restart>. Installs and
    // updates to the newest gateway release on the update channel.
    if job.starts_with("gateway-") {
        use sentient_installer_core::gateway;
        let sink = if json { json_printer() } else { printer() };
        let channel = crate::updates::Prefs::load().channel;
        let newest = || gateway::newest(channel).and_then(|o| o.ok_or_else(|| "No gateway release on this channel.".to_string()));
        let result = match job {
            "gateway-status" => {
                sentient_installer_core::distro::gateway_docker::set_cache_dir(crate::updates::prefs_dir());
                let s = gateway::status();
                let kind = s.kind();
                // Values with spaces in them are %20-escaped (the line splits on spaces).
                let esc = |v: Option<String>| v.unwrap_or_default().replace('%', "%25").replace(' ', "%20");
                let recorded = crate::gateway_record::load().is_some_and(|r| r.is(&s));
                // What an install could use here, for its "Runs as" (none
                // installed yet): Docker, and the gateway's package.
                let can = (!s.installed).then(gateway::can_run);
                let docker = can.as_ref().is_some_and(|c| c.docker);
                let native = can.as_ref().map(|c| sentient_installer_core::gateway_package::to_word(&c.native)).unwrap_or_default();
                println!(
                    "installed={} version={} running={} host={} port={} page={} container={} managed={} kind={} service={} process={} image={} compose={} project={} volumes={} package={} recorded={recorded} unreadable={} legacy={} legacy_image={} docker={docker} native={native}",
                    s.installed,
                    s.version.unwrap_or_default(),
                    s.running,
                    s.host.unwrap_or_default(),
                    s.port.map(|p| p.to_string()).unwrap_or_default(),
                    s.page_url.unwrap_or_else(|| "off".into()),
                    s.container.clone().unwrap_or_default(),
                    s.managed,
                    kind,
                    s.service.clone().unwrap_or_default(),
                    s.process.clone().unwrap_or_default().replace(' ', ""),
                    esc(s.image.clone()),
                    esc(s.compose_dir.clone()),
                    esc(s.compose_project.clone()),
                    esc(Some(s.volumes.join(","))),
                    esc(s.package.clone()),
                    s.config_unreadable,
                    s.legacy.clone().unwrap_or_default(),
                    esc(s.legacy_image.clone()),
                );
                Ok(())
            }
            // Remove the gateway found here (as root: the Gateway page runs
            // it through rootjob; a server's agent runs as root).
            "gateway-remove" => {
                let keep = !args.iter().any(|a| a == "--delete-data");
                let image = args.iter().any(|a| a == "--remove-image");
                crate::gateways::remove(&sink, keep, image).map(|msg| sink(sentient_installer_core::progress::Progress::Done { message: msg }))
            }
            "gateway-adopt" => crate::gateway_record::adopt().map(|msg| sink(sentient_installer_core::progress::Progress::Done { message: msg })),
            // A gateway container started outside the Platform Manager (a
            // compose project's) becomes its own sentient-gateway with the
            // same settings and data; its compose service is commented out
            // unless --warn-only.
            "gateway-take-over" => {
                use sentient_installer_core::distro::gateway_docker::{take_over, ComposeChoice};
                let choice = if args.iter().any(|a| a == "--warn-only") { ComposeChoice::WarnOnly } else { ComposeChoice::CommentOut };
                let name = args.iter().position(|a| a == "--container").and_then(|i| args.get(i + 1)).cloned();
                take_over(&sink, choice, name.as_deref()).map(|msg| {
                    // Managed now by its name: a record of the old container is stale.
                    if let Some(old) = &name {
                        crate::gateways::moved(old);
                    }
                    if crate::gateway_record::load().is_some_and(|r| r.kind == "docker") {
                        if let Err(e) = crate::gateway_record::save(None) {
                            sink(sentient_installer_core::progress::Progress::Log { line: format!("The gateway's old record was not cleared: {e}") });
                        }
                    }
                    sink(sentient_installer_core::progress::Progress::Done { message: msg });
                })
            }
            // The secrets of a remote "Install the gateway" (crate::manager::
            // remote_pages): one JSON line on standard input, kept in a file
            // only this account reads until the install job takes them
            // (--staged). Never on a command line or in a log.
            "gateway-install-secrets" => {
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                serde_json::from_str::<crate::remote::GatewaySecrets>(line.trim())
                    .map_err(|_| "The access token did not reach the server.".to_string())
                    .and_then(|s| crate::gateway_record::stage_secrets(&s))
                    .map(|()| sink(sentient_installer_core::progress::Progress::Done { message: "The access token is on the server.".into() }))
            }
            // Every gateway here with its state, as JSON (crate::gateways).
            "gateway-list-json" => {
                let l = crate::gateways::list(&sentient_installer_core::gateway_many::More::read);
                println!("{}{}", GW_LIST_LINE, serde_json::to_string(&l).unwrap_or_default());
                Ok(())
            }
            "gateway-rename" => {
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                match id {
                    Some(id) => crate::gateways::rename(id, line.trim()).map(|m| sink(sentient_installer_core::progress::Progress::Done { message: m })),
                    None => Err(USAGE.into()),
                }
            }
            // Several, one after the other: gateway-update-each <version> <id>...
            "gateway-update-each" => match args.get(1) {
                Some(v) if args.len() > 2 => gateway::release(v).and_then(|o| crate::gateways::update_each(&sink, &o, &args[2..])),
                _ => Err(USAGE.into()),
            },
            // gateway-add: a gateway beside others, with a name and a page port
            // (in the secrets' line). A name of its own: an agent from before
            // it would replace the gateway there.
            "gateway-install" | "gateway-install-native" | "gateway-add" => match (args.get(1), args.get(2).and_then(|p| p.parse().ok())) {
                (Some(host), Some(port)) => {
                    // --staged: what gateway-install-secrets kept (taken and
                    // removed first, whatever happens next); else the
                    // environment (a local run by hand).
                    let secrets = if args.iter().any(|a| a == "--staged") {
                        crate::gateway_record::take_staged_secrets()
                    } else if args.iter().any(|a| a == "--secrets-stdin") {
                        let mut line = String::new();
                        let _ = std::io::stdin().read_line(&mut line);
                        serde_json::from_str::<crate::remote::GatewaySecrets>(line.trim()).map_err(|_| "The access token did not reach the install.".to_string())
                    } else {
                        Ok(crate::remote::GatewaySecrets {
                            token: std::env::var("SPM_GATEWAY_TOKEN").unwrap_or_default(),
                            ui_password: std::env::var("SPM_GATEWAY_PAGE_PASSWORD").unwrap_or_default(),
                            ..Default::default()
                        })
                    };
                    let offer = match args.windows(2).find(|w| w[0] == "--version") {
                        _ if file_arg(args).is_some() => gateway_file_offer(args),
                        Some(w) => gateway::release(&w[1]),
                        None => newest(),
                    };
                    secrets.and_then(|secrets| {
                        offer.and_then(|offer| {
                            let settings = gateway::Settings { host: host.clone(), port, token: secrets.token, ui_password: secrets.ui_password, name: secrets.name, page_port: secrets.page_port };
                            if job != "gateway-install-native" && !args.iter().any(|a| a == "--native") {
                                return gateway::install(&sink, &offer, &settings, sentient_installer_core::gateway_package::RunsAs::Docker);
                            }
                            gateway::install(&sink, &offer, &settings, sentient_installer_core::gateway_package::RunsAs::Native)?;
                            // Installed from here: managed here, as a container of ours is.
                            let unit = sentient_installer_core::gateway_many::NATIVE_ID;
                            if !settings.name.trim().is_empty() && settings.name.trim() != "Sentient Gateway" {
                                if let Err(e) = crate::gateways::rename(unit, &settings.name) {
                                    sink(sentient_installer_core::progress::Progress::Log { line: format!("The gateway's name was not kept: {e}") });
                                }
                            }
                            if let Err(e) = sentient_installer_core::gateway_many::on(Some(unit), crate::gateway_record::adopt) {
                                sink(sentient_installer_core::progress::Progress::Log { line: format!("The gateway was not recorded as managed here: {e}") });
                            }
                            Ok(())
                        })
                    })
                }
                _ => Err(USAGE.into()),
            },
            // A version: the one the asking Platform Manager showed (any
            // channel); none: the newest on this computer's channel.
            "gateway-update" => match args.get(1) {
                _ if file_arg(args).is_some() => gateway_file_offer(args),
                Some(v) => {
                    let v = v.clone();
                    sentient_installer_core::cancel::wait(move || gateway::release(&v))
                }
                None => newest(),
            }
            .and_then(|offer| gateway::update(&sink, &offer)),
            "gateway-control" => match args.get(1) {
                Some(action) => gateway::control(&sink, action),
                None => Err(USAGE.into()),
            },
            // The settings card (crate::manager::gateway_settings): its
            // values without secrets, one line; Apply (a plan file with no
            // secret in it); the page's password on standard input; the
            // connection test (it prints nothing of the credentials).
            "gateway-settings-json" => {
                sentient_installer_core::distro::gateway_docker::set_cache_dir(crate::updates::prefs_dir());
                let st = sentient_installer_core::gateway_settings::read(&gateway::status());
                println!("{}{}", GW_SETTINGS_LINE, serde_json::to_string(&st).unwrap_or_default());
                Ok(())
            }
            "gateway-apply" => match args.get(1) {
                Some(path) => std::fs::read_to_string(path)
                    .map_err(|e| format!("read {path}: {e}"))
                    .and_then(|t| serde_json::from_str::<sentient_installer_core::gateway_settings::ApplyPlan>(&t).map_err(|e| format!("the plan: {e}")))
                    .and_then(|plan| sentient_installer_core::gateway_settings::apply(&sink, &gateway::status(), &plan)),
                None => Err(USAGE.into()),
            },
            "gateway-ui-password" => {
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                let pw = line.trim_end_matches(['\r', '\n']).to_string();
                sentient_installer_core::gateway_settings::set_password(&gateway::status(), &pw).map(|m| sink(sentient_installer_core::progress::Progress::Done { message: m }))
            }
            "gateway-test" => sentient_installer_core::gateway_settings::test_connection(&gateway::status()).map(|m| sink(sentient_installer_core::progress::Progress::Done { message: m })),
            // Debug builds: Update in SENTIENT without the window.
            #[cfg(all(debug_assertions, feature = "gui"))]
            "gateway-sc-debug" => std::process::exit(crate::manager::sentient_connection::debug_run(args.get(1).map(String::as_str).unwrap_or("{}"))),
            _ => Err(USAGE.into()),
        };
        return match result {
            Ok(()) => 0,
            Err(e) => {
                failed(format!("{e}"));
                1
            }
        };
    }
    if job == "install-manager" || job == "remove-manager" {
        let sink = if json { json_printer() } else { printer() };
        let result = if job == "remove-manager" {
            if InstallationRecord::load().is_some() {
                Err("SENTIENT is installed: uninstall it first (--job uninstall), then remove the Platform Manager.".into())
            } else {
                crate::maintenance_ops::run_remove_manager(sink)
            }
        } else if crate::store::is_store() {
            Err("The Microsoft Store installs this Platform Manager: there is nothing to install.".into())
        } else {
            let shortcuts = !args.iter().any(|a| a == "--no-shortcuts");
            let s = crate::self_install::Shortcuts {
                autostart: false,
                desktop_sentient: false,
                desktop_manager: shortcuts,
                start_menu: shortcuts,
                kiosk: false,
                open_at_signin: false,
                auto_signin: String::new(),
                start_delay: 0,
            };
            crate::installer::run_manager_only(s, sink)
        };
        return match result {
            Ok(()) => 0,
            Err(e) => {
                failed(format!("{e}"));
                1
            }
        };
    }
    // After Set up: add the SENTIENT found here when there is exactly one
    // and adding changes nothing on it (only the Platform Manager's own
    // record is written). Otherwise leave the choice to the operator.
    // Always ends with one Done line saying what happened.
    if job == "add-if-one" {
        let sink = if json { json_printer() } else { printer() };
        let pg_admin = pg_admin_arg(args);
        let search = crate::adopt::search();
        let found = search.found.clone();
        let message = match found.as_slice() {
            [] => format!("No SENTIENT found on this server. {}", search.looked_text()).trim_end().to_string(),
            [c] if c.problem.is_none() && (!c.sets_admin_password || (c.only_needs_pg_admin() && pg_admin.is_some())) => match crate::adopt::adopt_as_needed(c, pg_admin.clone(), sink.clone()) {
                Ok(()) => format!(
                    "SENTIENT {}{} was found and added. Nothing on it was changed.",
                    c.record.sentient_version,
                    if c.kind.is_empty() { String::new() } else { format!(" ({})", c.kind) }
                ),
                Err(e) => {
                    sink(Progress::Error { message: format!("SENTIENT was found but could not be added: {e}") });
                    return 1;
                }
            },
            // Say why it was not added: the window on another computer has
            // no list to choose from, so this line is all the operator sees.
            [c] => {
                let what = if c.kind.is_empty() { String::new() } else { format!(" ({}, {})", c.kind, c.location) };
                match &c.problem {
                    Some(p) => {
                        sink(Progress::Error { message: format!("SENTIENT was found on this server{what} but cannot be added: {p}") });
                        return 1;
                    }
                    // The window that started this asks for the password
                    // (the marker line) and runs add-existing with it.
                    None if c.only_needs_pg_admin() => {
                        for n in &c.notes {
                            sink(Progress::Log { line: n.clone() });
                        }
                        sink(Progress::Log { line: crate::adopt::needs_pg_admin_line(c) });
                        format!("SENTIENT was found on this server{what}. Adding it needs the PostgreSQL admin (postgres) password.")
                    }
                    None => format!("SENTIENT was found on this server{what}. Add it with the Platform Manager on that server."),
                }
            }
            many => format!(
                "{} SENTIENT instances were found on this server: {}. Add the one you want with the Platform Manager on that server.",
                many.len(),
                many.iter().map(|c| format!("{} ({})", c.kind, c.location)).collect::<Vec<_>>().join("; ")
            ),
        };
        sink(Progress::Done { message });
        return 0;
    }
    if job == "find-existing" || job == "add-existing" {
        let sink = if json { json_printer() } else { printer() };
        let search = crate::adopt::search();
        let found = search.found.clone();
        if job == "find-existing" {
            if json {
                for c in &found {
                    sink(Progress::Log { line: crate::adopt::encode(c) });
                }
                if found.is_empty() {
                    sink(Progress::Log { line: format!("No existing SENTIENT instance was found on this computer. {}", search.looked_text()) });
                }
            } else {
                print_candidates(&found);
                if found.is_empty() {
                    println!("{}", search.looked_text());
                }
            }
            return 0;
        }
        let chosen = if args.iter().any(|a| a == "--native") {
            found.iter().find(|c| c.record.engine == crate::installation::Engine::Native).ok_or_else(|| "No SENTIENT service was found on this computer.".to_string())
        } else {
            let n: usize = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(1);
            let n = if found.len() == 1 { 1 } else { n };
            found.get(n.saturating_sub(1)).ok_or_else(|| {
                if found.is_empty() {
                    format!("No existing SENTIENT instance was found on this computer. {}", search.looked_text()).trim_end().to_string()
                } else {
                    format!("Only {} instance(s) were found.", found.len())
                }
            })
        };
        let pg_admin = pg_admin_arg(args);
        // Asked for on standard input and none came: never fall back to
        // setting a new one.
        let chosen = if pg_admin.is_none() && args.iter().any(|a| a == "--pg-admin-password-stdin") {
            Err("No PostgreSQL admin password was given.".to_string())
        } else {
            chosen
        };
        let result = chosen.and_then(|c| crate::adopt::adopt_as_needed(c, pg_admin, sink.clone()));
        return match result {
            Ok(()) => 0,
            Err(e) => {
                if json {
                    sink(Progress::Error { message: e });
                } else {
                    failed(format!("{e}"));
                }
                1
            }
        };
    }
    // The backup folder chooser (crate::manager::backup_folder): a folder's
    // folders, free space and whether backups can go there; make one; make
    // one writable for the account that runs the manager (as root). One JSON
    // line: the folder as listed (dir-make-writable: after the change).
    // What one backup holds (the Details dialog): one JSON line.
    if job == "backup-details" {
        return match args.get(1).ok_or(USAGE.to_string()).and_then(|p| crate::backups::details_of(std::path::Path::new(p))) {
            Ok(d) => {
                println!("{}", serde_json::to_string(&d).unwrap_or_default());
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    if job == "dir-list" || job == "dir-mkdir" || job == "dir-make-writable" {
        let r = (|| -> Result<crate::backups::DirList, String> {
            let path = std::path::PathBuf::from(args.get(1).ok_or(USAGE)?);
            match job {
                "dir-mkdir" => {
                    let name = args.get(2).map(String::as_str).filter(|n| !n.is_empty() && !n.contains(['/', '\\']) && *n != "." && *n != "..").ok_or("Not a folder name.")?;
                    let made = path.join(name);
                    std::fs::create_dir(&made).map_err(|e| format!("{name} cannot be made in {}: {e}", path.display()))?;
                    crate::backups::dir_list(&made)
                }
                "dir-make-writable" => {
                    crate::backups::make_writable(&path, args.get(2).and_then(|u| u.parse().ok()))?;
                    crate::backups::dir_list(&path)
                }
                _ => crate::backups::dir_list(&path),
            }
        })();
        return match r {
            Ok(l) => {
                println!("{}", serde_json::to_string(&l).unwrap_or_default());
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    // SENTIENT's licence functions, called here for the window
    // (crate::licence): the request in a file, removed once read.
    if job == "licence-api" {
        // The request on standard input (this version's Platform Manager):
        // its password never on a command line.
        if args.iter().any(|a| a == "--request-stdin") {
            let mut text = String::new();
            let _ = std::io::stdin().read_line(&mut text);
            return crate::licence::agent_job_text(Ok(text));
        }
        // --request-b64: Platform Managers up to 0.9.2; accepted for one
        // release more, never sent by this one.
        if let Some(w) = args.windows(2).find(|w| w[0] == "--request-b64") {
            return crate::licence::agent_job_b64(&w[1]);
        }
        return match args.windows(2).find(|w| w[0] == "--request-file") {
            Some(w) => crate::licence::agent_job(&w[1]),
            None => {
                eprintln!("{USAGE}");
                2
            }
        };
    }
    // The restore history (crate::restore_flow): one JSON line, and a run's log.
    if job == "restore-history-json" {
        println!("{}", serde_json::to_string(&crate::restore_flow::history()).unwrap_or_default());
        return 0;
    }
    // Stop a running restore before its switch (crate::restore_flow).
    if job == "restore-cancel" {
        return match crate::restore_flow::request_cancel() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    // The backups in a folder other than the backup folder (Restore from…).
    if job == "backup-list" {
        let Some(folder) = args.get(1) else {
            eprintln!("{USAGE}");
            return 2;
        };
        println!("{}", serde_json::to_string(&crate::backups::list(std::path::Path::new(folder))).unwrap_or_default());
        return 0;
    }
    if job == "restore-log" {
        return match args.get(1).ok_or_else(|| USAGE.to_string()).and_then(|id| crate::restore_flow::log_text(id)) {
            Ok(t) => {
                print!("{t}");
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    // Moving data to another disk (crate::movedata): where each store is
    // and the disks, a folder checked, the downtime; one JSON line each.
    if let Some(code) = crate::movedata::data_job(job, args) {
        return code;
    }
    // What a remote instance's card shows (crate::remote::status): one JSON line.
    if job == "status-json" {
        println!("{}", serde_json::to_string(&status_json(InstallationRecord::load().as_ref())).unwrap_or_default());
        return 0;
    }
    // The pages of a remote instance read this computer through these
    // (crate::remote): services, database, backups. One JSON line each.
    // The databases that keep a shared PostgreSQL running when the stack
    // stops (Status's Stop dialog on a remote instance): one JSON line.
    if job == "pg-others-json" {
        let answer = match InstallationRecord::load() {
            Some(record) => record.platform().pg_other_databases(),
            None => Ok(Vec::new()),
        };
        let line = match answer {
            Ok(names) => serde_json::json!({ "names": names }),
            Err(e) => serde_json::json!({ "names": [], "error": e }),
        };
        println!("{line}");
        return 0;
    }
    // What a server's Uninstall dialog shows (crate::uninstall::Facts): one JSON line.
    if job == "uninstall-facts-json" {
        let line = match InstallationRecord::load() {
            Some(record) => serde_json::to_string(&crate::uninstall::facts_full(&record)).unwrap_or_else(|_| "null".into()),
            None => "null".into(),
        };
        println!("{line}");
        return 0;
    }
    if job == "services-json" || job == "dbstatus-json" || job == "backups-json" || job == "settings-json" {
        let Some(record) = InstallationRecord::load() else {
            println!("null");
            return 0;
        };
        let line = match job {
            "services-json" => {
                let snap = record.platform().snapshot();
                let list: Vec<crate::remote::RemoteService> = snap
                    .services
                    .into_iter()
                    .map(|s| crate::remote::RemoteService { name: s.name, running: s.running, starting: s.starting, detail: s.detail })
                    .collect();
                serde_json::to_string(&list)
            }
            "dbstatus-json" => serde_json::to_string(&crate::dbstatus::read(&record)),
            "settings-json" => serde_json::to_string(&crate::settings::current(&record)),
            _ => {
                let prefs = crate::backups::BackupPrefs::load();
                serde_json::to_string(&crate::remote::RemoteBackups { folder: prefs.folder.clone(), daily_at: prefs.daily_at.clone(), keep: prefs.keep, list: crate::backups::list_all(&prefs), preset: prefs.preset, history: prefs.history, free: crate::backups::free_space(&prefs.folder) })
            }
        };
        println!("{}", line.unwrap_or_default());
        return 0;
    }
    // Whether a migration could start now (crate::migration::preflight):
    // "ok", or why not (exit 1). Nothing is changed.
    if job == "migrate-preflight" {
        let Some(record) = InstallationRecord::load() else {
            eprintln!("No SENTIENT is added on this server.");
            return 1;
        };
        return match crate::migration::preflight(&record) {
            Ok(()) => {
                println!("ok");
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    // Whether PostgreSQL takes the password in a file (removed at once):
    // "ok", or why not (exit 1).
    if job == "takeover-check-password" {
        let Some(record) = InstallationRecord::load() else {
            eprintln!("No SENTIENT is added on this server.");
            return 1;
        };
        let pw = args.windows(2).find(|w| w[0] == "--db-password-file").map(|w| {
            let p = std::fs::read_to_string(&w[1]).unwrap_or_default().trim_end_matches(['\r', '\n']).to_string();
            let _ = std::fs::remove_file(&w[1]);
            p
        });
        let ch = args.iter().any(|a| a == "--clickhouse");
        return match crate::adopt::check_takeover_password(&record, ch, pw.as_deref().unwrap_or("")) {
            Ok(()) => {
                println!("ok");
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    // What taking this installation over would do (one JSON line):
    // takeover-plan [--compose <file>].
    if job == "takeover-plan" {
        let Some(record) = InstallationRecord::load() else {
            println!("null");
            return 0;
        };
        let compose = args.windows(2).find(|w| w[0] == "--compose").map(|w| w[1].clone());
        return match crate::adopt::take_over_plan(&record, compose.as_deref()) {
            Ok(p) => {
                println!("{}", serde_json::to_string(&p).unwrap_or_default());
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    // ClickHouse parts set aside: ch-detached (JSON), ch-attach / ch-drop
    // <table> <part> [<table> <part> ...] (one line per part: ok or why not).
    if job == "ch-detached" || job == "ch-attach" || job == "ch-drop" {
        let Some(record) = InstallationRecord::load() else {
            println!("null");
            return 0;
        };
        if job == "ch-detached" {
            return match crate::dbstatus::detached_parts(&record) {
                Ok(list) => {
                    println!("{}", serde_json::to_string(&list).unwrap_or_default());
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            };
        }
        let parts: Vec<(String, String)> = args[1..].chunks(2).filter(|c| c.len() == 2).map(|c| (c[0].clone(), c[1].clone())).collect();
        let r = if job == "ch-attach" { crate::dbstatus::attach_parts(&record, &parts) } else { crate::dbstatus::drop_parts(&record, &parts) };
        return match r {
            Ok(results) => {
                let failed = results.iter().filter(|(_, r)| r.is_err()).count();
                for (p, r) in results {
                    match r {
                        Ok(()) => println!("ok {p}"),
                        Err(e) => println!("failed {p}: {}", e.lines().next().unwrap_or("")),
                    }
                }
                // Per-part results are on the lines; the job itself answered.
                let _ = failed;
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    // Statistics (crate::stats): a live reading with the database numbers,
    // one reading for the history (the sampler's timer), the history of the
    // last <seconds>, and installing the sampler.
    // `stats-live <system|services|db>`: one part only, so a slow part
    // never holds the others back (an older agent ignores the word and
    // answers the whole reading, which the page takes as it is).
    if job == "stats-live" {
        let record = InstallationRecord::load();
        let s = match args.get(1).and_then(|a| crate::stats::Part::from_arg(a)) {
            Some(part) => crate::stats::read_part(record.as_ref(), part),
            None => crate::stats::read(record.as_ref(), std::time::Duration::from_secs(1), true),
        };
        println!("{}", serde_json::to_string(&s).unwrap_or_default());
        return 0;
    }
    if job == "stats-sample" {
        return match crate::stats::sample_now() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    if job == "stats-history" {
        let secs: i64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(3600);
        let h = crate::stats::history(&crate::stats::history_path(), secs, chrono::Utc::now().timestamp());
        println!("{}", serde_json::to_string(&h).unwrap_or_default());
        return 0;
    }
    if job == "stats-install" {
        let exe = std::env::current_exe().unwrap_or_else(|_| crate::self_install::manager_exe());
        return match crate::stats::install_sampler(&exe) {
            Ok(how) => {
                println!("The statistics sampler runs every minute ({how}).");
                0
            }
            Err(e) => {
                eprintln!("The statistics sampler could not be installed: {e}");
                1
            }
        };
    }
    // The top bar's reading of this computer (crate::remote::monitor).
    if job == "monitor-json" {
        let dir = InstallationRecord::load()
            .map(|r| if r.pg_dir.as_os_str().is_empty() { r.install_dir } else { r.pg_dir })
            .unwrap_or_else(|| PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" }));
        println!("{}", serde_json::to_string(&crate::sysmon::sample(&dir)).unwrap_or_default());
        return 0;
    }
    // A log followed: logs-follow --source <key>. Each new line printed as
    // it is written, until standard input closes (the Platform Manager
    // cancelled it, or its connection ended) or the output is gone.
    if job == "logs-follow" {
        let record = InstallationRecord::load();
        let sources = crate::logsource::available(record.as_ref());
        let key = args.windows(2).find(|w| w[0] == "--source").map(|w| w[1].as_str()).unwrap_or("");
        let Some(src) = crate::logsource::Source::from_key(key).filter(|s| sources.contains(s)) else {
            eprintln!("No such log here: {key}");
            return 2;
        };
        let open = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let o = open.clone();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
            o.store(false, std::sync::atomic::Ordering::SeqCst);
        });
        let stdout = std::io::stdout();
        let mut emit = |l: &str| {
            use std::io::Write;
            let mut o = stdout.lock();
            writeln!(o, "{l}").and_then(|_| o.flush()).is_ok()
        };
        return match crate::logfollow::follow(record.as_ref(), src, &mut emit, &|| open.load(std::sync::atomic::Ordering::SeqCst)) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    // The last lines of SENTIENT's log: logs [<lines>].
    if job == "logs" {
        // A gateway-only server has no SENTIENT installation record but
        // still has the gateway's log.
        let record = InstallationRecord::load();
        let sources = crate::logsource::available(record.as_ref());
        if sources.is_empty() {
            eprintln!("Neither SENTIENT nor the gateway is installed here, so there is no log to read.");
            return 2;
        }
        let n = args.get(1).and_then(|n| n.parse().ok()).unwrap_or(300);
        // --sources: which logs this computer has (JSON); --source <key>:
        // one of them, by its key from that list only; --today: since midnight.
        if args.iter().any(|a| a == "--sources") {
            println!("{}", serde_json::to_string(&sources).unwrap_or_default());
            return 0;
        }
        let today = args.iter().any(|a| a == "--today");
        match args.windows(2).find(|w| w[0] == "--source").map(|w| w[1].as_str()) {
            Some(key) => match crate::logsource::Source::from_key(key).filter(|s| sources.contains(s)) {
                Some(src) => return print_log(crate::logsource::read(record.as_ref(), src, n, today)),
                None => {
                    eprintln!("No such log here: {key}");
                    return 2;
                }
            },
            // No source named (an older window): SENTIENT's own log, read
            // by container or service, never through the compose files;
            // the gateway's on a gateway-only server.
            None => return print_log(crate::logsource::read(record.as_ref(), sources[0], n, today)),
        }
    }
    // A whole log saved on this computer for the window on another one to
    // download (crate::manager::logs, Save log): logs-file <lines>
    // --source <key> [--today] writes it gzipped to a temporary file only as
    // it comes (a day of a container's log is never held in memory) and
    // answers {"path","bytes","packed"}; logs-file-remove <path> deletes it.
    if job == "logs-file" {
        let record = InstallationRecord::load();
        let sources = crate::logsource::available(record.as_ref());
        let n = args.get(1).and_then(|n| n.parse().ok()).unwrap_or(1_000);
        let today = args.iter().any(|a| a == "--today");
        let Some(src) = args.windows(2).find(|w| w[0] == "--source").and_then(|w| crate::logsource::Source::from_key(&w[1])).filter(|s| sources.contains(s)) else {
            eprintln!("No such log here.");
            return 2;
        };
        return match crate::logsource::save_packed(record.as_ref(), src, n, today) {
            Ok((path, bytes, packed)) => {
                println!("{}", serde_json::json!({ "path": path.display().to_string(), "bytes": bytes, "packed": packed }));
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    if job == "logs-file-remove" {
        return match args.get(1).filter(|p| crate::logsource::is_packed_path(p)) {
            Some(p) => {
                let _ = std::fs::remove_file(p);
                0
            }
            None => {
                eprintln!("Not a saved log.");
                2
            }
        };
    }
    // The Server card's reading and actions (crate::server_ops): no
    // SENTIENT needed on the machine.
    {
        let sink = if json { json_printer() } else { printer() };
        if let Some(r) = crate::server_ops::job(job, args, &sink) {
            return match r {
                Ok(()) => 0,
                Err(e) => {
                    report_failure(e, json, &sink);
                    1
                }
            };
        }
    }
    let Some(record) = InstallationRecord::load() else {
        eprintln!("SENTIENT is not installed here (no installation record at {}).", crate::installation::record_path().display());
        return 2;
    };
    let sink = if json { json_printer() } else { printer() };
    // Native Linux keeps its passwords and services root-only: hand the job
    // to a root copy of this program (one password prompt), as the window does.
    if crate::rootjob::needed(&record) {
        return match crate::rootjob::run(args, &sink) {
            Ok(lines) => {
                if args.first().is_some_and(|a| a == "rollback-info") {
                    print_rollback_point(lines.iter().find_map(|l| RollbackPoint::decode(l)).as_ref());
                }
                if args.first().is_some_and(|a| a == "kept") {
                    let items: Vec<_> = lines.iter().filter_map(|l| crate::kept::decode(l)).collect();
                    if items.is_empty() {
                        println!("Nothing kept.");
                    }
                    for k in items {
                        println!("{}\t{}\t{}", k.name, crate::kept::human(k.bytes), k.detail);
                    }
                }
                0
            }
            Err(e) => {
                report_failure(e, json, &sink);
                1
            }
        };
    }
    record.use_pg_tools();
    // The job's steps before it starts (crate::jobplan): the window shows
    // them all at once.
    if let Some(steps) = crate::jobplan::for_job(&record, args) {
        sink(Progress::Plan { steps });
    }
    let result: Result<(), String> = match job {
        "migrate" => match args.get(1).and_then(|f| Flavor::parse(f)) {
            Some(target) => crate::migration::run(record, target, sink.clone()).map(|_| ()),
            None => Err(USAGE.into()),
        },
        "resume-migration" => crate::migration::resume(record, sink.clone()),
        "move-data" => match args.get(1) {
            Some(a) => crate::movedata::parse_moves(a).and_then(|m| crate::movedata::local_run(&m, sink.clone())),
            None => Err(USAGE.into()),
        },
        "move-data-remove-old" => match args.get(1) {
            Some(path) => crate::movedata::local_remove_old(path, sink.clone()),
            None => Err(USAGE.into()),
        },
        "update" => {
            let accept = args.iter().any(|a| a == "--accept-breaking");
            // --version <v>: that published release (a package downloaded and
            // checked, or that image tag). Older than installed goes through
            // the same dry run, which refuses a database it cannot run on.
            let version = args.windows(2).find(|w| w[0] == "--version").map(|w| w[1].clone());
            if args.iter().any(|a| a == "--version") && version.as_deref().is_none_or(|v| v.starts_with("--")) {
                failed(format!("--version needs a release number, e.g. --version 4.4.0.1"));
                return 1;
            }
            let record = record;
            let mut target: Option<String> = None;
            // Docker pinned to a release, no version given: the newest
            // release, pinned (crate::updating::plain_update).
            let pinned = record.engine == crate::installation::Engine::Docker
                && record.stack.external.is_none()
                && sentient_installer_core::releases::is_numbered(sentient_installer_core::distro::docker_ops::image_tag(&record.stack.image));
            let version = match version {
                None if pinned => {
                    let newest = match crate::online::versions(false) {
                        Ok(list) => list.first().map(|v| v.version.clone()),
                        Err(e) => {
                            failed(format!("The releases could not be read ({e}). Choose one with --version."));
                            return 1;
                        }
                    };
                    let tag = sentient_installer_core::distro::docker_ops::image_tag(&record.stack.image);
                    let running = crate::installation::running_version(&record);
                    match crate::updating::plain_update(tag, false, running.as_deref(), newest.as_deref()) {
                        crate::updating::PlainUpdate::To(v) => Some(v),
                        crate::updating::PlainUpdate::UpToDate => {
                            failed(format!("SENTIENT {} is the newest release: nothing to update.", running.as_deref().unwrap_or(tag)));
                            return 1;
                        }
                        crate::updating::PlainUpdate::Pull => None,
                    }
                }
                v => v,
            };
            let mut package = args
                .iter()
                .skip(1)
                .enumerate()
                .find(|(i, a)| !a.starts_with("--") && args.get(*i).is_none_or(|prev| prev != "--version"))
                .map(|(_, a)| PathBuf::from(a));
            if let Some(v) = &version {
                // Docker decides in the update (crate::updating::docker_step):
                // the version it runs under another tag is pinned to it.
                if let Some(installed) = Some(record.sentient_version.as_str()).filter(|s| !s.is_empty() && record.platform().needs_package()) {
                    if sentient_installer_core::releases::movement(v, installed) == sentient_installer_core::releases::Move::Same {
                        failed(format!("SENTIENT {v} is already installed."));
                        return 1;
                    }
                }
                if record.platform().needs_package() {
                    match crate::online::download(Some(v), Some(&record), &sink) {
                        Ok((_, dir)) => package = Some(dir),
                        Err(e) => {
                            failed(format!("{e}"));
                            return 1;
                        }
                    }
                } else {
                    // The chosen release. The compose file then names its
                    // tag, unless it is the operator's (crate::updating).
                    target = Some(crate::maintenance_ops::retag(&record.stack.image, v));
                }
            }
            // --latest: the newest release from the releases repository.
            if package.is_none() && args.iter().any(|a| a == "--latest") && record.platform().needs_package() {
                match crate::online::download(None, Some(&record), &sink) {
                    Ok((_, dir)) => package = Some(dir),
                    Err(e) => {
                        failed(format!("{e}"));
                        return 1;
                    }
                }
            }
            crate::updating::run_to(record, package.as_deref(), target.as_deref(), accept, sink.clone()).map(|_| ())
        }
        "rollback" => crate::updating::rollback(record, sink.clone()).map(|_| ()),
        "rollback-info" => crate::updating::rollback_point(&record).map(|point| {
            if json {
                if let Some(p) = point {
                    sink(Progress::Log { line: p.encode() });
                }
                return;
            }
            print_rollback_point(point.as_ref());
        }),
        "backup" => match args.get(1) {
            Some(file) => crate::backup_jobs::backup(&record, std::path::Path::new(file), sink.clone()),
            None => Err(USAGE.into()),
        },
        "restore" => match (args.get(1), args.get(2)) {
            (Some(file), Some(db)) => crate::backup_jobs::restore(
                &record,
                std::path::Path::new(file),
                db,
                args.get(3).map(std::path::Path::new),
                sink.clone(),
            ),
            _ => Err(USAGE.into()),
        },
        // The Restore flow (crate::restore_flow). Its answers are RESTORE lines.
        "restore-inspect" => match args.get(1) {
            Some(file) => {
                let pass = passphrase_arg(args);
                match crate::restore_flow::inspect(Some(&record), std::path::Path::new(file), pass.as_deref(), &sink) {
                    Ok(i) => {
                        sink(crate::restore_flow::data_line("inspect", &i));
                        Ok(())
                    }
                    Err(u) => {
                        sink(crate::restore_flow::data_line("unreadable", &u));
                        Err(u.message())
                    }
                }
            }
            None => Err(USAGE.into()),
        },
        "restore-remove-db" => match args.get(1) {
            Some(name) => crate::restore_flow::remove_restored(&record, name, &sink).map(|_| sink(Progress::Done { message: format!("{name} is removed.") })),
            None => Err(USAGE.into()),
        },
        "restore-precheck" | "restore-run" => match args.get(1).map(|f| read_request(f)) {
            Some(Ok(req)) => {
                let pass = passphrase_arg(args);
                if job == "restore-run" {
                    sink(Progress::Plan { steps: crate::jobplan::restore(&req) });
                    crate::restore_flow::run(record, req, pass, sink.clone())
                } else {
                    crate::restore_flow::precheck(&record, &req, pass.as_deref(), &sink).map(|p| sink(crate::restore_flow::data_line("precheck", &p)))
                }
            }
            Some(Err(e)) => Err(e),
            None => Err(USAGE.into()),
        },
        "use-restored" => match args.get(1) {
            Some(name) => crate::restore_switch::run(&record, name, sink.clone()).map(|_| ()),
            None => Err(USAGE.into()),
        },
        "open-at-signin" => match args.get(1).map(String::as_str) {
            Some("kiosk") => crate::self_install::set_open_at_signin(&sink, Some(true)),
            Some("window") => crate::self_install::set_open_at_signin(&sink, Some(false)),
            Some("off") => crate::self_install::set_open_at_signin(&sink, None),
            _ => Err(USAGE.into()),
        },
        "auto-signin" => match args.get(1).map(String::as_str) {
            Some("off") => sentient_installer_core::autologin::set(&sink, None),
            // The password stays off the command line, where other users see it.
            Some(user) => {
                let password = std::env::var("SPM_AUTOSIGNIN_PASSWORD").unwrap_or_default();
                sentient_installer_core::autologin::set(&sink, Some((user, &password)))
            }
            None => Err(USAGE.into()),
        },
        // take-over-compose [--compose <file on this machine>]
        "take-over-compose" => {
            let compose = args.windows(2).find(|w| w[0] == "--compose").map(|w| w[1].clone());
            // The password the operator gave, from a file only the account
            // reads (never on the command line); the file goes at once.
            let password = args.windows(2).find(|w| w[0] == "--db-password-file").map(|w| {
                let p = std::fs::read_to_string(&w[1]).unwrap_or_default().trim_end_matches(['\r', '\n']).to_string();
                let _ = std::fs::remove_file(&w[1]);
                p
            });
            let ch_password = args.windows(2).find(|w| w[0] == "--ch-password-file").map(|w| {
                let p = std::fs::read_to_string(&w[1]).unwrap_or_default().trim_end_matches(['\r', '\n']).to_string();
                let _ = std::fs::remove_file(&w[1]);
                p
            });
            crate::adopt::take_over_compose(record, compose.as_deref(), password.as_deref(), ch_password.as_deref(), sink.clone()).map(|_| ())
        }
        "repair" => crate::maintenance_ops::run_repair(record, sink.clone()),
        // Start, stop or restart SENTIENT (a remote instance's Status).
        "control" => match args.get(1).map(String::as_str) {
            // The whole stack in order; --stop-shared-pg also stops a
            // PostgreSQL that holds other databases.
            Some(a @ ("start" | "stop" | "restart")) => record.platform().control_stack(sink.clone(), a, args.iter().any(|x| x == "--stop-shared-pg")),
            _ => Err(USAGE.into()),
        },
        // service <start|stop|restart> <name>: one of the install's own
        // services, by the name its own list gives (anything else refused).
        "service" => match (args.get(1).map(String::as_str), args.get(2)) {
            (Some(a @ ("start" | "stop" | "restart")), Some(name)) => record.platform().service_control(sink.clone(), name, a),
            _ => Err(USAGE.into()),
        },
        // uninstall [--parts …] [--keep-*]: crate::uninstall. The old
        // `uninstall [--delete-data]` is everything Setup installed but the
        // Platform Manager.
        "uninstall" => crate::uninstall::from_args(&args[1..]).and_then(|choice| {
            let mut facts = crate::uninstall::facts_quick(&record);
            facts.pg_others = Some(crate::uninstall::pg_others(&record));
            let manager = choice.has(crate::uninstall::Key::Manager);
            crate::uninstall::run(record, choice, facts, sink.clone())?;
            if manager {
                crate::uninstall::remove_manager_last(&sink);
            }
            Ok(())
        }),
        "apply-settings" => match args.get(1) {
            Some(file) => std::fs::read_to_string(file)
                .map_err(|e| format!("read {file}: {e}"))
                .and_then(|t| serde_json::from_str::<std::collections::HashMap<String, String>>(&t).map_err(|e| format!("{file}: {e}")))
                .and_then(|values| {
                    let (values, custom) = crate::settings::split_custom(values);
                    crate::settings::apply_with(record, &values, custom.as_deref(), sink.clone()).map(|_| ())
                }),
            None => Err(USAGE.into()),
        },
        "replace" => match args.get(1) {
            Some(file) => crate::replace::run(
                record,
                std::path::PathBuf::from(file),
                if args.iter().any(|a| a == "--passphrase-stdin") {
                    let mut line = String::new();
                    let _ = std::io::stdin().read_line(&mut line);
                    Some(line.trim_end_matches(['\r', '\n']).to_string()).filter(|p| !p.is_empty())
                } else {
                    std::env::var("SBR_BACKUP_PASSWORD").ok().filter(|p| !p.is_empty())
                },
                args.iter().any(|a| a == "--delete-old"),
                sink.clone(),
            ),
            None => Err(USAGE.into()),
        },
        // sentient-admin as root (native Linux keeps the database address
        // root-only); a password comes on standard input.
        "admin" => {
            let rest: Vec<String> = args[1..].to_vec();
            let input = rest.iter().any(|a| a == "--password-stdin").then(|| {
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                line.trim_end_matches(['\r', '\n']).to_string()
            });
            crate::sentient_admin::run(&record, &rest, input.as_deref())
                .map(|out| {
                    for line in out.lines() {
                        sink(Progress::Log { line: line.to_string() });
                    }
                })
                .map_err(|f| f.message())
        }
        // The daily backup (scheduled task or systemd timer).
        "scheduled-backup" => {
            let prefs = crate::backups::BackupPrefs::load();
            crate::backups::run(&record, &prefs, None, true, sink.clone()).map(|_| ())
        }
        // A backup by hand with the saved settings (native Linux, as root).
        "backup-now" => {
            let pass = args.iter().any(|a| a == "--passphrase-stdin").then(|| {
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                line.trim_end_matches(['\r', '\n']).to_string()
            });
            crate::backups::run(&record, &crate::backups::BackupPrefs::load(), pass.filter(|p| !p.is_empty()), false, sink.clone()).map(|_| ())
        }
        // Register or remove the daily backup from the saved settings.
        "backup-schedule" => crate::backups::apply_schedule(&crate::backups::BackupPrefs::load()),
        // The automatic backup, from a remote window: off or a time, how many
        // to keep, what to include. Saved and registered at once.
        "backup-auto" => match (args.get(1), args.get(2).and_then(|k| k.parse::<u32>().ok()), args.get(3).map(String::as_str)) {
            (Some(at), Some(keep), Some(include)) if (1..=365).contains(&keep) => (|| -> Result<(), String> {
                let mut prefs = crate::backups::BackupPrefs::load();
                prefs.daily_at = match at.as_str() {
                    "off" => None,
                    t if crate::backups::parse_time(t).is_some() => Some(t.to_string()),
                    _ => return Err(format!("Not a time: {at}")),
                };
                prefs.keep = keep;
                (prefs.preset, prefs.history) = match include {
                    "everything" => (crate::backups::Preset::Everything, crate::backups::History::All),
                    "last90" => (crate::backups::Preset::Everything, crate::backups::History::LastDays(90)),
                    "configuration" => (crate::backups::Preset::Configuration, prefs.history),
                    _ => return Err(format!("Not a choice: {include}")),
                };
                prefs.save().and_then(|_| crate::backups::apply_schedule(&prefs)).map(|_| {
                    sink(Progress::Done {
                        message: match &prefs.daily_at {
                            Some(t) => format!("Automatic backup every day at {t}, keeping {keep}."),
                            None => "Automatic backup is off.".into(),
                        },
                    })
                })
            })(),
            _ => Err(USAGE.into()),
        },
        // Change the backup folder; the backups there move along or stay.
        "backup-folder" => match (args.get(1), args.get(2).map(String::as_str)) {
            (Some(folder), Some(how @ ("move" | "leave"))) => crate::backups::set_folder(std::path::Path::new(folder), how == "move", &sink).map(|message| sink(Progress::Done { message })),
            _ => Err(USAGE.into()),
        },
        // Check or delete one backup in the backup folder (only there).
        "backup-verify" | "backup-delete" => match args.get(1) {
            Some(file) => {
                let prefs = crate::backups::BackupPrefs::load();
                match crate::backups::list_all(&prefs).into_iter().find(|e| e.path == std::path::Path::new(file)) {
                    None => Err(format!("{file} is not a backup in {}.", prefs.folder.display())),
                    Some(e) if job == "backup-delete" => crate::backups::delete(&e.path).map(|_| sink(Progress::Done { message: format!("{} is deleted.", e.name) })),
                    Some(e) => crate::backups::check(&e.path, None).and_then(|r| {
                        let summary = crate::backups::check_of(&e.path).map(|c| c.summary).unwrap_or_default();
                        if r.ok() {
                            sink(Progress::Done { message: format!("{}: {summary}", e.name) });
                            Ok(())
                        } else {
                            Err(format!("{} is damaged. {summary}", e.name))
                        }
                    }),
                }
            }
            None => Err(USAGE.into()),
        },
        "apply-changes" => crate::changes::apply(record, &sink).map(|_| ()),
        "kept" => crate::kept::list(&record).map(|items| {
            if json {
                for k in items {
                    sink(Progress::Log { line: crate::kept::encode(&k) });
                }
                return;
            }
            if items.is_empty() {
                println!("Nothing kept.");
            }
            for k in items {
                println!("{}\t{}\t{}", k.name, crate::kept::human(k.bytes), k.detail);
            }
        }),
        "remove-kept" => match args.get(1) {
            Some(name) => crate::kept::list(&record).and_then(|items| {
                let item = items.into_iter().find(|k| &k.name == name).ok_or(format!("Nothing kept is called {name}."))?;
                crate::kept::remove(&record, &item, sink.clone())
            }),
            None => Err(USAGE.into()),
        },
        _ => Err(USAGE.into()),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            report_failure(e, json, &sink);
            1
        }
    }
}

fn print_rollback_point(point: Option<&RollbackPoint>) {
    match point {
        Some(p) => println!("Can roll back to {}.", p.describe()),
        None => println!("Nothing to roll back to."),
    }
}

fn print_candidates(found: &[crate::adopt::Candidate]) {
    if found.is_empty() {
        println!("No existing SENTIENT instance was found on this computer.");
    }
    for (i, c) in found.iter().enumerate() {
        println!("{}. SENTIENT {}", i + 1, c.record.sentient_version);
        for (label, value) in c.facts() {
            println!("   {label}: {value}");
        }
        match &c.problem {
            Some(p) => println!("   Cannot be added: {p}"),
            None if c.record.engine == crate::installation::Engine::Native => println!("   Can be added: --job add-existing --native"),
            None => println!("   Can be added: --job add-existing {}", i + 1),
        }
        for n in &c.notes {
            println!("   Note: {n}");
        }
    }
}

/// SENTIENT's version as shown (crate::installation::version_text): what
/// the container runs, with the image tag in brackets when that differs,
/// "4.4.0.3 (image tag latest)". Native: the recorded version. Blocking.
pub(crate) fn shown_version(record: &InstallationRecord) -> String {
    shown_from(record, crate::installation::running_version(record).as_deref())
}

/// [`shown_version`] with the running version already read.
pub(crate) fn shown_from(record: &InstallationRecord, running: Option<&str>) -> String {
    if record.engine != crate::installation::Engine::Docker {
        return record.sentient_version.clone();
    }
    let tag = sentient_installer_core::distro::docker_ops::image_tag(&record.stack.image);
    crate::installation::version_text(running, &record.sentient_version, tag)
}

/// This computer's state for the Platform Manager on another computer.
pub(crate) fn status_json(record: Option<&InstallationRecord>) -> crate::remote::RemoteStatus {
    // A read: SENTIENT's stopped WSL distro stays stopped (Windows).
    sentient_installer_core::distro::idle::reading(|| status_json_now(record))
}

fn status_json_now(record: Option<&InstallationRecord>) -> crate::remote::RemoteStatus {
    // The full version, as the window shows it (0.8.0-rc12).
    // The same text as the window's About: version and build.
    let manager_version = format!("{} (build {})", crate::updates::manager_version(), crate::updates::build_commit());
    let Some(record) = record else {
        // No SENTIENT here: whether the gateway is (a gateway-only server
        // shows its own menu, crate::manager).
        sentient_installer_core::distro::gateway_docker::set_cache_dir(crate::updates::prefs_dir());
        let gateway = Some(sentient_installer_core::gateway::status().installed);
        // The disk the gateway buffers on (its Status shows it).
        let mon = crate::sysmon::sample(std::path::Path::new(if cfg!(windows) { "C:\\" } else { "/" }));
        let disk_free = (mon.disk_total > 0).then_some(mon.disk_free);
        return crate::remote::RemoteStatus { manager_version, gateway, disk_free, ..Default::default() };
    };
    let running = crate::installation::running_version(record);
    let snap = record.platform().snapshot();
    // Without administrator rights the database's size needs a password
    // prompt (native Linux): leave it out rather than ask.
    let db = if crate::dbstatus::needs_admin(record) && !crate::rootjob::is_root() { crate::dbstatus::DbStatus::default() } else { crate::dbstatus::read(record) };
    // The licence's one-word state, read-only from the database (same
    // rights as the size above).
    // And which SENTIENT versions it covers (Update's labels), in the same read.
    let (licence, licence_versions) = if crate::dbstatus::needs_admin(record) && !crate::rootjob::is_root() {
        (None, None)
    } else {
        match crate::licence::read_db(record) {
            Some((tile, versions)) => (Some(tile), versions),
            None => (None, None),
        }
    };
    let database_bytes = db.pg.as_ref().map(|p| p.db_bytes + db.ch.as_ref().map(|c| c.disk_bytes).unwrap_or(0));
    let mon = crate::sysmon::sample(&record.state_dir);
    let prefs = crate::backups::BackupPrefs::load();
    let last_backup = crate::backups::list_all(&prefs).first().map(|e| e.made.clone());
    let uptime = sysinfo::System::uptime();
    crate::remote::RemoteStatus {
        installed: snap.installed,
        serving: snap.serving,
        sentient_version: shown_from(record, running.as_deref()),
        running_version: running.clone(),
        image_tag: (record.engine == crate::installation::Engine::Docker).then(|| sentient_installer_core::distro::docker_ops::image_tag(&record.stack.image).to_string()),
        database: crate::installation::flavor_label(record.flavor()).to_string(),
        database_bytes,
        disk_free: (mon.disk_total > 0).then_some(mon.disk_free),
        last_backup,
        uptime_secs: Some(uptime),
        manager_version,
        running_job: None,
        http_port: Some(record.stack.http_port),
        vanished_files: record.stack.vanished_files(),
        external_compose: record.engine == crate::installation::Engine::Docker && record.stack.external.is_some(),
        licence,
        licence_versions,
        wsl_distro: if record.engine == crate::installation::Engine::Docker { record.stack.wsl_distro.clone() } else { None },
        gateway: None,
    }
}

/// A log for the window: its lines, or (exit 1) why it could not be read, so
/// the page shows an error state instead of the reason as a log line.
fn print_log(text: String) -> i32 {
    let t = text.trim();
    if t.starts_with("Could not read") || t.starts_with("No gateway") || t.starts_with("No PostgreSQL log") {
        eprintln!("{t}");
        return 1;
    }
    println!("{text}");
    0
}

/// The PostgreSQL admin password for add-existing / add-if-one: one line on
/// standard input (`--pg-admin-password-stdin`, what a window on another
/// computer sends), or `--pg-admin-password <pw>`, kept for scripts written
/// for 0.9.0 (it shows in the process list; nothing in the Platform Manager
/// uses it). Empty: none given.
fn pg_admin_arg(args: &[String]) -> Option<String> {
    if args.iter().any(|a| a == "--pg-admin-password-stdin") {
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        return Some(line.trim_end_matches(['\r', '\n']).to_string()).filter(|p| !p.is_empty());
    }
    args.windows(2).find(|w| w[0] == "--pg-admin-password").map(|w| w[1].clone()).filter(|p| !p.is_empty())
}

/// A backup's passphrase: from a file only the account reads (removed at
/// once), or from standard input; never from the command line.
fn passphrase_arg(args: &[String]) -> Option<String> {
    if let Some(w) = args.windows(2).find(|w| w[0] == "--passphrase-file") {
        let p = std::fs::read_to_string(&w[1]).unwrap_or_default().trim_end_matches(['\r', '\n']).to_string();
        let _ = std::fs::remove_file(&w[1]);
        return Some(p).filter(|p| !p.is_empty());
    }
    if args.iter().any(|a| a == "--passphrase-stdin") {
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        return Some(line.trim_end_matches(['\r', '\n']).to_string()).filter(|p| !p.is_empty());
    }
    None
}

/// The Restore flow's request (crate::restore_flow::Request), from a file
/// the window wrote; removed once read when it is a sent one (`.spm-restore-`).
fn read_request(path: &str) -> Result<crate::restore_flow::Request, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?;
    if std::path::Path::new(path).file_name().is_some_and(|n| n.to_string_lossy().starts_with(".spm-restore-")) {
        let _ = std::fs::remove_file(path);
    }
    serde_json::from_str(&text).map_err(|e| format!("the restore request: {e}"))
}

#[cfg(test)]
mod reading_tests {
    use super::reading_job;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_periodic_reads_never_start_the_distro_and_the_actions_do() {
        for job in ["status-json", "monitor-json", "stats-sample", "services-json", "dbstatus-json", "gateway-status", "server-info-json"] {
            assert!(reading_job(&args(&[job])), "{job}");
        }
        assert!(reading_job(&args(&["stats-live", "services"])));
        assert!(reading_job(&args(&["--json", "status-json"])));
        for job in ["control", "repair", "update", "service", "apply-settings", "backup", "uninstall", "gateway-control", "serve"] {
            assert!(!reading_job(&args(&[job, "start"])), "{job}");
        }
        assert!(!reading_job(&[]));
    }
}
