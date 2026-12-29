//! Native Linux deployment — PostgreSQL (and ClickHouse for the hybrid
//! flavour) from the distribution's packages, SENTIENT as a systemd unit
//! under `/opt/sentient`, no containers.
//!
//! Same surface as [`crate::native`] (which delegates here on Linux) and
//! [`crate::distro`], so the app dispatches on the chosen mode
//! without special-casing. Everything that writes outside the user's home
//! runs as root through [`crate::exec::run_privileged`] — one script per
//! phase, so polkit asks for the password once per phase rather than once
//! per command.
//!
//! Why distribution packages rather than shipped binaries: Linux has no
//! vendor "binaries zip" the way Windows does, the distribution's PostgreSQL
//! is what the rest of the system (backups, monitoring, updates) expects, and
//! it keeps the offline bundle down to the platform itself. TimescaleDB is
//! not reliably packaged by distributions, so the Linux native tiers are
//! stock PostgreSQL and PostgreSQL + ClickHouse; the wizard hides the third.
//! ClickHouse comes from the vendor's apt/yum repositories where those exist
//! and from the vendor's static binary elsewhere (Arch, openSUSE).

use std::path::{Path, PathBuf};

use crate::exec::{self, shq};
use crate::old_pg;
use crate::native::{ArtifactSource, NativeConfig, NativeStatus, ServiceStatus};
use crate::progress::{Progress, ProgressFn};
use crate::stack;
use crate::sys;

const APP_UNIT: &str = "sentient";
const PG_UNIT: &str = "postgresql";
const CH_UNIT: &str = "clickhouse-server";
const APP_USER: &str = "sentient";
const ENV_FILE: &str = "/etc/sentient/sentient.env";
const UNIT_FILE: &str = "/etc/systemd/system/sentient.service";
const LOG_DIR: &str = "/var/log/sentient";
/// The unit and timer that keep SENTIENT's log file small ([`log_rotation_script`]).
const LOG_UNIT: &str = "sentient-log-rotate";
const LOG_SCRIPT: &str = "/etc/sentient/rotate-log.sh";
/// Who may read SENTIENT's configuration without root: the account that
/// installed it (added at install and repair) and the service's own user.
/// The Platform Manager's pages then read it without asking for a password.
pub const ADMIN_GROUP: &str = "sentient-admin";

/// ClickHouse version installed natively — the same 24.8 LTS line the Docker
/// engine pins (`clickhouse/clickhouse-server:24.8`). Newer majors changed the
/// HTTP compression framing and SENTIENT's client fails its health check
/// ("decompression error: incorrect magic number"); seen with 26.9.
pub const CH_VERSION: &str = "24.8.14.39";

fn step(sink: &ProgressFn, name: &str) {
    sink(Progress::Step { name: name.into() });
}
fn log(sink: &ProgressFn, line: impl Into<String>) {
    sink(Progress::Log { line: line.into() });
}
fn bail_if_cancelled() -> Result<(), String> {
    if crate::cancel::is_cancelled() { Err("Cancelled.".into()) } else { Ok(()) }
}

/// Which package manager family this machine has.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pm { Pacman, Apt, Dnf, Zypper }

fn package_manager() -> Option<Pm> {
    if exec::have("pacman") { Some(Pm::Pacman) }
    else if exec::have("apt-get") { Some(Pm::Apt) }
    else if exec::have("dnf") { Some(Pm::Dnf) }
    else if exec::have("zypper") { Some(Pm::Zypper) }
    else { None }
}

fn unit_exists(unit: &str) -> bool {
    sys::output("systemctl", &["cat", &format!("{unit}.service")]).map(|(ok, _, _)| ok).unwrap_or(false)
}

fn unit_state(unit: &str) -> String {
    match sys::output("systemctl", &["is-active", &format!("{unit}.service")]) {
        Some((_, out, _)) => {
            let s = String::from_utf8_lossy(&out).trim().to_string();
            match s.as_str() {
                "active" => "running".into(),
                "inactive" | "failed" | "deactivating" | "activating" => "stopped".into(),
                _ if !unit_exists(unit) => "absent".into(),
                other => other.to_string(),
            }
        }
        None => "unknown".into(),
    }
}

// ---------------------------------------------------------------------------
// Readiness
// ---------------------------------------------------------------------------

/// PostgreSQL (and ClickHouse when chosen) installed as system services.
pub fn is_ready(cfg: &NativeConfig) -> bool {
    exec::have("psql") && unit_exists(PG_UNIT)
        && (!cfg.flavor.uses_clickhouse() || unit_exists(CH_UNIT))
}

// ---------------------------------------------------------------------------
// Phase 1 — prerequisites
// ---------------------------------------------------------------------------

/// Install and start the databases from the distribution, apply the
/// PostgreSQL tuning and port, and (hybrid) the ClickHouse drop-in.
pub fn setup(sink: ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    if cfg.flavor.uses_timescaledb() {
        return Err(
            "TimescaleDB is not packaged by Linux distributions. Choose “PostgreSQL + ClickHouse” or \
             “PostgreSQL only” for a native Linux install, or use the Docker mode for TimescaleDB."
                .into(),
        );
    }
    let pm = package_manager().ok_or("No supported package manager found (apt, pacman, dnf, zypper).")?;
    let ch = cfg.flavor.uses_clickhouse();

    step(&sink, if ch { "Installing PostgreSQL and ClickHouse from your distribution" } else { "Installing PostgreSQL from your distribution" });
    let install = match pm {
        // PostgreSQL from the distribution. ClickHouse is appended below,
        // always from the vendor's static build (pinned; see CH_VERSION).
        Pm::Pacman => format!(
            "pacman -Sy --noconfirm --needed postgresql{extra}{curl}\n\
             DATA=/var/lib/postgres/data\n\
             {resolve}{same_major}\
             [ -f \"$DATA/PG_VERSION\" ] || runuser -u postgres -- initdb -D \"$DATA\" --locale=C.UTF-8 --encoding=UTF8 >/dev/null\n\
             {first_port}",
            curl = if ch { " curl" } else { "" },
            extra = old_pg::extra_packages(old_pg::Family::Arch, cfg.old_pg),
            resolve = old_pg::resolve_script(old_pg::Family::Arch, cfg.old_pg),
            same_major = SAME_MAJOR,
            first_port = first_port(cfg.pg_port),
        ),
        // Debian keeps one cluster per major side by side: an older one is
        // upgraded or renamed aside here when chosen, else left alone.
        Pm::Apt => format!(
            "export DEBIAN_FRONTEND=noninteractive\napt-get update -qq\napt-get install -y -qq postgresql{curl}\n{resolve}",
            curl = if ch { " curl ca-certificates" } else { "" },
            resolve = old_pg::resolve_script(old_pg::Family::Debian, cfg.old_pg),
        ),
        Pm::Dnf => format!(
            "dnf install -y postgresql-server postgresql{extra}{curl}\n\
             DATA=/var/lib/pgsql/data\n\
             {resolve}{same_major}\
             [ -f \"$DATA/PG_VERSION\" ] || postgresql-setup --initdb >/dev/null\n\
             {first_port}",
            curl = if ch { " curl" } else { "" },
            extra = old_pg::extra_packages(old_pg::Family::Rhel, cfg.old_pg),
            resolve = old_pg::resolve_script(old_pg::Family::Rhel, cfg.old_pg),
            same_major = SAME_MAJOR,
            first_port = first_port(cfg.pg_port),
        ),
        Pm::Zypper => format!(
            "zypper --non-interactive install postgresql-server postgresql{curl}\n",
            curl = if ch { " curl" } else { "" }
        ),
    };
    let install = if ch { format!("{install}{}", clickhouse_static_install()) } else { install };
    // Where the first start listens: Arch and Fedora start on the chosen
    // port (written before the start, so a taken 5432 cannot stop them);
    // Debian's packaging creates and starts the cluster itself, on 5432 or
    // the next free port; openSUSE initialises on its first start, on 5432.
    let start_port = match pm {
        Pm::Pacman | Pm::Dnf => cfg.pg_port.to_string(),
        // The newest major's cluster (an older one may still be listed).
        Pm::Apt => "$(pg_lsclusters -h 2>/dev/null | sort -n | awk 'END{print $3}')".into(),
        Pm::Zypper => "5432".into(),
    };

    // Tuning and port through ALTER SYSTEM (postgresql.auto.conf): the same
    // statement on every distribution, whatever their config layout. Reached
    // through the socket on the current port, then restarted onto the new one.
    // One `-c` per statement: ALTER SYSTEM refuses to run inside the single
    // transaction psql wraps a multi-statement `-c` in.
    let mut alter = format!("-c {}", shq(&format!("ALTER SYSTEM SET port = {};", cfg.pg_port)));
    for (k, v) in cfg.pg.settings() {
        alter.push_str(&format!(" -c {}", shq(&format!("ALTER SYSTEM SET {k} = '{v}';"))));
    }
    alter.push_str(&format!(" -c {}", shq("ALTER SYSTEM SET listen_addresses = 'localhost';")));

    // `--no-block`: a container or a box with a stuck dependency can leave
    // `systemctl start` waiting on a job; the readiness loop is the real gate.
    // Up to 4 minutes: the distribution's unit waits for network-online, and
    // where systemd-networkd is enabled but manages nothing (many servers,
    // every container) that target only arrives after wait-online's own
    // 2-minute timeout.
    // The wait stops at once when the service fails (its log is shown and
    // the exit code says why, see `setup_error`), instead of waiting out
    // the four minutes.
    let mut script = format!(
        "set -e\n{WAIT_PG}{install}\
         START_PORT={start_port}\n\
         systemctl reset-failed '{PG_UNIT}*' 2>/dev/null || true\n\
         systemctl enable --no-block --now {PG_UNIT}\n\
         echo '>> Waiting for PostgreSQL to start (can take two minutes while the system waits for the network)'\n\
         wait_pg \"${{START_PORT:-5432}}\"\n\
         runuser -u postgres -- psql -v ON_ERROR_STOP=1 -qAt -p \"${{START_PORT:-5432}}\" {alter}\n\
         systemctl restart --no-block {PG_UNIT}\n\
         sleep 2\n\
         wait_pg {port}\n\
         runuser -u postgres -- pg_isready -p {port}\n",
        port = cfg.pg_port,
    );

    if ch {
        let (http, tcp) = (
            (cfg.ch_http_port != 8123).then_some(cfg.ch_http_port),
            (cfg.ch_native_port != 9000).then_some(cfg.ch_native_port),
        );
        let config = stack::clickhouse_config_xml(&cfg.ch, http, tcp);
        // The `default` user needs access management to create the SENTIENT
        // user; the container image gets this from an environment variable.
        let access = "<clickhouse><users><default><access_management>1</access_management><named_collection_control>1</named_collection_control></default></users></clickhouse>\n";
        script.push_str(&format!(
            "mkdir -p /etc/clickhouse-server/config.d /etc/clickhouse-server/users.d\n\
             cat > /etc/clickhouse-server/config.d/sentient.xml <<'SENTIENTEOF'\n{config}SENTIENTEOF\n\
             cat > /etc/clickhouse-server/users.d/sentient-access.xml <<'SENTIENTEOF'\n{access}SENTIENTEOF\n\
             systemctl enable --no-block {CH_UNIT}\n\
             systemctl restart --no-block {CH_UNIT}\n\
             for i in $(seq 1 90); do clickhouse-client --port {tcp} -q 'SELECT 1' >/dev/null 2>&1 && break; sleep 1; done\n\
             clickhouse-client --port {tcp} -q 'SELECT version()'\n",
            tcp = cfg.ch_native_port,
        ));
    }
    exec::run_privileged(&sink, &script).map_err(|e| setup_error(&e, cfg.pg_port))?;
    bail_if_cancelled()?;

    if is_ready(cfg) {
        sink(Progress::Done { message: if ch {
            "PostgreSQL and ClickHouse are installed and running.".into()
        } else {
            "PostgreSQL is installed and running.".into()
        } });
        Ok(())
    } else {
        Err("The database packages installed but their services are not registered. Check the log above.".into())
    }
}

/// The data directory (`$DATA`) must be the installed PostgreSQL's major:
/// a cluster from an older major stops the distribution's unit (Arch's
/// postgresql-check-db-dir) and would only show as a long wait. It is never
/// moved or deleted here; [`setup_error`] says what to do.
const SAME_MAJOR: &str = "if [ -f \"$DATA/PG_VERSION\" ]; then\n\
   HAVE=$(cat \"$DATA/PG_VERSION\"); WANT=$(postgres --version 2>/dev/null | sed -E 's/[^0-9]*([0-9]+).*/\\1/')\n\
   if [ -n \"$WANT\" ] && [ \"$HAVE\" != \"$WANT\" ]; then\n\
     echo \"!! $DATA holds a PostgreSQL $HAVE database; PostgreSQL $WANT is installed.\"\n\
     exit 42\n\
   fi\n\
 fi\n";

/// The chosen port and local-only listening before the first start (the
/// same settings the ALTER SYSTEM step writes, so nothing changes after).
fn first_port(port: u16) -> String {
    format!(
        "runuser -u postgres -- sh -c \"printf '%s\\n' 'port = {port}' \\\"listen_addresses = 'localhost'\\\" >> \\\"$DATA/postgresql.auto.conf\\\"\"\n"
    )
}

/// `wait_pg <port>`: until PostgreSQL answers there (up to 4 minutes), but
/// stop at once when a PostgreSQL unit has failed, with its log: exit 43
/// when its port is taken, 41 otherwise; 40 when it never answers.
const WAIT_PG: &str = "wait_pg() {\n\
   for i in $(seq 1 240); do\n\
     runuser -u postgres -- pg_isready -q -p \"$1\" && return 0\n\
     if systemctl list-units --failed --plain --no-legend 'postgresql*' 2>/dev/null | grep -q .; then\n\
       echo '!! PostgreSQL stopped while starting. Its log:'\n\
       LOG=$(journalctl -u 'postgresql*' -n 25 --no-pager -o cat 2>/dev/null || true)\n\
       printf '%s\\n' \"$LOG\"\n\
       case \"$LOG\" in *'already in use'*) exit 43;; esac\n\
       exit 41\n\
     fi\n\
     sleep 1\n\
   done\n\
   echo '!! PostgreSQL did not answer within 4 minutes. Its log:'\n\
   journalctl -u 'postgresql*' -n 25 --no-pager -o cat 2>/dev/null || true\n\
   exit 40\n\
 }\n";

/// What a failed database setup means, from the script's exit code.
fn setup_error(e: &str, port: u16) -> String {
    let code = |c: &str| e.contains(&format!("exited with {c}")) || e.contains(&format!("exit status: {c}"));
    if code("42") {
        "The PostgreSQL data folder holds a database from another PostgreSQL version (see the log above). \
         Upgrade it to the installed version, or keep it aside and start fresh: both keep the data."
            .into()
    } else if code("44") {
        "The PostgreSQL data could not be upgraded on this computer (see the log above). Nothing was changed; \
         keep it aside and start fresh, or upgrade it by hand."
            .into()
    } else if code("45") {
        "Upgrading the PostgreSQL data failed (see the log above). The old data is back in its folder, unchanged.".into()
    } else if code("43") {
        format!("PostgreSQL could not listen on its port because another program uses it (see the log above). Stop that program or choose another port than {port} in Network ports, and run Setup again.")
    } else if code("41") {
        "PostgreSQL stopped while starting; its log is above. Fix what it reports and run Setup again.".into()
    } else if code("40") {
        "PostgreSQL did not answer within 4 minutes; its log is above.".into()
    } else {
        e.to_string()
    }
}

/// ClickHouse from the vendor's static build, pinned to [`CH_VERSION`] on
/// every distribution: Arch has no package at all, and the vendor's apt/yum
/// repositories track the newest release, which SENTIENT's client cannot
/// talk to. `clickhouse install` lays out the user, directories and default
/// configuration exactly as the deb/rpm do; the unit file is the one those
/// packages ship, written here because the tarball has none. Downloaded
/// under /var/lib rather than /tmp, which is often mounted noexec.
fn clickhouse_static_install() -> String {
    let arch = match std::env::consts::ARCH { "aarch64" => "arm64", _ => "amd64" };
    let tgz = format!("clickhouse-common-static-{CH_VERSION}-{arch}.tgz");
    let url = format!("https://packages.clickhouse.com/tgz/stable/{tgz}");
    let unit = "[Unit]\nDescription=ClickHouse Server\nAfter=network-online.target\nWants=network-online.target\n\n\
                [Service]\nType=simple\nUser=clickhouse\nGroup=clickhouse\n\
                ExecStart=/usr/bin/clickhouse-server --config=/etc/clickhouse-server/config.xml --pid-file=/run/clickhouse-server/clickhouse-server.pid\n\
                RuntimeDirectory=clickhouse-server\nRestart=always\nRestartSec=30\n\
                LimitCORE=infinity\nLimitNOFILE=500000\n\
                CapabilityBoundingSet=CAP_NET_ADMIN CAP_IPC_LOCK CAP_SYS_NICE CAP_NET_BIND_SERVICE\n\
                AmbientCapabilities=CAP_NET_ADMIN CAP_IPC_LOCK CAP_SYS_NICE CAP_NET_BIND_SERVICE\n\n\
                [Install]\nWantedBy=multi-user.target\n";
    format!(
        "if ! command -v clickhouse-server >/dev/null 2>&1; then\n\
           echo '>> Downloading ClickHouse {CH_VERSION} (vendor static build)'\n\
           tmp=/var/lib/sentient/downloads/clickhouse && rm -rf \"$tmp\" && mkdir -p \"$tmp\" && cd \"$tmp\"\n\
           curl -fsSL -o {tgz} {url}\n\
           tar -xzf {tgz}\n\
           ./clickhouse-common-static-{CH_VERSION}/usr/bin/clickhouse install --noninteractive --binary-path /usr/bin --config-path /etc/clickhouse-server \\\n\
             --log-path /var/log/clickhouse-server --data-path /var/lib/clickhouse --pid-path /run/clickhouse-server \\\n\
             --user clickhouse --group clickhouse >/dev/null\n\
           cd / && rm -rf \"$tmp\"\n\
         fi\n\
         [ -f /etc/systemd/system/{CH_UNIT}.service ] || [ -f /usr/lib/systemd/system/{CH_UNIT}.service ] || cat > /etc/systemd/system/{CH_UNIT}.service <<'SENTIENTEOF'\n{unit}SENTIENTEOF\n\
         systemctl daemon-reload\n"
    )
}

// ---------------------------------------------------------------------------
// Phase 2 — the platform
// ---------------------------------------------------------------------------

/// Where the payload tar is before the privileged step unpacks it.
fn obtain_payload(sink: &ProgressFn, cfg: &NativeConfig) -> Result<PathBuf, String> {
    let name = crate::native::linux_payload_name();
    match &cfg.source {
        ArtifactSource::Bundled { dir } => {
            let tar = dir.join(&name);
            if tar.exists() { Ok(tar) } else { Err(format!("the offline bundle is missing {}", tar.display())) }
        }
        ArtifactSource::Remote { base_url } if !base_url.is_empty() => {
            let dl = std::env::temp_dir().join("sentient-spm");
            std::fs::create_dir_all(&dl).map_err(|e| format!("create {}: {e}", dl.display()))?;
            let dest = dl.join(&name);
            step(sink, "Downloading the SENTIENT program files");
            crate::distro::download(&format!("{}/{name}", base_url.trim_end_matches('/')), &dest, sink)?;
            Ok(dest)
        }
        ArtifactSource::Remote { .. } => Err(
            "The SENTIENT program files are missing and this is not an offline bundle. Use the offline \
             installer, or configure a release manifest.".into(),
        ),
    }
}

fn env_file_body(cfg: &NativeConfig) -> String {
    let mut body = String::from("# SENTIENT service environment, read by systemd (EnvironmentFile=).\n# Written by the SENTIENT Platform Manager; edit and `systemctl restart sentient`.\n");
    for (k, v) in crate::native::service_env(cfg) {
        // systemd's EnvironmentFile takes shell-like quoting.
        body.push_str(&format!("{k}={}\n", shq(&v)));
    }
    body
}

fn unit_body(cfg: &NativeConfig) -> String {
    let ch = cfg.flavor.uses_clickhouse();
    let deps = if ch { format!("{PG_UNIT}.service {CH_UNIT}.service") } else { format!("{PG_UNIT}.service") };
    format!(
        "[Unit]\n\
         Description=SENTIENT IIoT platform\n\
         After=network-online.target {deps}\n\
         Wants=network-online.target\n\
         Requires={deps}\n\n\
         [Service]\n\
         Type=simple\n\
         User={APP_USER}\n\
         Group={APP_USER}\n\
         EnvironmentFile={ENV_FILE}\n\
         WorkingDirectory={root}\n\
         ExecStart={exe}\n\
         Restart=on-failure\n\
         RestartSec=10\n\
         LimitNOFILE=65536\n\
         StandardOutput=append:{LOG_DIR}/sentient.log\n\
         StandardError=inherit\n\
         AmbientCapabilities=CAP_NET_BIND_SERVICE\n\n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        root = cfg.install_dir.display(),
        exe = cfg.install_dir.join("bin").join("sentient-server").display(),
    )
}

/// Keeps SENTIENT's log file small. systemd holds the file open for the
/// service (`StandardOutput=append:`), so it is packed and emptied in place:
/// moving it away would only make the service write on into the moved file.
///
/// What is written while the first part is packed is packed after it. When
/// packing fails (a full disk), the file is emptied all the same: a server
/// that runs is worth more than its old log.
const ROTATE_SH: &str = r#"#!/bin/sh
# Written by the SENTIENT Platform Manager. SENTIENT's log file is packed to
# sentient.log.1.gz (.2.gz ... are older) and emptied once it is larger than
# SENTIENT_LOG_MAX_MB. SENTIENT_LOG_KEEP packed files are kept. Set both in
# sentient.env.
log=${1:-/var/log/sentient/sentient.log}
max=${SENTIENT_LOG_MAX_MB:-100}
keep=${SENTIENT_LOG_KEEP:-5}
case $max in ''|*[!0-9]*|0) max=100 ;; esac
case $keep in ''|*[!0-9]*|0) keep=5 ;; esac
[ -f "$log" ] || exit 0
[ -w "$log" ] || { echo "<4>$log is not writable, so it is not made smaller" >&2; exit 1; }
size=$(stat -c %s "$log") || exit 1
[ "$size" -gt $((max * 1024 * 1024)) ] || exit 0

for old in "$log".*.gz; do
  n=${old#"$log".}; n=${n%.gz}
  case $n in ''|*[!0-9]*) continue ;; esac
  [ "$n" -lt "$keep" ] || rm -f "$old"
done
new=$log.new
rm -f "$new"
if head -c "$size" "$log" | gzip > "$new" && gzip -t "$new"; then
  i=$keep
  while [ "$i" -gt 1 ]; do
    [ ! -f "$log.$((i - 1)).gz" ] || mv -f "$log.$((i - 1)).gz" "$log.$i.gz"
    i=$((i - 1))
  done
  # Quickly one after the other: a line written in between is lost.
  tail -c +$((size + 1)) "$log" | gzip >> "$new"
  mv -f "$new" "$log.1.gz" && : > "$log"
else
  rm -f "$new"
  : > "$log" || exit 1
  echo "<4>$log could not be packed, so its $size bytes were dropped" >&2
fi
"#;

/// The root part of install, repair and update that sets up the log
/// rotation: [`ROTATE_SH`] every five minutes. Its own timer, not logrotate:
/// that runs once a day, too rarely for a busy server, and not every
/// distribution installs it.
///
/// It runs as SENTIENT's own user, because the folder is that user's and
/// root would follow a link placed there. systemd creates the log file as
/// root, so the file is handed over first.
fn log_rotation_script() -> String {
    format!(
        "mkdir -p /etc/sentient\n\
         cat > {LOG_SCRIPT} <<'SENTIENTEOF'\n{ROTATE_SH}SENTIENTEOF\n\
         chmod 0755 {LOG_SCRIPT}\n\
         cat > /etc/systemd/system/{LOG_UNIT}.service <<'SENTIENTEOF'\n\
         [Unit]\n\
         Description=Keep the SENTIENT log file small\n\
         ConditionPathExists={LOG_DIR}/sentient.log\n\n\
         [Service]\n\
         Type=oneshot\n\
         User={APP_USER}\n\
         Group={APP_USER}\n\
         SupplementaryGroups={ADMIN_GROUP}\n\
         EnvironmentFile=-{ENV_FILE}\n\
         ExecStartPre=+/bin/chown -h {APP_USER}:{APP_USER} {LOG_DIR}/sentient.log\n\
         ExecStart=/bin/sh {LOG_SCRIPT}\n\
         Nice=10\n\
         IOSchedulingClass=idle\n\
         LogLevelMax=notice\n\
         SENTIENTEOF\n\
         cat > /etc/systemd/system/{LOG_UNIT}.timer <<'SENTIENTEOF'\n\
         [Unit]\n\
         Description=Keep the SENTIENT log file small\n\n\
         [Timer]\n\
         OnCalendar=*:0/5\n\n\
         [Install]\n\
         WantedBy=timers.target\n\
         SENTIENTEOF\n\
         chmod 0644 /etc/systemd/system/{LOG_UNIT}.service /etc/systemd/system/{LOG_UNIT}.timer\n\
         systemctl daemon-reload\n\
         systemctl enable {LOG_UNIT}.timer >/dev/null 2>&1\n\
         systemctl restart {LOG_UNIT}.timer\n\
         systemctl start --no-block {LOG_UNIT}.service\n"
    )
}

/// Set the log rotation up on an installation that has none (idempotent).
pub fn set_up_log_rotation(sink: &ProgressFn) -> Result<(), String> {
    exec::run_privileged(sink, &format!("set -e\n{}{}", admin_group_script(), log_rotation_script()))
}

/// The packed older parts of the log, oldest first.
pub fn packed_logs() -> Vec<PathBuf> {
    packed_logs_of(&Path::new(LOG_DIR).join("sentient.log"))
}

fn packed_logs_of(log: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(name)) = (log.parent(), log.file_name().map(|n| n.to_string_lossy().into_owned())) else { return Vec::new() };
    let mut found: Vec<(u32, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let file = e.file_name().to_string_lossy().into_owned();
            let n = file.strip_prefix(&name)?.strip_prefix('.')?.strip_suffix(".gz")?.parse().ok()?;
            Some((n, e.path()))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, p)| p).collect()
}

/// SQL that creates the role and database, tolerant of both existing.
fn pg_provision_sql(cfg: &NativeConfig) -> (String, String) {
    (
        format!("CREATE USER {} WITH PASSWORD '{}' CREATEDB SUPERUSER;", cfg.db_user, cfg.db_password),
        format!("CREATE DATABASE {} OWNER {};", cfg.db_name, cfg.db_user),
    )
}

fn ch_provision_sql(cfg: &NativeConfig) -> String {
    format!(
        "CREATE USER IF NOT EXISTS {u} IDENTIFIED WITH sha256_password BY '{p}'; \
         CREATE DATABASE IF NOT EXISTS {d}; \
         {grant}",
        u = cfg.ch_user, p = cfg.ch_password, d = cfg.ch_db, grant = ch_grant_sql(cfg)
    )
}

/// SENTIENT's user owns this ClickHouse, as it does in the Docker stack:
/// a restore creates a database beside the live one, putting it into
/// service exchanges tables between the two, and removing kept data drops
/// databases.
fn ch_grant_sql(cfg: &NativeConfig) -> String {
    // Not `ALL`: ClickHouse's own admin may grant only what it holds with
    // grant option, which is not every privilege.
    format!(
        "GRANT SELECT, INSERT, ALTER, CREATE DATABASE, CREATE TABLE, CREATE VIEW, DROP DATABASE, DROP TABLE, DROP VIEW, \
         TRUNCATE, OPTIMIZE, SHOW ON *.* TO {};",
        cfg.ch_user
    )
}

/// Give SENTIENT's ClickHouse user its rights (installs from before the
/// grant covered more than its own database). Idempotent.
pub fn grant_clickhouse(cfg: &NativeConfig) -> Result<(), String> {
    exec::run_privileged(
        &crate::progress::noop(),
        &format!("clickhouse-client --port {} -q {}\n", cfg.ch_native_port, shq(&ch_grant_sql(cfg))),
    )
}

/// Lay down the platform, create the database, install the schema, register
/// and start the unit. Assumes [`setup`] has run.
/// Run SQL against the SENTIENT database as the postgres superuser.
pub(crate) fn run_sql(cfg: &NativeConfig, sql: &str) -> Result<(), String> {
    let script = format!(
        "runuser -u postgres -- psql -p {} -d {} -v ON_ERROR_STOP=1 -qAt -c {}",
        cfg.pg_port,
        shq(&cfg.db_name),
        shq(sql)
    );
    exec::run_privileged(&crate::progress::noop(), &script)
}

/// One SQL statement as the postgres superuser in `db`, its output trimmed.
pub(crate) fn superuser_sql(cfg: &NativeConfig, db: &str, sql: &str) -> Result<String, String> {
    let script = format!(
        "runuser -u postgres -- psql -p {} -d {} -v ON_ERROR_STOP=1 -qAt -c {}",
        cfg.pg_port,
        shq(db),
        shq(sql)
    );
    match exec::privileged_output(&script) {
        Some((true, out, _)) => Ok(out.trim().to_string()),
        Some((false, _, err)) => Err(err.trim().to_string()),
        None => Err("could not run psql".into()),
    }
}

pub fn deploy(sink: ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    if !is_ready(cfg) {
        return Err("database prerequisites are not installed. Run setup first".into());
    }
    let install_dir = cfg.install_dir.display().to_string();
    let state_dir = cfg.state_dir.display().to_string();
    let staged = cfg.install_dir.join("bin").join("sentient-install").exists();
    let payload = if staged { None } else { Some(obtain_payload(&sink, cfg)?) };
    bail_if_cancelled()?;

    let (create_user, create_db) = pg_provision_sql(cfg);
    let db_url = format!("postgresql://{}:{}@127.0.0.1:{}/{}", cfg.db_user, cfg.db_password, cfg.pg_port, cfg.db_name);
    let demo = if cfg.load_demo { " --load-demo" } else { "" };

    step(&sink, "Installing the SENTIENT program files and service");
    let mut script = format!(
        "set -e\n\
         id -u {APP_USER} >/dev/null 2>&1 || useradd --system --home-dir {state} --shell \"$(command -v nologin || echo /bin/false)\" {APP_USER}\n\
         mkdir -p {inst} {state}/reports {state}/vc-repos {LOG_DIR} /etc/sentient\n",
        inst = shq(&install_dir), state = shq(&state_dir),
    );
    if let Some(tar) = &payload {
        script.push_str(&format!(
            "tar -xf {} -C {}\n", shq(&tar.display().to_string()), shq(&install_dir)
        ));
    }
    script.push_str(&format!(
        "chmod 755 {inst}/bin/*\n\
         if [ -n \"$(ls -A {inst}/fonts 2>/dev/null)\" ]; then mkdir -p /usr/share/fonts/truetype/sentient && cp -f {inst}/fonts/* /usr/share/fonts/truetype/sentient/ && (fc-cache -f >/dev/null 2>&1 || true); fi\n\
         chown -R {APP_USER}:{APP_USER} {state} {LOG_DIR}\n\
         chmod 755 {LOG_DIR}\n\
         [ -f {inst}/bin/sentient-install ] || {{ echo 'the payload unpacked but bin/sentient-install is not where expected' >&2; exit 1; }}\n\
         echo '>> Creating the SENTIENT database'\n\
         runuser -u postgres -- psql -p {pgport} -qAt -c {cu} 2>/dev/null || true\n\
         runuser -u postgres -- psql -p {pgport} -qAt -c {cd} 2>/dev/null || true\n",
        inst = shq(&install_dir), state = shq(&state_dir), pgport = cfg.pg_port,
        cu = shq(&create_user), cd = shq(&create_db),
    ));
    if cfg.flavor.uses_clickhouse() {
        script.push_str(&format!(
            "clickhouse-client --port {} -n -q {}\n", cfg.ch_native_port, shq(&ch_provision_sql(cfg))
        ));
    }
    script.push_str(&format!(
        "echo '>> Writing the configuration'\n\
         cat > {ENV_FILE} <<'SENTIENTEOF'\n{env}SENTIENTEOF\n\
         {access}\
         if runuser -u postgres -- psql -p {pgport} -d {db} -tAc \"SELECT to_regclass('public.tb_user') IS NOT NULL\" 2>/dev/null | grep -q t; then\n\
           echo '>> Checking the SENTIENT database (nothing is changed when it is already installed)'\n\
         else\n\
           echo '>> Installing the SENTIENT schema (one-time)'\n\
         fi\n\
         set -a; . {ENV_FILE}; set +a\n\
         if ! DATABASE_URL={url} {inst}/bin/sentient-install --data-dir {inst}/data{demo} 2>&1 | tail -n 3; then\n\
           echo '>> note: the schema installer returned an error. If the database was already installed this is expected. Continuing.'\n\
         fi\n\
         {stock_fix}\
         runuser -u postgres -- psql -p {pgport} -d {db} -v ON_ERROR_STOP=1 -qAt -c {conn}\n\
         echo '>> Registering the SENTIENT service'\n\
         cat > {UNIT_FILE} <<'SENTIENTEOF'\n{unit}SENTIENTEOF\n\
         {rotation}\
         systemctl enable {APP_UNIT} >/dev/null 2>&1\n\
         systemctl restart {APP_UNIT}\n",
        env = env_file_body(cfg), unit = unit_body(cfg), rotation = log_rotation_script(), inst = shq(&install_dir), url = shq(&db_url), access = admin_group_script(),
        pgport = cfg.pg_port, db = shq(&cfg.db_name), conn = shq(&crate::native::connectivity_sql(cfg.mqtt_port, cfg.coap_port)),
        stock_fix = if cfg.flavor == stack::Flavor::Stock {
            format!(
                "runuser -u postgres -- psql -p {} -d {} -v ON_ERROR_STOP=1 -qAt -c {}\n",
                cfg.pg_port,
                shq(&cfg.db_name),
                shq(&crate::native::stock_ts_kv_sql(&cfg.db_user))
            )
        } else {
            String::new()
        },
    ));
    // The schema installer's "already there" error on a kept database is
    // shown as a plain line, not a red one.
    exec::run_privileged(&crate::schema_output::filter(sink.clone()), &script)?;
    bail_if_cancelled()?;

    step(&sink, "Starting SENTIENT");
    for _ in 0..90 {
        bail_if_cancelled()?;
        if crate::native::is_running(cfg.http_port) {
            // Other computers reach it only through the firewall (audit I4).
            match open_firewall(cfg) {
                Ok(Some(which)) => log(&sink, format!("Opened ports {}/tcp, {}/tcp and {}/udp in {which}.", cfg.http_port, cfg.mqtt_port, cfg.coap_port)),
                Ok(None) => {}
                Err(e) => sink(Progress::Log { line: format!("!! The firewall was not opened, so other computers may not reach SENTIENT: {e}") }),
            }
            sink(Progress::Done { message: format!("SENTIENT is serving on port {}", cfg.http_port) });
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    log(&sink, logs(cfg, 20));
    Err("SENTIENT did not start listening within 90s. Check the service log".into())
}

/// The passwords SENTIENT runs with, read back from its environment file
/// (root-only: through polkit unless the job already runs as root).
#[derive(Debug, Clone, Default)]
pub struct EnvSecrets {
    pub db_password: String,
    pub jwt_secret: String,
    pub ch_password: String,
}

/// `KEY='value'` lines as [`env_file_body`] writes them.
fn env_value(text: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    let raw = text.lines().find_map(|l| l.strip_prefix(&prefix))?;
    let inner = raw.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')).unwrap_or(raw);
    Some(inner.replace("'\\''", "'"))
}

/// The root part of install and repair that lets the Platform Manager read
/// SENTIENT's configuration without root: the [`ADMIN_GROUP`] group with
/// the installing account (the user behind pkexec or sudo) and the service
/// user in it, `/etc/sentient` root:group 0750 and the environment file
/// root:group 0640. systemd reads `EnvironmentFile=` as root; the service
/// user reads beside it as a member.
fn admin_group_script() -> String {
    format!(
        "getent group {G} >/dev/null 2>&1 || groupadd --system {G}\n\
         if id -u {APP_USER} >/dev/null 2>&1; then usermod -aG {G} {APP_USER} || true; fi\n\
         WHO=\"${{PKEXEC_UID:-${{SUDO_UID:-}}}}\"\n\
         if [ -n \"$WHO\" ] && [ \"$WHO\" != 0 ]; then\n\
           WHO_NAME=$(id -nu \"$WHO\" 2>/dev/null || true)\n\
           if [ -n \"$WHO_NAME\" ]; then usermod -aG {G} \"$WHO_NAME\" && echo \">> $WHO_NAME may now read the SENTIENT configuration (after signing in again)\"; fi\n\
         fi\n\
         mkdir -p /etc/sentient\n\
         chown root:{G} /etc/sentient && chmod 0750 /etc/sentient\n\
         if [ -f {ENV_FILE} ]; then chown root:{G} {ENV_FILE} && chmod 0640 {ENV_FILE}; fi\n",
        G = ADMIN_GROUP,
    )
}

/// May this account read SENTIENT's configuration (and so its passwords)
/// without asking for the administrator password?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvAccess {
    /// Yes (root, or a member of [`ADMIN_GROUP`] in this session).
    Readable,
    /// It is a member, but this session started before it was added.
    AfterSignIn,
    /// Not a member: an install from before the group, until Repair.
    NeedsRepair,
    /// There is no configuration file.
    Missing,
}

pub const AFTER_SIGN_IN: &str = "Available after you sign in again (your account was given access to SENTIENT's settings).";
pub const NEEDS_REPAIR: &str = "Needs the administrator password. Repair once and the Platform Manager reads it without one.";

fn user_listed_in(group: &str) -> bool {
    let me = sys::output("id", &["-un"]).map(|(_, o, _)| String::from_utf8_lossy(&o).trim().to_string()).unwrap_or_default();
    let groups = std::fs::read_to_string("/etc/group").unwrap_or_default();
    !me.is_empty() && listed(&groups, group, &me)
}

/// `name` among the members of `group` in /etc/group's text.
fn listed(groups: &str, group: &str, name: &str) -> bool {
    groups
        .lines()
        .find_map(|l| {
            let mut f = l.split(':');
            (f.next() == Some(group)).then(|| f.nth(2).unwrap_or("").split(',').any(|m| m.trim() == name))
        })
        .unwrap_or(false)
}

pub fn env_access() -> EnvAccess {
    match std::fs::File::open(ENV_FILE) {
        Ok(_) => EnvAccess::Readable,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => EnvAccess::Missing,
        Err(_) if user_listed_in(ADMIN_GROUP) => EnvAccess::AfterSignIn,
        Err(_) => EnvAccess::NeedsRepair,
    }
}

/// The environment file's text: read directly when this account may, else
/// through the root helper — which asks for the password only inside an
/// action the user started (crate::elevation); a page gets a message.
fn read_env_text() -> Result<String, String> {
    match std::fs::read_to_string(ENV_FILE) {
        Ok(t) => return Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(format!("{ENV_FILE} is missing")),
        Err(_) => {}
    }
    let (ok, out, err) = exec::privileged_output(&format!("cat {ENV_FILE}")).ok_or("could not read the SENTIENT environment")?;
    if ok {
        return Ok(out);
    }
    if crate::elevation::ElevationError::from_message(&err) == Some(crate::elevation::ElevationError::NotNow) {
        return Err(match env_access() {
            EnvAccess::AfterSignIn => AFTER_SIGN_IN.to_string(),
            _ => NEEDS_REPAIR.to_string(),
        });
    }
    Err(format!("read {ENV_FILE}: {}", err.trim()))
}

pub fn read_secrets(_cfg: &NativeConfig) -> Result<EnvSecrets, String> {
    let out = read_env_text()?;
    // postgresql://user:password@host:port/db
    let url = env_value(&out, "DATABASE_URL").ok_or("the environment file has no DATABASE_URL")?;
    let db_password = url
        .split_once("://")
        .and_then(|(_, rest)| rest.rsplit_once('@'))
        .and_then(|(cred, _)| cred.split_once(':'))
        .map(|(_, p)| p.to_string())
        .ok_or("DATABASE_URL carries no password")?;
    Ok(EnvSecrets {
        db_password,
        jwt_secret: env_value(&out, "JWT_SECRET").unwrap_or_default(),
        ch_password: env_value(&out, "CLICKHOUSE_PASSWORD").unwrap_or_default(),
    })
}

// ---------------------------------------------------------------------------
// An installation the Platform Manager did not record (adopt)
// ---------------------------------------------------------------------------

/// Where `sentient.service` runs SENTIENT from, read from its unit file
/// (readable without root). None when there is no such unit.
pub fn installed_dir() -> Option<PathBuf> {
    let unit = std::fs::read_to_string(UNIT_FILE).ok()?;
    let exe = unit.lines().find_map(|l| l.trim().strip_prefix("ExecStart="))?.split_whitespace().next()?.to_string();
    let exe = PathBuf::from(exe.trim_start_matches(['-', '@', '+', '!']));
    Some(exe.parent()?.parent()?.to_path_buf())
}

/// Whether the SENTIENT unit is running.
pub fn installed_running() -> bool {
    sys::output("systemctl", &["is-active", "--quiet", APP_UNIT]).map(|(ok, _, _)| ok).unwrap_or(false)
}

/// A SENTIENT systemd installation read back from its unit and environment.
#[derive(Debug, Clone)]
pub struct FoundNative {
    /// Its configuration, passwords included.
    pub cfg: NativeConfig,
    pub running: bool,
    pub notes: Vec<String>,
    /// Why it cannot be managed, when it cannot.
    pub problem: Option<String>,
}

/// Variables the engine writes itself (`service_env`, `storage_env`).
const ENGINE_ENV: &[&str] = &[
    "DATABASE_URL", "UI_DIR", "REPORT_OUTPUT_DIR", "VC_REPOS_PATH", "JWT_SECRET", "SERVER__HOST", "SERVER__PORT",
    "LICENSE_SERVER_URL", "CLICKHOUSE_URL", "CLICKHOUSE_DATABASE", "CLICKHOUSE_USER", "CLICKHOUSE_PASSWORD",
    "TS_TYPE", "TS_LATEST_TYPE", "TS_LATEST_CACHE", "TS_LATEST_CACHE_TTL_SECS", "SENTIENT_TIMESCALE_ENABLED",
];

/// Read the installation `sentient.service` runs (as root: its environment
/// file holds the passwords). None when there is no such unit.
pub fn read_installed() -> Option<Result<FoundNative, String>> {
    let install_dir = installed_dir()?;
    Some((|| {
        let text = read_env_text()?;
        let env: Vec<(String, String)> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter_map(|l| l.split_once('=').map(|(k, _)| k.trim().to_string()))
            .filter_map(|k| env_value(&text, &k).map(|v| (k, v)))
            .collect();
        let get = |k: &str| env.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        let mut notes = Vec::new();
        let mut problem = None;
        let db = get("DATABASE_URL").and_then(crate::distro::adopt::parse_db_url).ok_or("SENTIENT's DATABASE_URL could not be read")?;
        if !matches!(db.host.as_str(), "127.0.0.1" | "localhost" | "::1") {
            problem = Some(format!("SENTIENT's database is on {}; the Platform Manager manages a PostgreSQL on this computer only.", db.host));
        }
        let ch_url = get("CLICKHOUSE_URL").filter(|u| !u.is_empty());
        let flavor = if ch_url.is_some() { stack::Flavor::Clickhouse } else { stack::Flavor::Stock };
        let (ch_http_port, ch_native_port) = match ch_url {
            Some(url) => {
                let http = url.rsplit(':').next().and_then(|p| p.trim_end_matches('/').parse().ok()).unwrap_or(8123);
                let tcp = std::fs::read_to_string("/etc/clickhouse-server/config.d/sentient.xml")
                    .ok()
                    .and_then(|x| x.split("<tcp_port>").nth(1)?.split('<').next()?.trim().parse().ok())
                    .unwrap_or(9000);
                (http, tcp)
            }
            None => (8123, 9000),
        };
        let own: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let state_dir = get("REPORT_OUTPUT_DIR")
            .and_then(|p| Path::new(p).parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("/var/lib/sentient"));
        let mut cfg = NativeConfig {
            install_dir: install_dir.clone(),
            pg_dir: PathBuf::new(),
            state_dir,
            db_name: db.database.clone(),
            db_user: db.user.clone(),
            db_password: db.password.clone(),
            pg_superuser_password: String::new(),
            http_port: get("SERVER__PORT").and_then(|p| p.parse().ok()).unwrap_or(8080),
            mqtt_port: 1883,
            coap_port: 5683,
            pg_port: db.port,
            load_demo: false,
            source: ArtifactSource::Remote { base_url: String::new() },
            license_server_url: get("LICENSE_SERVER_URL").unwrap_or("https://license.invenia.in").to_string(),
            extra_env: Vec::new(),
            jwt_secret: get("JWT_SECRET").unwrap_or_default().to_string(),
            flavor,
            tuning: stack::Tuning::from_env(own, ENGINE_ENV),
            pg: stack::PgTuning::default(),
            ch: stack::ChTuning::default(),
            ch_db: get("CLICKHOUSE_DATABASE").unwrap_or("sentient").to_string(),
            ch_user: get("CLICKHOUSE_USER").unwrap_or("sentient").to_string(),
            ch_password: get("CLICKHOUSE_PASSWORD").unwrap_or_default().to_string(),
            ch_http_port,
            ch_native_port,
            old_pg: Default::default(),
        };
        // PostgreSQL's settings as the server has them: through SENTIENT's
        // own database login when it answers, else as the postgres account
        // (through the root helper, never a new password prompt on a page).
        let probe = cfg.clone();
        let show = |name: &str| {
            pg_show_tcp(&probe, name).or_else(|| exec::privileged_output(&format!("runuser -u postgres -- psql -p {} -qAt -c {}", probe.pg_port, shq(&format!("SHOW {name}"))))
                .filter(|(ok, _, _)| *ok)
                .map(|(_, out, _)| out.trim().to_string())
                .filter(|v| !v.is_empty()))
        };
        if let Some(v) = show("max_connections").and_then(|v| v.parse().ok()) {
            cfg.pg.pg_max_connections = v;
        }
        for (name, slot) in [
            ("shared_buffers", &mut cfg.pg.pg_shared_buffers),
            ("work_mem", &mut cfg.pg.pg_work_mem),
            ("effective_cache_size", &mut cfg.pg.pg_effective_cache_size),
        ] {
            if let Some(v) = show(name) {
                *slot = v;
            }
        }
        if !install_dir.join("bin").join("sentient-install").exists() {
            notes.push(format!("{} has no bin/sentient-install, which updates need.", install_dir.display()));
        }
        Ok(FoundNative { cfg, running: installed_running(), notes, problem })
    })())
}

/// `SHOW name` as SENTIENT's database user over TCP (its password is in
/// `cfg`), without root.
fn pg_show_tcp(cfg: &NativeConfig, name: &str) -> Option<String> {
    if cfg.db_password.is_empty() {
        return None;
    }
    let out = sys::host_command_env("psql", &[("PGPASSWORD", cfg.db_password.as_str()), ("PGCONNECT_TIMEOUT", "5")])
        .args(["-h", "127.0.0.1", "-p", &cfg.pg_port.to_string(), "-U", &cfg.db_user, "-d", &cfg.db_name, "-w", "-qAt", "-c", &format!("SHOW {name}")])
        .output()
        .ok()?;
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !v.is_empty()).then_some(v)
}

/// Check the Platform Manager can do its work on a found installation.
pub fn verify_installed(found: &FoundNative) -> Result<(), String> {
    if let Some(p) = &found.problem {
        return Err(p.clone());
    }
    let cfg = &found.cfg;
    let (ok, out, err) = exec::privileged_output(&format!(
        "runuser -u postgres -- psql -p {} -d {} -qAt -c 'SELECT 1'",
        cfg.pg_port,
        shq(&cfg.db_name)
    ))
    .ok_or("could not run psql as the postgres user")?;
    if !ok || out.trim() != "1" {
        return Err(format!("Could not run SQL in the database {}: {}", cfg.db_name, err.trim()));
    }
    if cfg.flavor.uses_clickhouse() {
        let ok = exec::privileged_output(&format!(
            "clickhouse-client --port {} --user {} --password {} --query 'SELECT 1'",
            cfg.ch_native_port,
            shq(&cfg.ch_user),
            shq(&cfg.ch_password)
        ))
        .is_some_and(|(ok, out, _)| ok && out.trim() == "1");
        if !ok {
            return Err(format!("Could not query ClickHouse on port {} as {}.", cfg.ch_native_port, cfg.ch_user));
        }
    }
    if found.running && !crate::native::is_running(cfg.http_port) {
        return Err(format!("SENTIENT is running but does not answer on port {}.", cfg.http_port));
    }
    Ok(())
}

/// A root-only file of SENTIENT's (as root, through polkit unless already
/// root); `None` if it is not there.
pub fn read_private_file(path: &str) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => return Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {}
    }
    let (ok, out, err) = exec::privileged_output(&format!("if [ -f {p} ]; then cat {p}; else echo __missing__ >&2; fi", p = shq(path)))
        .ok_or("could not run the administrator command")?;
    match (ok, err.contains("__missing__")) {
        (_, true) => Ok(None),
        (true, false) => Ok(Some(out)),
        (false, false) => Err(format!("read {path}: {}", err.trim())),
    }
}

/// Write a file SENTIENT's service reads (owner sentient, mode 0600),
/// replacing it in one step.
pub fn write_private_file(sink: &ProgressFn, path: &str, text: &str) -> Result<(), String> {
    let script = format!(
        "set -e\numask 077\ncat > {tmp} <<'SENTIENTEOF'\n{text}SENTIENTEOF\nchown {APP_USER}:{APP_USER} {tmp}\nchmod 600 {tmp}\nmv -f {tmp} {p}\n",
        tmp = shq(&format!("{path}.spm-new")),
        p = shq(path),
        text = if text.ends_with('\n') { text.to_string() } else { format!("{text}\n") },
    );
    exec::run_privileged(sink, &script)
}

/// Whether SENTIENT's environment file (where Linux keeps the passwords) is
/// there.
pub fn env_file_exists() -> bool {
    match std::fs::metadata(ENV_FILE) {
        Ok(_) => return true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => {}
    }
    exec::privileged_output(&format!("test -f {ENV_FILE}")).is_some_and(|(ok, _, _)| ok)
}

/// The passwords are gone with the environment file: give the database
/// users new ones (as root, through the postgres account and ClickHouse's
/// default user) and SENTIENT a new sign-in secret, which signs everyone
/// out. Fills them into `cfg` for [`deploy`] to write.
pub fn reissue_secrets(sink: &ProgressFn, cfg: &mut NativeConfig) -> Result<(), String> {
    step(sink, "Setting new database passwords (the configuration file was missing)");
    cfg.db_password = crate::native::generate_secret();
    cfg.jwt_secret = crate::native::generate_secret();
    let mut script = format!(
        "set -e\nrunuser -u postgres -- psql -p {} -v ON_ERROR_STOP=1 -qAt -c {}\n",
        cfg.pg_port,
        shq(&format!("ALTER USER {} WITH PASSWORD '{}';", cfg.db_user, cfg.db_password)),
    );
    if cfg.flavor.uses_clickhouse() {
        cfg.ch_password = crate::native::generate_secret();
        script.push_str(&format!(
            "clickhouse-client --port {} -q {}\n",
            cfg.ch_native_port,
            shq(&format!("ALTER USER {} IDENTIFIED WITH sha256_password BY '{}'", cfg.ch_user, cfg.ch_password)),
        ));
    }
    exec::run_privileged(sink, &script)
}

/// Apply changed settings: rewrite the environment file and, when
/// `pg_changed`, PostgreSQL's parameters (restarting the database), then
/// restart SENTIENT. Waiting for it to answer is the caller's.
pub fn reconfigure(sink: &ProgressFn, cfg: &NativeConfig, pg_changed: bool) -> Result<(), String> {
    step(sink, "Writing the SENTIENT configuration");
    let mut script = format!(
        "set -e\n\
         systemctl stop {APP_UNIT}\n\
         cat > {ENV_FILE} <<'SENTIENTEOF'\n{env}SENTIENTEOF\n\
         {access}",
        env = env_file_body(cfg),
        access = admin_group_script()
    );
    if pg_changed {
        let mut alter = String::new();
        for (k, v) in cfg.pg.settings() {
            alter.push_str(&format!(" -c {}", shq(&format!("ALTER SYSTEM SET {k} = '{v}';"))));
        }
        script.push_str(&format!(
            "echo '>> Applying the PostgreSQL parameters'\n\
             runuser -u postgres -- psql -p {port} -v ON_ERROR_STOP=1 -qAt{alter}\n\
             systemctl restart {PG_UNIT}\n\
             for i in $(seq 1 120); do runuser -u postgres -- pg_isready -q -p {port} && break; sleep 1; done\n",
            port = cfg.pg_port
        ));
    }
    if cfg.flavor.uses_clickhouse() {
        script.push_str(&format!(
            "clickhouse-client --port {} -q {} || echo '>> note: could not grant ClickHouse rights'\n",
            cfg.ch_native_port,
            shq(&ch_grant_sql(cfg))
        ));
    }
    script.push_str(&format!("systemctl start {APP_UNIT}\n"));
    exec::run_privileged(sink, &script)
}

/// ClickHouse's service is installed although the installation no longer
/// uses it (a migration away from ClickHouse keeps it, with its history).
pub fn clickhouse_left_behind(cfg: &NativeConfig) -> bool {
    // Running or set to start at boot; removing it disables it (the program
    // itself stays installed).
    let enabled = sys::output("systemctl", &["is-enabled", "--quiet", CH_UNIT]).map(|(ok, _, _)| ok).unwrap_or(false);
    !cfg.flavor.uses_clickhouse() && unit_exists(CH_UNIT) && (enabled || unit_state(CH_UNIT) == "running")
}

/// Remove SENTIENT's ClickHouse database and stop and disable the service.
/// The program stays installed. Cannot be undone.
pub fn remove_clickhouse(sink: &ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    step(sink, "Removing ClickHouse's SENTIENT data and stopping the service");
    exec::run_privileged(
        sink,
        &format!(
            "clickhouse-client --port {} -q {} || true
systemctl disable --now {CH_UNIT}
",
            cfg.ch_native_port,
            shq(&format!("DROP DATABASE IF EXISTS {}", cfg.ch_db))
        ),
    )
}

/// Stop the SENTIENT unit alone (PostgreSQL keeps running) and wait.
pub fn stop_server(sink: &ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    step(sink, "Stopping SENTIENT");
    exec::run_privileged(sink, &format!("systemctl stop {APP_UNIT}"))?;
    for _ in 0..60 {
        if !crate::native::is_running(cfg.http_port) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    Err("SENTIENT did not stop within a minute".into())
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

pub fn status(cfg: &NativeConfig) -> NativeStatus {
    let mut units = vec![PG_UNIT];
    if cfg.flavor.uses_clickhouse() {
        units.push(CH_UNIT);
    }
    units.push(APP_UNIT);
    let services = units
        .iter()
        .map(|u| {
            let state = unit_state(u);
            ServiceStatus {
                name: format!("{u}.service"),
                status: match state.as_str() {
                    "running" => "Running".into(),
                    "stopped" => "Stopped".into(),
                    "absent" => "Not installed".into(),
                    other => other.to_string(),
                },
                state,
            }
        })
        .collect();
    NativeStatus {
        installed: Path::new(UNIT_FILE).exists() && cfg.install_dir.join("bin").join("sentient-server").exists(),
        running: crate::native::is_running(cfg.http_port),
        services,
    }
}

/// start | stop | restart. systemd orders the databases through `Requires=`.
pub fn control(sink: ProgressFn, _cfg: &NativeConfig, action: &str) -> Result<(), String> {
    if !matches!(action, "start" | "stop" | "restart") {
        return Err(format!("unknown action: {action}"));
    }
    step(&sink, &format!("{action} {APP_UNIT}"));
    exec::run_privileged(&sink, &format!("systemctl {action} {APP_UNIT}"))?;
    sink(Progress::Done { message: format!("{action}: done.") });
    Ok(())
}

/// The distribution's postgresql.service: running, stopped, absent or
/// unknown (crate::native::pg_stopped).
pub fn pg_unit_state() -> String {
    unit_state(PG_UNIT)
}

/// The databases in the PostgreSQL cluster that are not SENTIENT's (the
/// distribution's postgresql.service is shared). Empty when PostgreSQL is
/// not running: there is nothing to stop then. Asks for the administrator
/// password (the listing runs as the postgres account).
pub fn pg_other_databases(cfg: &NativeConfig) -> Result<Vec<String>, String> {
    if unit_state(PG_UNIT) != "running" {
        return Ok(Vec::new());
    }
    let script = format!("runuser -u postgres -- psql -p {} -XAtqc 'SELECT datname FROM pg_database'", cfg.pg_port);
    match exec::privileged_output(&script) {
        Some((true, out, _)) => {
            let all: Vec<String> = out.lines().map(str::to_string).collect();
            Ok(crate::stack_order::other_databases(&all, &cfg.db_name))
        }
        Some((false, _, err)) => Err(err.lines().last().unwrap_or("psql failed").trim().to_string()),
        None => Err("could not run psql as the postgres account".into()),
    }
}

/// The root script for a plan's steps (SENTIENT's own readiness is waited
/// for over HTTP by the caller): systemctl on each unit, in order, and a
/// wait for each database to answer.
pub(crate) fn stack_script(steps: &[crate::stack_order::Step], cfg: &NativeConfig) -> String {
    use crate::stack_order::{Part, Step};
    let unit = |p: Part| match p {
        Part::Sentient => APP_UNIT,
        Part::ClickHouse => CH_UNIT,
        Part::Postgres => PG_UNIT,
    };
    let mut s = String::from("set -e\n");
    s.push_str(WAIT_PG);
    s.push_str(
        "wait_port() {\n  for i in $(seq 1 \"$3\"); do\n    (exec 3<>/dev/tcp/127.0.0.1/\"$2\") 2>/dev/null && return 0\n    sleep 1\n  done\n  echo \"!! $1 did not answer on port $2 within $3 seconds.\"\n  exit 44\n}\n",
    );
    for step in steps {
        match step {
            // A unit that is not there (no ClickHouse any more) is passed over.
            Step::Stop(p) => s.push_str(&format!(
                "if systemctl cat {u}.service >/dev/null 2>&1; then echo '>> Stopping {l}'; systemctl stop {u}.service; fi\n",
                u = unit(*p),
                l = p.label()
            )),
            Step::Start(p) => s.push_str(&format!(
                "if systemctl cat {u}.service >/dev/null 2>&1; then echo '>> Starting {l}'; systemctl start {u}.service; fi\n",
                u = unit(*p),
                l = p.label()
            )),
            // Waited for only where the unit is there (as above).
            Step::Ready(Part::Postgres) => s.push_str(&format!("if systemctl cat {PG_UNIT}.service >/dev/null 2>&1; then wait_pg {}; fi\n", cfg.pg_port)),
            Step::Ready(Part::ClickHouse) => {
                s.push_str(&format!("if systemctl cat {CH_UNIT}.service >/dev/null 2>&1; then wait_port ClickHouse {} 180; fi\n", cfg.ch_http_port))
            }
            Step::Ready(Part::Sentient) => {}
            Step::KeepPostgres(why) => s.push_str(&format!("echo {}\n", shq(&format!(">> {why}")))),
        }
    }
    s
}

/// What a failed stack script means, from its exit code.
fn stack_error(e: &str) -> String {
    let code = |c: &str| e.contains(&format!("exited with {c}")) || e.contains(&format!("exit status: {c}"));
    if code("44") {
        "ClickHouse did not answer after it was started; the log above says more.".into()
    } else if code("43") {
        "PostgreSQL could not listen on its port because another program uses it (see the log above).".into()
    } else if code("41") {
        "PostgreSQL stopped while starting; its log is above.".into()
    } else if code("40") {
        "PostgreSQL did not answer within 4 minutes; its log is above.".into()
    } else {
        e.to_string()
    }
}

/// Start, stop or restart the whole stack in order (crate::stack_order):
/// SENTIENT, ClickHouse, PostgreSQL down; the reverse up, each waited for.
/// PostgreSQL stays running when it holds other databases, unless
/// `stop_shared_pg`.
pub fn control_stack(sink: ProgressFn, cfg: &NativeConfig, action: &str, stop_shared_pg: bool) -> Result<(), String> {
    use crate::stack_order::{self as order, Part, Step};
    let keep = if order::stops_postgres(action) && !stop_shared_pg {
        order::keep_postgres(&pg_other_databases(cfg), false)
    } else {
        None
    };
    let steps = order::plan(action, cfg.flavor.uses_clickhouse(), keep)?;
    if action != "stop" && !unit_exists(APP_UNIT) {
        return Err(format!("{APP_UNIT}.service is not installed: Repair writes it again."));
    }
    step(&sink, match action {
        "start" => "Starting SENTIENT and its databases",
        "stop" => "Stopping SENTIENT and its databases",
        _ => "Restarting SENTIENT and its databases",
    });
    exec::run_privileged(&sink, &stack_script(&steps, cfg)).map_err(|e| stack_error(&e))?;
    if steps.contains(&Step::Ready(Part::Sentient)) {
        step(&sink, "Waiting for SENTIENT to answer");
        if !order::wait_until(order::SENTIENT_READY_SECS, || crate::native::is_running(cfg.http_port)) {
            return Err(format!(
                "SENTIENT was started but does not answer on port {} after {} minutes. Its log says why.",
                cfg.http_port,
                order::SENTIENT_READY_SECS / 60
            ));
        }
    }
    sink(Progress::Done { message: order::done_message(action, &steps) });
    Ok(())
}

/// Start, stop or restart one systemd unit of the install (the caller checks
/// it is one of the install's own).
pub fn service_control(sink: ProgressFn, unit: &str, action: &str) -> Result<(), String> {
    if !matches!(action, "start" | "stop" | "restart") {
        return Err(format!("unknown action: {action}"));
    }
    step(&sink, &format!("{action} {unit}"));
    exec::run_privileged(&sink, &format!("systemctl {action} {}", shq(unit)))?;
    sink(Progress::Done { message: format!("{unit}: {action} done.") });
    Ok(())
}

/// The service log — the file the unit appends to, or the journal when the
/// file is not readable from this account.
pub fn logs(_cfg: &NativeConfig, tail: u32) -> String {
    let path = format!("{LOG_DIR}/sentient.log");
    if let Ok(text) = std::fs::read_to_string(&path) {
        let mut lines: Vec<&str> = text.lines().collect();
        // Just emptied by the rotation: the lines before are in the newest packed part.
        let older = if lines.len() < tail as usize { packed_logs().pop() } else { None }
            .and_then(|p| sys::output("gzip", &["-dc", &p.to_string_lossy()]))
            .filter(|(ok, _, _)| *ok)
            .map(|(_, out, _)| String::from_utf8_lossy(&out).into_owned())
            .unwrap_or_default();
        if !older.is_empty() {
            lines = older.lines().chain(lines).collect();
        }
        let start = lines.len().saturating_sub(tail as usize);
        return lines[start..].join("\n");
    }
    sys::output("journalctl", &["-u", APP_UNIT, "-n", &tail.to_string(), "--no-pager", "-o", "cat"])
        .filter(|(ok, _, _)| *ok)
        .map(|(_, out, _)| String::from_utf8_lossy(&out).into_owned())
        .unwrap_or_else(|| format!("no log yet at {path}"))
}

/// Replace the platform files from a new payload tar and restart, without
/// the safe update's copy and checks (native::safe_update is the update the
/// manager runs).
pub fn update(sink: ProgressFn, cfg: &NativeConfig, payload: &Path) -> Result<(), String> {
    let inst = shq(&cfg.install_dir.display().to_string());
    step(&sink, "Replacing the platform files");
    exec::run_privileged(&sink, &format!(
        "set -e\nsystemctl stop {APP_UNIT} || true\n\
         for d in bin ui data fonts; do rm -rf {inst}/$d; done\n\
         tar -xf {} -C {inst}\nchmod 755 {inst}/bin/*\n\
         systemctl start {APP_UNIT}\n",
        shq(&payload.display().to_string())
    ))?;
    sink(Progress::Done { message: "Update applied".into() });
    Ok(())
}

/// Remove the platform but KEEP the databases and their data.
pub fn uninstall(sink: ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    let inst = shq(&cfg.install_dir.display().to_string());
    step(&sink, "Stopping and removing the SENTIENT service");
    exec::run_privileged(&sink, &format!(
        "systemctl disable --now {APP_UNIT} >/dev/null 2>&1 || true\n\
         systemctl disable --now {LOG_UNIT}.timer >/dev/null 2>&1 || true\n\
         rm -f {UNIT_FILE} /etc/systemd/system/{LOG_UNIT}.service /etc/systemd/system/{LOG_UNIT}.timer\nsystemctl daemon-reload\n\
         for d in bin ui data fonts conf; do rm -rf {inst}/$d; done\n\
         rmdir {inst} 2>/dev/null || true\n\
         rm -rf /etc/sentient\n"
    ))?;
    sink(Progress::Done { message: "SENTIENT removed. The databases were left in place.".into() });
    Ok(())
}

/// Full teardown: the platform, its database and user, its state and logs.
/// The PostgreSQL/ClickHouse *packages* stay — they are the system's, and
/// may serve other software. Destructive.
pub fn cleanup(sink: ProgressFn, cfg: &NativeConfig) -> Result<(), String> {
    uninstall(sink.clone(), cfg)?;
    step(&sink, "Dropping the SENTIENT database and data");
    let state = shq(&cfg.state_dir.display().to_string());
    let mut script = format!(
        "runuser -u postgres -- psql -p {p} -qAt -c 'DROP DATABASE IF EXISTS {db};' 2>/dev/null || true\n\
         runuser -u postgres -- psql -p {p} -qAt -c 'DROP USER IF EXISTS {u};' 2>/dev/null || true\n",
        p = cfg.pg_port, db = cfg.db_name, u = cfg.db_user
    );
    if cfg.flavor.uses_clickhouse() {
        script.push_str(&format!(
            "clickhouse-client --port {} -n -q 'DROP DATABASE IF EXISTS {}; DROP USER IF EXISTS {};' 2>/dev/null || true\n",
            cfg.ch_native_port, cfg.ch_db, cfg.ch_user
        ));
    }
    script.push_str(&format!(
        "rm -rf {state} {LOG_DIR}\nuserdel {APP_USER} 2>/dev/null || true\n"
    ));
    exec::run_privileged(&sink, &script)?;
    sink(Progress::Done { message: "Everything removed. The PostgreSQL and ClickHouse packages were left installed.".into() });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stack::{ChTuning, Flavor, PgTuning, Tuning};

    fn cfg() -> NativeConfig {
        NativeConfig {
            install_dir: PathBuf::from("/opt/sentient"),
            pg_dir: PathBuf::new(),
            state_dir: PathBuf::from("/var/lib/sentient"),
            db_name: "sentient".into(), db_user: "sentient".into(), db_password: "pw".into(),
            pg_superuser_password: String::new(),
            http_port: 8080, mqtt_port: 1883, coap_port: 5683, pg_port: 5432,
            load_demo: false,
            source: ArtifactSource::Remote { base_url: String::new() },
            license_server_url: "https://license.invenia.in".into(),
            extra_env: Vec::new(),
            jwt_secret: "s".into(),
            flavor: Flavor::Clickhouse,
            tuning: Tuning::default(), pg: PgTuning::default(), ch: ChTuning::default(),
            ch_db: "sentient".into(), ch_user: "sentient".into(), ch_password: "pw".into(),
            ch_http_port: 8123, ch_native_port: 9000,
            old_pg: Default::default(),
        }
    }

    #[test]
    fn unit_requires_both_databases_for_hybrid() {
        let u = unit_body(&cfg());
        assert!(u.contains("Requires=postgresql.service clickhouse-server.service"));
        assert!(u.contains("ExecStart=/opt/sentient/bin/sentient-server"));
        let mut c = cfg();
        c.flavor = Flavor::Stock;
        assert!(unit_body(&c).contains("Requires=postgresql.service\n"));
    }

    /// [`ROTATE_SH`] on a real file, with a writer that holds it open the
    /// way systemd does: nothing is lost, and only so many parts are kept.
    #[test]
    fn the_log_is_packed_and_emptied_in_place() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("spm-rotate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (sh, path) = (dir.join("rotate.sh"), dir.join("sentient.log"));
        std::fs::write(&sh, ROTATE_SH).unwrap();
        let mut log = std::fs::OpenOptions::new().create(true).append(true).open(&path).unwrap();
        let rotate = || {
            let out = std::process::Command::new("sh").arg(&sh).arg(&path).env("SENTIENT_LOG_MAX_MB", "1").env("SENTIENT_LOG_KEEP", "3").output().unwrap();
            assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        };
        let unpack = |p: &Path| String::from_utf8(std::process::Command::new("gzip").arg("-dc").arg(p).output().unwrap().stdout).unwrap();

        log.write_all(b"small\n").unwrap();
        rotate();
        assert!(packed_logs_of(&path).is_empty(), "a small log stays as it is");
        for round in 0..5 {
            let part = format!("round {round}\n").repeat(150_000);
            log.write_all(part.as_bytes()).unwrap();
            rotate();
            assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
            let packed = packed_logs_of(&path);
            assert_eq!(packed.len(), (round + 1).min(3));
            assert!(unpack(packed.last().unwrap()).ends_with(&part), "the newest part is .1.gz");
        }
        assert!(unpack(&packed_logs_of(&path)[0]).starts_with("round 2"), "oldest first");
        log.write_all(b"after\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\n", "the writer goes on at the start");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn install_and_removal_carry_the_log_rotation() {
        let s = log_rotation_script();
        assert!(s.contains("ExecStart=/bin/sh /etc/sentient/rotate-log.sh\n"));
        assert!(s.contains("systemctl enable sentient-log-rotate.timer"));
        // The unit files' lines start in the first column.
        assert!(s.contains("\n[Service]\nType=oneshot\nUser=sentient\n"));
        assert!(s.contains("\n[Timer]\nOnCalendar=*:0/5\n"));
        let ok = std::process::Command::new("bash").args(["-n", "-c", &s]).status().unwrap();
        assert!(ok.success());
    }

    /// The systemctl lines of a stack script, in order.
    fn systemctl_lines(script: &str) -> Vec<String> {
        script
            .lines()
            .filter_map(|l| l.split("; ").find(|p| p.starts_with("systemctl ") || p.starts_with("then wait_")).map(|p| p.trim_start_matches("then ").to_string()))
            .collect()
    }

    #[test]
    fn stack_script_orders_the_units() {
        use crate::stack_order::plan;
        let c = cfg();
        let stop = stack_script(&plan("stop", true, None).unwrap(), &c);
        assert_eq!(
            systemctl_lines(&stop),
            ["systemctl stop sentient.service", "systemctl stop clickhouse-server.service", "systemctl stop postgresql.service"]
        );
        let start = stack_script(&plan("start", true, None).unwrap(), &c);
        assert_eq!(
            systemctl_lines(&start),
            [
                "systemctl start postgresql.service",
                "wait_pg 5432",
                "systemctl start clickhouse-server.service",
                "wait_port ClickHouse 8123 180",
                "systemctl start sentient.service"
            ]
        );
        // Shared PostgreSQL: not stopped, and the script says so.
        let kept = stack_script(&plan("stop", false, Some("PostgreSQL stays running: it also holds erp.".into())).unwrap(), &c);
        assert_eq!(systemctl_lines(&kept), ["systemctl stop sentient.service"]);
        assert!(kept.contains("echo '>> PostgreSQL stays running: it also holds erp.'"));
    }

    #[test]
    fn env_file_carries_port_and_hybrid_settings() {
        let e = env_file_body(&cfg());
        assert!(e.contains("SERVER__PORT='8080'"));
        assert!(e.contains("CLICKHOUSE_URL='http://127.0.0.1:8123'"));
        assert!(e.contains("TS_TYPE='clickhouse'"));
        assert!(e.contains("DB_POOL_PRIMARY_MAX='48'"));
        assert!(!e.contains("HTTP_PORT="));
    }
}

#[cfg(test)]
mod start_tests {
    use super::*;

    fn bash(script: &str) -> (i32, String) {
        let out = std::process::Command::new("bash").arg("-c").arg(script).output().expect("bash");
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned())
    }

    #[test]
    fn start_helpers_are_valid_shell() {
        let script = format!("set -e\n{WAIT_PG}DATA=/nonexistent\n{SAME_MAJOR}");
        let ok = std::process::Command::new("bash").arg("-n").arg("-c").arg(&script).status().unwrap();
        assert!(ok.success(), "bash -n failed:\n{script}");
        let fp = first_port(5433);
        assert!(fp.contains("port = 5433") && fp.contains("listen_addresses = 'localhost'"), "{fp}");
    }

    #[test]
    fn other_major_data_dir_stops_with_42() {
        let dir = std::env::temp_dir().join(format!("spm-pgv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("PG_VERSION"), "1\n").unwrap();
        // A fake `postgres --version` reporting 18.
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("postgres"), "#!/bin/sh\necho 'postgres (PostgreSQL) 18.7'\n").unwrap();
        std::process::Command::new("chmod").args(["+x", bin.join("postgres").to_str().unwrap()]).status().unwrap();
        let script = format!("PATH={}:$PATH\nDATA={}\n{SAME_MAJOR}echo same", bin.display(), dir.display());
        let (code, out) = bash(&script);
        assert_eq!(code, 42, "{out}");
        assert!(out.contains("PostgreSQL 1 database; PostgreSQL 18 is installed"), "{out}");
        std::fs::write(dir.join("PG_VERSION"), "18\n").unwrap();
        let (code, out) = bash(&script);
        assert_eq!((code, out.trim()), (0, "same"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn first_port_writes_the_auto_conf() {
        // The quoting: run the line with runuser replaced by a pass-through.
        let dir = std::env::temp_dir().join(format!("spm-pgp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let line = first_port(5433).replace("runuser -u postgres -- ", "");
        let (code, _) = bash(&format!("DATA={}\n{line}", dir.display()));
        assert_eq!(code, 0);
        let conf = std::fs::read_to_string(dir.join("postgresql.auto.conf")).unwrap();
        assert_eq!(conf, "port = 5433\nlisten_addresses = 'localhost'\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn exit_codes_say_why() {
        assert!(setup_error("bash exited with 42", 5432).contains("another PostgreSQL version"));
        let groups = "root:x:0:\nsentient-admin:x:961:sentient,mz\nwheel:x:998:mz\n";
        assert!(listed(groups, "sentient-admin", "mz"));
        assert!(listed(groups, "sentient-admin", "sentient"));
        assert!(!listed(groups, "sentient-admin", "ops"));
        assert!(!listed(groups, "docker", "mz"));
        let access = admin_group_script();
        assert!(access.contains("chown root:sentient-admin /etc/sentient && chmod 0750 /etc/sentient"));
        assert!(access.contains("chmod 0640"));
        assert!(access.contains("PKEXEC_UID"));
        assert!(setup_error("pkexec exited with 43", 5433).contains("5433"));
        assert!(setup_error("x exited with 41", 5432).contains("stopped while starting"));
        assert_eq!(setup_error("x exited with 1", 5432), "x exited with 1");
    }
}

/// The script that opens SENTIENT's ports (web and MQTT over TCP, CoAP over
/// UDP) in the firewall that is active: firewalld (permanent, reloaded) or
/// ufw; prints which, or nothing when neither runs.
pub fn firewall_script(tcp: &[u16], udp: &[u16]) -> String {
    let fw_ports: String = tcp.iter().map(|p| format!(" --add-port={p}/tcp")).chain(udp.iter().map(|p| format!(" --add-port={p}/udp"))).collect();
    let ufw: String = tcp.iter().map(|p| format!("ufw allow {p}/tcp >/dev/null && ")).chain(udp.iter().map(|p| format!("ufw allow {p}/udp >/dev/null && "))).collect();
    format!(
        "if command -v firewall-cmd >/dev/null && firewall-cmd --state >/dev/null 2>&1; then \
           firewall-cmd --permanent{fw_ports} >/dev/null && firewall-cmd --reload >/dev/null && echo firewalld; \
         elif command -v ufw >/dev/null && ufw status 2>/dev/null | grep -q '^Status: active'; then \
           {ufw}echo ufw; \
         fi"
    )
}

/// Open SENTIENT's ports in the active firewall (None: there is none).
pub fn open_firewall(cfg: &NativeConfig) -> Result<Option<String>, String> {
    let script = firewall_script(&[cfg.http_port, cfg.mqtt_port], &[cfg.coap_port]);
    match exec::privileged_output(&script) {
        Some((true, out, _)) => Ok(Some(out.trim().to_string()).filter(|w| !w.is_empty())),
        Some((false, _, err)) => Err(err.trim().to_string()),
        None => Err("could not run the firewall's command".into()),
    }
}

#[cfg(test)]
mod firewall_tests {
    /// firewalld and ufw get every port; nothing runs when neither is active.
    #[test]
    fn the_firewall_script_opens_every_port() {
        let s = super::firewall_script(&[8080, 1883], &[5683]);
        assert!(s.contains("firewall-cmd --permanent --add-port=8080/tcp --add-port=1883/tcp --add-port=5683/udp"), "{s}");
        assert!(s.contains("ufw allow 8080/tcp") && s.contains("ufw allow 1883/tcp") && s.contains("ufw allow 5683/udp"), "{s}");
        assert!(s.contains("firewall-cmd --state") && s.contains("Status: active"), "{s}");
    }
}
