// Copyright © 2016-2026 The SENTIENT Authors

//! Remote instances: SENTIENT on other computers, reached over SSH.
//!
//! The system's OpenSSH client does the connecting (ssh, sftp, ssh-keyscan:
//! part of Windows 10+ and every Linux): keys, agents, keep-alives. The
//! Platform Manager keeps its own `known_hosts`: the first connection shows
//! the server's key fingerprint, and after it is accepted a changed key is
//! refused. A key passphrase or sign-in password is kept in the system's
//! secret store (Windows: machine-sealed with DPAPI; Linux: the desktop
//! keyring through `secret-tool`, else only for this session) and reaches
//! ssh through SSH_ASKPASS, with this program as the helper (run with
//! SPM_ASKPASS_INSTANCE set, see main.rs).
//!
//! Work on the server is done by the Platform Manager itself, copied there:
//! a job is started detached from the connection (`systemd-run` on Linux),
//! writes its progress to a file, and is followed from here; a dropped
//! connection does not stop it, and reconnecting picks up where it is.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sentient_installer_core::progress::{Progress, ProgressFn};

pub mod conn;
pub mod install;
pub mod delta;
pub mod reuse;
pub mod serve;
pub mod signin;
#[cfg(feature = "gui")]
pub mod status_cache;
pub mod winshell;

/// What the agent jobs mean (`--job …`, crate::headless), as one number:
/// raised whenever a job is added, removed or answers differently, so a
/// Platform Manager installed on a server is used as the agent only when it
/// speaks the same jobs (crate::remote::reuse). A build too old to report it
/// (no `--job agent-info`) counts as 0.
pub const PROTOCOL: u32 = 3;

/// The colours offered for a remote instance (this computer is SENTIENT teal).
pub const PALETTE: [&str; 6] = ["#6b4fa0", "#b4541a", "#4d7c2a", "#a23b5c", "#8a6d1f", "#c2410c"];
/// This computer's colour.
pub const LOCAL_COLOR: &str = "#187074";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Os {
    #[default]
    Linux,
    Windows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Auth {
    /// A key file (with or without a passphrase).
    #[default]
    Key,
    Password,
}

/// What the first connection found on the server.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Detected {
    pub os: Os,
    /// "Ubuntu 24.04 LTS", "Windows Server 2022".
    pub os_name: String,
    /// `/etc/os-release` ID: ubuntu, debian, rhel, … (empty on Windows).
    pub distro: String,
    /// x86_64, aarch64.
    pub arch: String,
    /// "Docker", "systemd services", "Windows services", "" (none found).
    pub install: String,
    /// Linux: the C library (`ldd --version`), what a native SENTIENT
    /// needs a new enough glibc of (sentient_installer_core::glibc).
    #[serde(default)]
    pub libc: sentient_installer_core::glibc::Libc,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Instance {
    pub id: String,
    pub name: String,
    pub color: String,
    #[serde(default)]
    pub os: Os,
    pub host: String,
    #[serde(default = "ssh_port")]
    pub port: u16,
    pub user: String,
    #[serde(default)]
    pub auth: Auth,
    #[serde(default)]
    pub key_file: Option<PathBuf>,
    /// The key file has a passphrase (kept in the secret store).
    #[serde(default)]
    pub key_has_passphrase: bool,
    /// The accepted host key, `SHA256:…`.
    #[serde(default)]
    pub host_key: Option<String>,
    #[serde(default)]
    pub detected: Option<Detected>,
}

fn ssh_port() -> u16 {
    22
}

impl Instance {
    pub fn address(&self) -> String {
        if self.port == 22 { format!("{}@{}", self.user, self.host) } else { format!("{}@{}:{}", self.user, self.host, self.port) }
    }
}

fn store_path() -> PathBuf {
    crate::updates::prefs_dir().join("instances.json")
}

pub fn known_hosts() -> PathBuf {
    crate::updates::prefs_dir().join("known_hosts")
}

pub fn load() -> Vec<Instance> {
    std::fs::read_to_string(store_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn save(list: &[Instance]) -> Result<(), String> {
    let path = store_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(list).map_err(|e| e.to_string())?).map_err(|e| format!("write {}: {e}", path.display()))
}

pub fn new_id() -> String {
    format!("{:x}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default())
}

/// Text on a background of `hex`: white on dark colours, dark on light ones.
pub fn text_on(hex: &str) -> u32 {
    let v = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0x187074);
    let (r, g, b) = (((v >> 16) & 0xff) as f64, ((v >> 8) & 0xff) as f64, (v & 0xff) as f64);
    let lin = |c: f64| {
        let c = c / 255.0;
        if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    let l = 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
    if l > 0.45 { 0x1f2328 } else { 0xffffff }
}

pub fn parse_hex(hex: &str) -> Option<u32> {
    let h = hex.trim().trim_start_matches('#');
    (h.len() == 6).then(|| u32::from_str_radix(h, 16).ok()).flatten()
}

// ---------------------------------------------------------------------------
// The secret (key passphrase or password)
// ---------------------------------------------------------------------------

static SESSION: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// Keep an instance's passphrase or password.
pub fn set_secret(id: &str, value: &str) {
    // A new sudo password: the connection is made again with it.
    if let Some(inst) = id.strip_suffix("-sudo") {
        conn::close(inst);
    }
    signin::changed(id);
    #[cfg(windows)]
    {
        let _ = crate::secrets::save_named(&format!("instance-{id}"), value);
    }
    #[cfg(not(windows))]
    {
        let stored = sentient_installer_core::host::host_command("secret-tool")
            .args(["store", "--label", "SENTIENT Platform Manager instance", "service", "sentient-platform-manager", "instance", id])
            .stdin(Stdio::piped())
            .spawn()
            .and_then(|mut c| {
                use std::io::Write as _;
                if let Some(mut s) = c.stdin.take() {
                    let _ = s.write_all(value.as_bytes());
                }
                c.wait()
            })
            .is_ok_and(|s| s.success());
        if !stored {
            // No keyring: only for this session.
            SESSION.lock().map(|mut g| g.get_or_insert_with(HashMap::new).insert(id.to_string(), value.to_string())).ok();
        }
    }
}

pub fn secret(id: &str) -> Option<String> {
    if let Some(v) = SESSION.lock().ok().and_then(|g| g.as_ref().and_then(|m| m.get(id).cloned())) {
        return Some(v);
    }
    #[cfg(windows)]
    return crate::secrets::get_named(&format!("instance-{id}"));
    #[cfg(not(windows))]
    {
        let out = sentient_installer_core::host::host_command("secret-tool").args(["lookup", "service", "sentient-platform-manager", "instance", id]).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).to_string()).filter(|s| !s.is_empty())
    }
}

pub fn forget_secret(id: &str) {
    // The server is removed: its connection goes.
    conn::close(id);
    signin::allow(id);
    winshell::forget(id);
    forget_one(&sudo_key(id));
    forget_one(id);
    // The instance's SENTIENT sign-in (Licence) goes with it.
    crate::licence::forget_stored(id);
}

/// Forget one kept secret by its name.
pub fn forget_named(name: &str) {
    forget_one(name);
}

pub fn forget_one(id: &str) {
    SESSION.lock().map(|mut g| g.get_or_insert_with(HashMap::new).remove(id)).ok();
    #[cfg(windows)]
    crate::secrets::forget_named(&format!("instance-{id}"));
    #[cfg(not(windows))]
    {
        let _ = sentient_installer_core::host::host_command("secret-tool").args(["clear", "service", "sentient-platform-manager", "instance", id]).status();
    }
}

/// ssh asks for the passphrase or password of the
/// instance named in SPM_ASKPASS_INSTANCE. Prints it, or fails.
pub fn askpass() -> i32 {
    let Ok(id) = std::env::var("SPM_ASKPASS_INSTANCE") else { return 1 };
    // A one-off value the caller handed down (first connection, not yet saved).
    if let Ok(v) = std::env::var("SPM_ASKPASS_VALUE") {
        println!("{v}");
        return 0;
    }
    match secret(&id) {
        Some(v) => {
            println!("{v}");
            0
        }
        None => 1,
    }
}

// ---------------------------------------------------------------------------
// ssh
// ---------------------------------------------------------------------------

/// An ssh command for `inst` running `remote` there. `once` is a secret to
/// use instead of the stored one (before it is saved).
pub fn ssh(inst: &Instance, remote: &str, once: Option<&str>) -> Command {
    ssh_with(inst, &[], remote, once)
}

/// [`ssh`] with options before the host (`-s` for a subsystem).
fn ssh_with(inst: &Instance, before_host: &[&str], remote: &str, once: Option<&str>) -> Command {
    let sign_in = if once.is_some() { signin::options_now(inst, true) } else { signin::options_checked(inst) };
    ssh_command(inst, &sign_in, before_host, remote, once)
}

fn ssh_command(inst: &Instance, sign_in: &[String], before_host: &[&str], remote: &str, once: Option<&str>) -> Command {
    let mut c = Command::new("ssh");
    c.args(ssh_args(inst, sign_in, before_host, remote));
    for (k, v) in askpass_vars(inst, once) {
        c.env(k, v);
    }
    c.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c
}

/// ssh's arguments (after the program name) for `inst` running `remote`:
/// the Platform Manager's own known_hosts, the key or password sign-in.
/// Never a secret: those reach ssh through [`askpass_vars`].
/// `sign_in`: crate::remote::signin's options.
fn ssh_args(inst: &Instance, sign_in: &[String], before_host: &[&str], remote: &str) -> Vec<String> {
    let mut a: Vec<String> = before_host.iter().map(|s| s.to_string()).collect();
    a.extend_from_slice(sign_in);
    a.extend(["-p".to_string(), inst.port.to_string()]);
    a.extend(["-o".to_string(), format!("UserKnownHostsFile={}", known_hosts().display())]);
    for o in ["StrictHostKeyChecking=yes", "ServerAliveInterval=15", "ServerAliveCountMax=4", "ConnectTimeout=12"] {
        a.extend(["-o".to_string(), o.to_string()]);
    }
    if let (Auth::Key, Some(k)) = (inst.auth, &inst.key_file) {
        a.extend(["-i".to_string(), k.display().to_string(), "-o".to_string(), "IdentitiesOnly=yes".to_string()]);
    }
    a.push(format!("{}@{}", inst.user, inst.host));
    a.push(remote.to_string());
    a
}

/// An interactive session on `inst` for the built-in terminal
/// (crate::terminal): ssh's full command line (program first) and the
/// variables to set for it. `-tt` asks the server for a terminal (ssh runs
/// in the terminal's own pseudo terminal, so its size reaches the server);
/// LogLevel=ERROR keeps ssh's own notices out of the session. The sign-in
/// is the connection's: the key, or the kept password through the askpass
/// helper (a variable, never an argument).
pub fn terminal_command(inst: &Instance, remote: &str) -> (Vec<String>, Vec<(String, std::ffi::OsString)>) {
    let mut argv = vec!["ssh".to_string()];
    argv.extend(ssh_args(inst, &signin::options_now(inst, false), &["-tt", "-o", "LogLevel=ERROR"], remote));
    let mut env = askpass_vars(inst, None);
    env.push(("TERM".into(), "xterm-256color".into()));
    env.push(("COLORTERM".into(), "truecolor".into()));
    (argv, env)
}

/// The variables that let ssh ask this program for the key's passphrase or
/// the password (SSH_ASKPASS, see main.rs). `once`: a value to use instead
/// of the stored one (before it is saved).
fn askpass_vars(inst: &Instance, once: Option<&str>) -> Vec<(String, std::ffi::OsString)> {
    let mut v: Vec<(String, std::ffi::OsString)> = Vec::new();
    // Tests have no `--askpass` entry: a stand-in helper.
    #[cfg(test)]
    let helper = std::env::var_os("SPM_TEST_ASKPASS").map(PathBuf::from).ok_or(());
    #[cfg(not(test))]
    let helper = std::env::current_exe();
    if let Ok(me) = helper {
        v.push(("SSH_ASKPASS".into(), me.into_os_string()));
        v.push(("SSH_ASKPASS_REQUIRE".into(), "force".into()));
        v.push(("SPM_ASKPASS_INSTANCE".into(), inst.id.clone().into()));
        if std::env::var_os("DISPLAY").is_none() {
            v.push(("DISPLAY".into(), ":0".into()));
        }
        // A value kept only in this process (no keyring) reaches the helper
        // the same way as a one-off one.
        let session = || SESSION.lock().ok().and_then(|g| g.as_ref().and_then(|m| m.get(&inst.id).cloned()));
        if let Some(val) = once.map(str::to_string).or_else(session) {
            v.push(("SPM_ASKPASS_VALUE".into(), val.into()));
        }
    }
    v
}

/// Run a command on the server and return what it printed.
pub fn run(inst: &Instance, remote: &str, once: Option<&str>) -> Result<String, String> {
    if once.is_none() && signin::refused(inst) {
        return Err(signin::refused_text());
    }
    // Over the server's open connection (crate::remote::conn), as the
    // account, the way its own ssh call ran it.
    // (Not before the first connection found what the server is.)
    if once.is_none() && inst.detected.is_some() && !is_windows(inst) {
        match conn::call(inst, serve::Work::Sh { cmd: remote.to_string(), root: false }, None) {
            Ok((_, r)) => return run_answer(r.code == Some(0), r.out, &r.err),
            Err(conn::Fail::Err(e)) => return Err(e),
            Err(conn::Fail::PerCall) => {}
        }
    }
    let mut out = ssh(inst, remote, once).output().map_err(|e| t!("start ssh: {error}", error = e))?;
    // A server that takes passwords as keyboard-interactive only: none was
    // sent yet.
    if once.is_some() && signin::is_denied(out.status.code(), &String::from_utf8_lossy(&out.stderr)) && signin::learn(inst, &String::from_utf8_lossy(&out.stderr)) {
        out = ssh(inst, remote, once).output().map_err(|e| t!("start ssh: {error}", error = e))?;
    }
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if out.status.success() {
        return Ok(stdout);
    }
    let err = clean_stderr(&String::from_utf8_lossy(&out.stderr));
    if once.is_none() {
        signin::ended(&inst.id, out.status.code(), &err);
        if signin::refused(inst) {
            return Err(signin::refused_text());
        }
    }
    if once.is_none() && err.to_lowercase().contains("permission denied") && (inst.key_has_passphrase || inst.auth == Auth::Password) && secret(&inst.id).is_none() {
        return Err(FORGOTTEN.into());
    }
    Err(explain(&err).unwrap_or_else(|| if err.is_empty() { stdout.trim().to_string() } else { err }))
}

/// A command's answer as [`run`] gives it: its output, or its error output
/// in plain words (or its output, when it wrote no error).
fn run_answer(ok: bool, stdout: String, stderr: &str) -> Result<String, String> {
    if ok {
        return Ok(stdout);
    }
    let err = clean_stderr(stderr);
    Err(explain(&err).unwrap_or_else(|| if err.is_empty() { stdout.trim().to_string() } else { err }))
}

/// ssh's and PowerShell's error output with the noise taken out: OpenSSH's
/// "** WARNING: connection is not using a post-quantum key exchange" lines,
/// and PowerShell's CLIXML error records (`#< CLIXML <Objs …>`) decoded to
/// their plain message lines (progress records dropped).
pub(crate) fn clean_stderr(err: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in err.lines() {
        let t = line.trim();
        if t.starts_with("** ") && (t.contains("post-quantum") || t.contains("store now, decrypt later") || t.contains("may need to be upgraded") || t.contains("openssh.com/pq")) {
            continue;
        }
        if t == "#< CLIXML" {
            continue;
        }
        if t.starts_with("<Objs ") || t.contains("<S S=\"Error\">") {
            out.extend(clixml_lines(t));
            continue;
        }
        if !t.is_empty() {
            out.push(t.to_string());
        }
    }
    out.join("\n")
}

/// The `<S S="Error">…</S>` strings of a CLIXML record, unescaped
/// (`_x000D__x000A_` line breaks, XML entities), as lines.
fn clixml_lines(xml: &str) -> Vec<String> {
    let mut text = String::new();
    for part in xml.split("<S S=\"Error\">").skip(1) {
        if let Some(s) = part.split("</S>").next() {
            text.push_str(s);
        }
    }
    let text = text
        .replace("_x000D__x000A_", "\n")
        .replace("_x000A_", "\n")
        .replace("_x000D_", "")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()
}

/// The passphrase or password was kept only until the Platform Manager closed.
pub const FORGOTTEN: &str = "The passphrase or password is not kept on this computer (no keyring). Enter it again with Edit.";

/// ssh's messages in plain words.
pub(crate) fn explain(err: &str) -> Option<String> {
    let e = err.to_lowercase();
    Some(if e.contains("remote host identification has changed") || e.contains("host key verification failed") {
        t!("The server's key is not the one accepted before. The connection was refused: if the server was reinstalled, remove and add the instance again; otherwise someone may be in between.").into()
    } else if e.contains("permission denied") {
        t!("The server refused the sign-in (user, key or password).").into()
    } else if ["client_loop", "broken pipe", "connection reset", "closed by remote host", "timeout, server", "kex_exchange_identification"].iter().any(|w| e.contains(w)) {
        t!("The connection to the server keeps dropping: the network or VPN between here and the server is losing packets. Check it, then try again.").into()
    } else if e.contains("connection timed out") || e.contains("operation timed out") {
        t!("The server did not answer (address, port or firewall).").into()
    } else if e.contains("connection refused") {
        t!("The server refused the connection: no SSH service on that port.").into()
    } else if e.contains("could not resolve") || e.contains("name or service not known") {
        t!("That address is not known on this network.").into()
    } else {
        return None;
    })
}

/// The server's host keys and their fingerprint, before trusting it.
pub fn scan(host: &str, port: u16) -> Result<(String, String), String> {
    let out = Command::new("ssh-keyscan").args(["-p", &port.to_string(), "-T", "8", "-t", "ed25519,ecdsa,rsa", host]).output().map_err(|e| missing_ssh("ssh-keyscan", e))?;
    let keys: String = String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()).map(|l| format!("{l}\n")).collect();
    if keys.is_empty() {
        return Err(t!("{host}:{port} did not answer as an SSH server.", host = host, port = port));
    }
    // The fingerprint of the strongest key it offers (ed25519, then ECDSA,
    // then RSA; ssh-keyscan's order is not that: the rc6 build 5 VM showed
    // the ECDSA one while the hint named the ed25519 file).
    let line = shown_key(&keys).unwrap_or("");
    let mut kg = Command::new("ssh-keygen").args(["-lf", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().map_err(|e| missing_ssh("ssh-keygen", e))?;
    if let Some(mut s) = kg.stdin.take() {
        use std::io::Write as _;
        let _ = s.write_all(line.as_bytes());
    }
    let fp = String::from_utf8_lossy(&kg.wait_with_output().map_err(|e| e.to_string())?.stdout)
        .split_whitespace()
        .find(|w| w.starts_with("SHA256:"))
        .unwrap_or("")
        .to_string();
    Ok((keys, fp))
}

/// The key line whose fingerprint the trust step shows: ed25519, then
/// ECDSA, then RSA.
pub fn shown_key(keys: &str) -> Option<&str> {
    let of = |t: &str| keys.lines().find(|l| l.split_whitespace().nth(1).is_some_and(|k| k.starts_with(t)));
    of("ssh-ed25519").or_else(|| of("ecdsa-")).or_else(|| of("ssh-rsa")).or_else(|| keys.lines().next())
}

/// The host key file on the server that holds [`shown_key`]'s key:
/// `ssh_host_ed25519_key.pub`, `…_ecdsa_…`, `…_rsa_…`.
pub fn host_key_file(keys: &str) -> &'static str {
    match shown_key(keys).and_then(|l| l.split_whitespace().nth(1)) {
        Some(k) if k.starts_with("ecdsa-") => "ssh_host_ecdsa_key.pub",
        Some(k) if k.starts_with("ssh-rsa") => "ssh_host_rsa_key.pub",
        _ => "ssh_host_ed25519_key.pub",
    }
}

/// A failed start of an OpenSSH program: says so when it is not installed
/// (a minimal Arch had no ssh-keyscan: "No such file or directory").
fn missing_ssh(program: &str, e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound {
        t!("OpenSSH is not installed on this computer ({program} was not found). Install the openssh package (openssh-client on Debian and Ubuntu) and try again.", program = program)
    } else {
        format!("{program}: {e}")
    }
}

/// Trust these host keys from now on.
pub fn trust(keys: &str) -> Result<(), String> {
    let path = known_hosts();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path).map_err(|e| e.to_string())?;
    f.write_all(keys.as_bytes()).map_err(|e| e.to_string())
}

/// Forget a server's keys (the instance is removed).
pub fn untrust(host: &str, port: u16) {
    let pattern = host_pattern(host, port);
    let _ = Command::new("ssh-keygen").args(["-R", &pattern, "-f", &known_hosts().display().to_string()]).output();
}

/// [`detect`]'s Linux answer read: uname, os-release's ID and
/// PRETTY_NAME, the install found, then `ldd --version` (None: not Linux).
fn parse_unix_detect(out: &str) -> Option<Detected> {
    let mut lines = out.lines();
    let uname = lines.next().unwrap_or("");
    if !uname.starts_with("Linux") {
        return None;
    }
    let arch = uname.split_whitespace().nth(1).unwrap_or("").to_string();
    let (id, pretty) = lines.next().unwrap_or("|").split_once('|').unwrap_or(("", ""));
    let install = match lines.next().unwrap_or("") {
        "systemd" => "systemd services",
        "docker" => "Docker",
        _ => "",
    };
    // What is left is `ldd --version` (musl's from its standard error).
    let libc = sentient_installer_core::glibc::parse_ldd(&lines.collect::<Vec<_>>().join("\n"));
    Some(Detected { os: Os::Linux, os_name: if pretty.is_empty() { "Linux".into() } else { pretty.into() }, distro: id.into(), arch, install: install.into(), libc })
}

/// Find out the server's system, processor and SENTIENT install.
pub fn detect(inst: &Instance, once: Option<&str>) -> Result<Detected, String> {
    let unix = run(
        inst,
        "uname -sm; . /etc/os-release 2>/dev/null; echo \"$ID|$PRETTY_NAME\"; \
         if systemctl is-enabled sentient >/dev/null 2>&1; then echo systemd; \
         elif docker ps -a --format '{{.Names}}' 2>/dev/null | grep -qx sentient; then echo docker; else echo none; fi; \
         echo; ldd --version 2>&1 | head -n 3",
        once,
    );
    // A refused sign-in is not tried a second time.
    if let Err(e) = &unix {
        if signin::is_refused_text(e) || Some(e) == explain("permission denied (").as_ref() {
            return Err(e.clone());
        }
    }
    if let Some(d) = unix.ok().as_deref().and_then(parse_unix_detect) {
        return Ok(d);
    }
    // Windows: OpenSSH Server runs cmd or PowerShell (its DefaultShell);
    // an encoded command reads the same in both (crate::remote::winshell).
    let out = run(inst, &winshell::encoded("(Get-CimInstance Win32_OperatingSystem).Caption; $env:PROCESSOR_ARCHITECTURE; if (Get-Service SentientServer -ErrorAction SilentlyContinue) {'services'} else {'none'}"), once)?;
    let mut l = out.lines().map(str::trim);
    let name = l.next().unwrap_or("Windows").to_string();
    let arch = match l.next().unwrap_or("") {
        "AMD64" => "x86_64".to_string(),
        "ARM64" => "aarch64".to_string(),
        a => a.to_string(),
    };
    let install = if l.next() == Some("services") { "Windows services" } else { "" };
    Ok(Detected { os: Os::Windows, os_name: name, distro: String::new(), arch, install: install.into(), libc: Default::default() })
}

// ---------------------------------------------------------------------------
// The Platform Manager on the server, and its jobs
// ---------------------------------------------------------------------------

/// Where the Platform Manager lives on a Linux server.
pub const REMOTE_SPM: &str = "/opt/sentient-platform-manager/sentient-platform-manager";
const REMOTE_JOBS: &str = "/var/lib/sentient-platform-manager/jobs";
/// For an account without sudo, the agent lives in its home instead and its
/// jobs run as that account (jobs that need root say so). Shell text: `$HOME`
/// is expanded on the server.
const USER_DIR: &str = "$HOME/.local/share/sentient-platform-manager";
const USER_SPM: &str = "$HOME/.local/share/sentient-platform-manager/sentient-platform-manager";
const USER_JOBS: &str = "$HOME/.local/share/sentient-platform-manager/jobs";
/// Printed (stderr) by the shell when it ran the per-user agent.
const USER_MARK: &str = "@@SPM_USER_AGENT";

/// What the account can do as administrator on the server.
#[derive(Debug, Clone, PartialEq)]
enum Admin {
    /// root, or sudo works (no password, or the one kept).
    Yes,
    /// sudo asks for a password and none is kept (or the kept one is wrong).
    NeedsPassword(String),
    /// No sudo for this account at all.
    No,
}

/// Whether sudo on the server wants a password nobody kept yet (one
/// connection; blocking).
pub fn sudo_needs_password(inst: &Instance) -> bool {
    matches!(probe_admin(inst), Admin::NeedsPassword(_))
}

/// The Files page's SFTP session (crate::sftp): `ssh -s sftp` with the
/// instance's sign-in, or, as administrator, the server's sftp-server
/// through sudo (its password, when one is kept, goes first on standard
/// input). Pipes set; spawn it and hand it to `Sftp::start`.
pub fn sftp_command(inst: &Instance, admin: bool) -> (Command, Option<String>) {
    let (mut c, pw) = if admin && inst.user != "root" {
        let pw = sudo_password(inst);
        let script = format!(
            "for p in /usr/lib/openssh/sftp-server /usr/libexec/openssh/sftp-server /usr/lib/ssh/sftp-server /usr/libexec/sftp-server /usr/lib/sftp-server; do if [ -x \"$p\" ]; then exec {}\"$p\"; fi; done; echo 'The server has no sftp-server program.' >&2; exit 127",
            sudo(inst, pw.is_some())
        );
        (ssh_with(inst, &[], &script, None), pw)
    } else {
        (ssh_with(inst, &["-s"], "sftp", None), None)
    };
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    (c, pw)
}

/// An ssh command that runs a shell script on a Linux server, as the
/// account or (`admin`) through sudo; its password, when one is kept, goes
/// first on standard input.
pub fn shell_command(inst: &Instance, script: &str, admin: bool) -> (Command, Option<String>) {
    let sh = format!("sh -c '{}'", script.replace('\'', "'\\''"));
    if admin && inst.user != "root" {
        let pw = sudo_password(inst);
        (ssh(inst, &format!("{}{sh}", sudo(inst, pw.is_some())), None), pw)
    } else {
        (ssh(inst, &sh, None), None)
    }
}

/// An ssh command that runs a PowerShell script on a Windows server.
pub fn powershell_command(inst: &Instance, script: &str) -> Command {
    ssh(inst, &winshell::encoded(script), None)
}

/// A Windows server's SFTP path (`/C:/Users/x`) as Windows names it
/// (`C:/Users/x`): Remove-Item took the leading `/` for a drive "/C" and
/// deleting failed (rc6 build 5 VM). Other paths stay as they are.
pub fn windows_path(p: &str) -> String {
    let b = p.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        p[1..].to_string()
    } else {
        p.to_string()
    }
}

/// Delete a file or a whole folder tree on the server in one command
/// (Files, after its confirm): `rm -rf` on Linux, as administrator with
/// `admin`; Remove-Item on Windows. Refuses the root and empty paths.
pub fn remove_tree(inst: &Instance, path: &str, admin: bool) -> Result<(), String> {
    let p = path.trim();
    if p.is_empty() || p == "/" || p.trim_end_matches(['/', '\\']).is_empty() || (p.len() <= 3 && p.ends_with(":\\")) {
        return Err(format!("{path} cannot be deleted from here."));
    }
    if is_windows(inst) {
        let w = windows_path(p);
        if w.trim_end_matches(['/', '\\']).len() <= 2 {
            return Err(format!("{path} cannot be deleted from here."));
        }
        return win::ps(inst, &format!("Remove-Item -LiteralPath '{}' -Recurse -Force -ErrorAction Stop", w.replace('\'', "''"))).map(|_| ());
    }
    let cmd = format!("rm -rf -- '{}'", p.replace('\'', "'\\''"));
    if admin && inst.user != "root" { sudo_run(inst, &cmd, None) } else { run(inst, &cmd, None) }.map(|_| ())
}

/// Find out with one connection whether sudo works for the account.
fn probe_admin(inst: &Instance) -> Admin {
    if inst.user == "root" {
        return Admin::Yes;
    }
    let pw = sudo_password(inst);
    let script = format!(
        "if [ \"$(id -u)\" = 0 ]; then echo ADMIN_OK; elif ! command -v sudo >/dev/null 2>&1; then echo NO_SUDO; else echo \"GROUPS $(id -nG)\"; {}true && echo ADMIN_OK; fi",
        sudo(inst, pw.is_some())
    );
    let mut c = ssh(inst, &script, None);
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let Ok(mut child) = c.spawn() else { return Admin::NeedsPassword("ssh did not start".into()) };
    if let Some(mut s) = child.stdin.take() {
        use std::io::Write as _;
        if let Some(pw) = &pw {
            let _ = writeln!(s, "{pw}");
        }
    }
    let Ok(out) = child.wait_with_output() else { return Admin::NeedsPassword("no answer".into()) };
    classify_admin(&String::from_utf8_lossy(&out.stdout), &String::from_utf8_lossy(&out.stderr), pw.is_some())
}

fn classify_admin(stdout: &str, stderr: &str, had_password: bool) -> Admin {
    if stdout.contains("ADMIN_OK") {
        return Admin::Yes;
    }
    if stdout.contains("NO_SUDO") || ["not in the sudoers", "may not run sudo", "is not allowed to execute"].iter().any(|w| stderr.contains(w)) {
        return Admin::No;
    }
    // Not in sudo, wheel or admin and sudo wants a password: most likely an
    // account without sudo; asked anyway when it is in one of them.
    let groups = stdout.lines().find_map(|l| l.strip_prefix("GROUPS ")).unwrap_or("");
    let admin_group = groups.split_whitespace().any(|g| ["sudo", "wheel", "admin"].contains(&g));
    if !had_password && !admin_group {
        return Admin::No;
    }
    Admin::NeedsPassword(stderr.trim().to_string())
}

/// Shell text that runs the agent with `args`: the system one as
/// administrator when it is there, else the per-user one as the account.
fn agent_cmd(inst: &Instance, args: &str, password: bool) -> String {
    let own = reuse::LINUX_OWN;
    let quoted = |path: &str| format!("{path} {args}").replace('\'', "'\\''");
    format!(
        "if [ -x {own} ]; then {s}sh -c '{}'; elif [ -x {REMOTE_SPM} ]; then {s}sh -c '{}'; elif [ -x \"{USER_SPM}\" ]; then echo {USER_MARK} >&2; \"{USER_SPM}\" {args}; else echo 'The server agent is not set up on this server.' >&2; exit 3; fi",
        quoted(own),
        quoted(REMOTE_SPM),
        s = sudo(inst, password),
    )
}

/// Shell text that sets `$A` to the system agent: this Platform Manager's
/// own beside an installed one, else the one at REMOTE_SPM.
fn pick_system_agent() -> String {
    format!("A={REMOTE_SPM}; [ -x {own} ] && A={own};", own = reuse::LINUX_OWN)
}

/// Which program does an instance's jobs.
#[derive(Debug, Clone, PartialEq)]
enum Agent {
    /// This Platform Manager's agent, set up earlier (or none yet: deploy).
    Own,
    /// A Platform Manager installed there, used as it is.
    Installed(String),
}

/// Look on the server for the agent: this Platform Manager's own, or an
/// installed Platform Manager that can do the jobs. Err: [`NOT_SET_UP`], an
/// installed one that cannot be used as it is ([`reuse::offer_message`]),
/// or why the server does not answer.
fn resolve(inst: &Instance) -> Result<Agent, String> {
    #[cfg(debug_assertions)]
    if let Ok(kind) = std::env::var("SPM_DEBUG_REMOTE_INSTALLED") {
        let ours = reuse::AgentInfo::this();
        let theirs = match kind.as_str() {
            "same" => ours.clone(),
            "newer" => reuse::AgentInfo { version: "0.9.0".into(), commit: "1234567".into(), protocol: PROTOCOL + 1, window: true, delta: false, cancel: false },
            "old" => reuse::AgentInfo::default(),
            _ => reuse::AgentInfo { version: "0.8.0-rc11".into(), commit: "1234567".into(), protocol: PROTOCOL, window: true, delta: false, cancel: false },
        };
        let path = if is_windows(inst) { r"C:\Program Files\SENTIENT Platform Manager\SENTIENT Platform Manager.exe".to_string() } else { REMOTE_SPM.to_string() };
        reuse::remember(&inst.id, Some(reuse::Installed { path: path.clone(), info: theirs.clone() }));
        return if reuse::usable(&inst.id, &theirs) { Ok(Agent::Installed(path)) } else { Err(reuse::offer_message(&theirs, &ours)) };
    }
    let probe = if is_windows(inst) {
        win::probe(inst)?
    } else {
        let out = run(
            inst,
            &format!(
                "if [ -x {own} ]; then echo @@OWN; elif [ -x {REMOTE_SPM} ]; then echo '@@INSTALLED {REMOTE_SPM}'; {REMOTE_SPM} --job agent-info 2>&1 || true; \
                 elif [ -x \"{USER_SPM}\" ]; then echo @@OWN; else echo @@NONE; fi",
                own = reuse::LINUX_OWN
            ),
            None,
        )?;
        match reuse::parse_probe(&out) {
            // A bare agent at REMOTE_SPM (or one too old to say what it is)
            // is this Platform Manager's own, from an earlier Set up.
            reuse::Probe::Installed(i) if !i.info.window => reuse::Probe::Own,
            p => p,
        }
    };
    let agent = match probe {
        reuse::Probe::Own => {
            reuse::remember(&inst.id, None);
            Ok(Agent::Own)
        }
        reuse::Probe::None => {
            reuse::remember(&inst.id, None);
            Err(NOT_SET_UP.to_string())
        }
        reuse::Probe::Installed(i) => {
            reuse::remember(&inst.id, Some(i.clone()));
            if reuse::usable(&inst.id, &i.info) { Ok(Agent::Installed(i.path)) } else { Err(reuse::offer_message(&i.info, &reuse::AgentInfo::this())) }
        }
    };
    if let Ok(a) = &agent {
        win::set_exe(&inst.id, a);
    }
    agent
}

/// "Use it anyway": the installed Platform Manager found on the server does
/// the jobs from now on (for its version and build).
pub fn use_installed(inst: &Instance) -> Result<(), String> {
    let found = reuse::found(&inst.id).ok_or(t!("No installed Platform Manager was found on this server. Check again."))?;
    reuse::accept(&inst.id, &found.info)
}

/// The account has no sudo: the next Set up puts the agent in its home.
pub fn choose_user_install(inst: &Instance) -> Result<(), String> {
    run(inst, &format!("mkdir -p \"{USER_DIR}\""), None).map(|_| ())
}

/// Put the agent in the account's home (no sudo there).
fn deploy_user(inst: &Instance, staging: &str, sink: &ProgressFn) -> Result<(), String> {
    sink(Progress::Log { line: format!("{} has no administrator rights on the server: the agent goes in its home folder, and jobs that need root will say so.", inst.user) });
    run(inst, &format!("mkdir -p \"{USER_JOBS}\" && install -m 0755 {staging} \"{USER_SPM}\""), None)
        .map_err(|e| failed(t!("The agent could not be put in the account's home folder. The agent there is unchanged."), &e))?;
    conn::close(&inst.id);
    Ok(())
}

/// `sudo` that reads its password from standard input when the instance
/// signs in with one (else the account needs passwordless sudo, or root).
fn sudo(inst: &Instance, password: bool) -> &'static str {
    if inst.user == "root" { "" } else if password { "sudo -S -p '' " } else { "sudo -n " }
}

/// The password `sudo` asks for: the sign-in password, or, for a key
/// sign-in, the administrator password kept for the instance (if any).
fn sudo_password(inst: &Instance) -> Option<String> {
    if inst.user == "root" {
        return None;
    }
    match inst.auth {
        // One entered for sudo itself (it can differ from the sign-in one).
        Auth::Password => secret(&sudo_key(&inst.id)).or_else(|| secret(&inst.id)),
        Auth::Key => secret(&sudo_key(&inst.id)),
    }
}

/// Where an instance's sudo password is kept.
pub fn sudo_key(id: &str) -> String {
    format!("{id}-sudo")
}

/// Keep the sudo password the operator entered; the open connection, whose
/// agent started without it (or not at all), is made again.
pub fn set_sudo_password(inst: &Instance, password: &str) {
    set_secret(&sudo_key(&inst.id), password);
    conn::close(&inst.id);
}

/// Put this Platform Manager's build for the server's system on the
/// server (Linux): this very program when the systems match, checked by its
/// SHA-256 after copying; the copy is resumed after a dropped connection.
#[cfg(debug_assertions)]
static DEBUG_AGENT_UPDATED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(debug_assertions)]
fn debug_plan(compose: Option<&str>) -> sentient_installer_core::distro::adopt::TakeOverPlan {
    sentient_installer_core::distro::adopt::TakeOverPlan {
        project: "sentient".into(),
        files: vec![(compose.unwrap_or("/home/northwind/sentient/docker-compose.yml").to_string(), true)],
        env_files: vec![("/home/northwind/sentient/.env".into(), true)],
        containers: vec!["sentient".into(), "sentient-postgres".into()],
        image: "quakestring/sentient:4.4.0.1".into(),
        volumes: vec!["sentient_data".into(), "sentient_pg".into()],
        ports: vec!["8080 web".into(), "1883 MQTT".into(), "8883 MQTTS".into(), "5683 CoAP".into(), "5684 CoAPS".into()],
        extra_env: Vec::new(),
        loopback_port: Some(15432),
        problems: Vec::new(),
        new_file: "/var/lib/sentient-platform-manager/stack/docker-compose.yml".into(),
        ..Default::default()
    }
}

/// One agent copy per server at a time: the background check after a
/// connect and a job's own deploy raced, the second hashing an upload the
/// first had just moved into place ("does not match (checksum)").
static DEPLOYING: std::sync::Mutex<Option<HashMap<String, std::sync::Arc<std::sync::Mutex<()>>>>> = std::sync::Mutex::new(None);

pub fn deploy(inst: &Instance, sink: &ProgressFn) -> Result<(), String> {
    let lock = DEPLOYING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).entry(inst.id.clone()).or_default().clone();
    // Another window or a status check may be updating the same agent: say
    // so in the job's log rather than wait in silence.
    let _one_at_a_time = match lock.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            sink(Progress::Log { line: format!("Waiting for another update of the agent on {} to finish…", inst.name) });
            lock.lock().unwrap_or_else(|e| e.into_inner())
        }
    };
    sink(Progress::Log { line: format!("Checking the Platform Manager agent on {}…", inst.name) });
    deploy_locked(inst, sink)
}

fn deploy_locked(inst: &Instance, sink: &ProgressFn) -> Result<(), String> {
    #[cfg(debug_assertions)]
    match std::env::var("SPM_DEBUG_REMOTE_TAKEOVER").as_deref() {
        Ok("old") => {
            std::thread::sleep(std::time::Duration::from_secs(2));
            DEBUG_AGENT_UPDATED.store(true, std::sync::atomic::Ordering::Relaxed);
            return Ok(());
        }
        Ok("sudo") if secret(&sudo_key(&inst.id)).is_none() => {
            return Err(failed(&format!("{} needs administrator rights on the server: sudo asks for a password.", inst.user), "sudo: a password is required"));
        }
        Ok("sudo") => {
            DEBUG_AGENT_UPDATED.store(true, std::sync::atomic::Ordering::Relaxed);
            return Ok(());
        }
        _ => {}
    }
    let det = inst.detected.clone().ok_or(t!("Connect to the server first."))?;
    // An installed Platform Manager that does the jobs: nothing to copy.
    // One that cannot is left as it is, and this version's agent goes
    // beside it (crate::remote::reuse).
    let beside = match resolve(inst) {
        Ok(Agent::Installed(path)) => {
            sink(Progress::Log { line: format!("The Platform Manager installed on the server does the work ({path}).") });
            if det.os != Os::Windows {
                ensure_sampler(inst, sink, false);
            }
            return Ok(());
        }
        Err(e) if is_not_admin(&e) => return Err(e),
        Ok(Agent::Own) | Err(_) => reuse::found(&inst.id).is_some(),
    };
    if det.os == Os::Windows {
        return win::deploy(inst, sink);
    }
    let arch = match det.arch.as_str() {
        "x86_64" | "amd64" => Arch::X86_64,
        "aarch64" | "arm64" => Arch::Aarch64,
        other => return Err(failed(&t!("There is no server agent for Linux on {processor} processors. The agent runs on x86_64 and ARM64 (aarch64) servers.", processor = other), "")),
    };
    let me = agent_file(System::Linux(arch), sink)?;
    // Where it goes as administrator: REMOTE_SPM, or beside an installed
    // Platform Manager there (never over it).
    let target = if beside || run(inst, &format!("[ -x {} ] && echo yes || echo no", reuse::LINUX_OWN), None).is_ok_and(|o| o.trim() == "yes") { reuse::LINUX_OWN } else { REMOTE_SPM };
    let want = sentient_installer_core::manifest::sha256_file(&me)?;
    let have = run(inst, &format!("if [ -x {target} ]; then sha256sum {target}; else sha256sum \"{USER_SPM}\"; fi 2>/dev/null | cut -d' ' -f1"), None).unwrap_or_default();
    if have.trim() == want {
        sink(Progress::Log { line: "The Platform Manager on the server is up to date.".into() });
        ensure_sampler(inst, sink, false);
        return Ok(());
    }
    sink(Progress::Step { name: "Copying the Platform Manager to the server".into() });
    // Staged in the account's home, not /tmp: /tmp is often mounted
    // noexec, and the copy must run once before it replaces anything.
    let home = home(inst).unwrap_or_else(|_| "/tmp".into());
    let staging = format!("{}/.spm-upload-{}", home.trim_end_matches('/'), &want[..12]);
    let clean = |inst: &Instance| {
        let _ = run(inst, &format!("rm -f {staging}"), None);
    };
    // A staging file from an earlier attempt: the same file is used as it is;
    // anything else (a partial or another build) goes, and the copy starts
    // fresh. Resuming is only for a connection dropped during this copy.
    let staged = run(inst, &format!("sha256sum {staging} 2>/dev/null | cut -d' ' -f1"), None).unwrap_or_default();
    if staged.trim() != want {
        clean(inst);
        // The agent there now, to patch from (a delta update): the system
        // one, else the account's own.
        let old = run(inst, &format!("if [ -x {target} ]; then echo {target}; elif [ -x \"{USER_SPM}\" ]; then echo \"{USER_SPM}\"; fi"), None).ok().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).map(|p| (p, have.trim().to_string()));
        upload_agent(inst, &me, &staging, old.as_ref().map(|(p, h)| (p.as_str(), h.as_str())), &arch, sink).map_err(|e| failed(t!("The agent could not be copied to the server. Nothing on the server was changed."), &e))?;
        let got = run(inst, &format!("sha256sum {staging} | cut -d' ' -f1"), None)?;
        if got.trim() != want {
            clean(inst);
            return Err(t!("The copy on the server does not match (checksum); nothing was replaced. Try again.").into());
        }
        // Kept here, to patch from at the next update (a delta update).
        #[cfg(feature = "gui")]
        keep_agent_copy(&me, &want);
    }
    // It must start on the server before it replaces anything.
    if let Err(e) = run(inst, &format!("chmod +x {staging} && {staging} --job monitor-json"), None) {
        clean(inst);
        return Err(failed(&t!("The Platform Manager agent does not start on {system}. Nothing on the server was changed.", system = if det.os_name.is_empty() { inst.name.as_str() } else { det.os_name.as_str() }), &e));
    }
    // Where it goes: the system place when sudo works; the account's home
    // when it has no sudo, or chose that earlier (a per-user agent and no
    // system one there); sudo's password asked for otherwise.
    let user_chosen = run(inst, &format!("[ ! -e {REMOTE_SPM} ] && [ -d \"{USER_DIR}\" ] && echo yes || echo no"), None).is_ok_and(|o| o.trim() == "yes");
    match probe_admin(inst) {
        Admin::Yes => {
            if let Err(e) = sudo_run(inst, &format!("install -D -m 0755 {staging} {target} && mkdir -p {REMOTE_JOBS}"), None) {
                clean(inst);
                return Err(failed(&t!("The agent could not be put in place at {target} (as administrator). The agent there is unchanged.", target = target), &e));
            }
            // The connection's agent is the old one: the next request starts the new one.
            conn::close(&inst.id);
            if target == reuse::LINUX_OWN {
                sink(Progress::Log { line: format!("This version's agent is set up beside the Platform Manager installed on the server, at {target}; the installed one is not changed.") });
            }
        }
        Admin::No => {
            let r = deploy_user(inst, &staging, sink);
            clean(inst);
            r?;
        }
        Admin::NeedsPassword(_) if user_chosen => {
            let r = deploy_user(inst, &staging, sink);
            clean(inst);
            r?;
        }
        Admin::NeedsPassword(why) => {
            clean(inst);
            let had = sudo_password(inst).is_some();
            return Err(failed(
                &if had {
                    format!("sudo refused the administrator password for {} on the server. Enter it again.", inst.user)
                } else {
                    format!("{} needs administrator rights on the server: sudo asks for a password.", inst.user)
                },
                &why,
            ));
        }
    }
    clean(inst);
    ensure_sampler(inst, sink, true);
    Ok(())
}

/// Copy a file fresh; only a connection dropped during this copy resumes it.
/// Copy the agent to a Linux server: gzip-compressed (about 45 % less to
/// send) through the Files page's pipelined SFTP client (crate::sftp, 16
/// requests in flight), its progress shown, then unpacked there. Anything
/// that does not work that way (no gzip on the server, the client refused,
/// a dropped connection) falls back to the sftp program's copy.
fn upload_agent(inst: &Instance, local: &Path, remote: &str, old: Option<(&str, &str)>, arch: &Arch, sink: &ProgressFn) -> Result<(), String> {
    // A delta update first: only the changes against the agent there.
    #[cfg(feature = "gui")]
    if let Some((old_path, old_sha)) = old.filter(|_| sentient_installer_core::delta::enabled()) {
        match upload_delta(inst, local, remote, old_path, old_sha, *arch, sink) {
            Ok(()) => return Ok(()),
            Err(e) => {
                sink(Progress::Log { line: format!("No delta update ({e}); copying the whole agent.") });
                let _ = run(inst, &format!("rm -f '{remote}.patch' '{remote}'"), None);
            }
        }
    }
    let _ = (old, arch);
    #[cfg(feature = "gui")]
    match upload_compressed(inst, local, remote, sink) {
        Ok(()) => return Ok(()),
        Err(e) => {
            sink(Progress::Log { line: format!("The compressed copy did not work ({e}); copying it as it is.") });
            let _ = run(inst, &format!("rm -f '{remote}.gz'"), None);
        }
    }
    let _ = sink;
    sftp_copy(inst, local, remote)
}

/// The delta update (crate::remote::delta): the agent there says it can
/// apply one, its exact file is had here (kept from an earlier copy, or that
/// release's agent from GitHub, checked against the server's checksum), and
/// the patch is smaller than the compressed program. The patch goes up, the
/// agent there writes the new program, and its checksum must be the new one.
#[cfg(feature = "gui")]
fn upload_delta(inst: &Instance, local: &Path, remote: &str, old_path: &str, old_sha: &str, arch: Arch, sink: &ProgressFn) -> Result<(), String> {
    if old_sha.len() != 64 {
        return Err("the agent there has no checksum".into());
    }
    let info = reuse::parse_info(&run(inst, &format!("'{old_path}' --job agent-info"), None).unwrap_or_default());
    if !info.delta {
        return Err(format!("the agent there ({}) is too old to apply one", if info.version.is_empty() { "an older version".to_string() } else { info.version.clone() }));
    }
    let base = old_agent_here(System::Linux(arch), &info.version, old_sha)?;
    let new = std::fs::read(local).map_err(|e| format!("read {}: {e}", local.display()))?;
    let patch = delta::make(&base, &new)?;
    // Not worth it when it saves little over the compressed program (about
    // 40 % of the program).
    if patch.len() * 10 > new.len() * 3 {
        return Err(format!("the patch ({:.1} MB) would save little", patch.len() as f64 / 1e6));
    }
    sink(Progress::Log { line: format!("Delta update of the agent: {:.1} MB of changes instead of {:.1} MB.", patch.len() as f64 / 1e6, new.len() as f64 / 1e6) });
    let p = format!("{remote}.patch");
    sftp_put_bytes(inst, &patch, &p, sink)?;
    run(inst, &format!("'{old_path}' --job apply-delta '{old_path}' '{p}' '{remote}'; rc=$?; rm -f '{p}'; exit $rc"), None)?;
    let want = sentient_installer_core::manifest::sha256_file(local)?;
    let got = run(inst, &format!("sha256sum '{remote}' | cut -d' ' -f1"), None)?;
    if got.trim() != want {
        return Err("the patched agent's checksum does not match".into());
    }
    // Kept, to patch from at the next update.
    keep_agent_copy(local, &want);
    Ok(())
}

/// The agent file whose checksum is `sha`, here: kept from an earlier copy
/// (remote-builds/<sha>), else Platform Manager `version`'s published agent.
#[cfg(feature = "gui")]
fn old_agent_here(system: System, version: &str, sha: &str) -> Result<Vec<u8>, String> {
    let dir = crate::updates::prefs_dir().join("remote-builds");
    let kept = dir.join(format!("{sha}.agent"));
    if let Ok(b) = std::fs::read(&kept) {
        return Ok(b);
    }
    if version.is_empty() {
        return Err("the version of the agent there is unknown".into());
    }
    let url = format!("https://github.com/QuakeString/SENTIENT_Platform_Manager/releases/download/v{version}/{}", agent_name(system));
    let resp = sentient_installer_core::net::agent().get(&url).set("User-Agent", "SENTIENT-Platform-Manager").call().map_err(|e| format!("its file was not found here or in release {version} ({e})"))?;
    let mut b = Vec::new();
    std::io::Read::read_to_end(&mut resp.into_reader(), &mut b).map_err(|e| e.to_string())?;
    use sha2::Digest as _;
    let got = sha2::Sha256::digest(&b).iter().map(|x| format!("{x:02x}")).collect::<String>();
    if !got.eq_ignore_ascii_case(sha) {
        return Err(format!("release {version}'s agent is not the one on the server (another build)"));
    }
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&kept, &b);
    Ok(b)
}

/// Keep the agent just put on a server (by its checksum), to patch from
/// next time; only the three newest are kept.
#[cfg(feature = "gui")]
fn keep_agent_copy(local: &Path, sha: &str) {
    let dir = crate::updates::prefs_dir().join("remote-builds");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::copy(local, dir.join(format!("{sha}.agent")));
    let mut kept: Vec<_> = std::fs::read_dir(&dir).into_iter().flatten().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "agent")).collect();
    kept.sort_by_key(|e| std::cmp::Reverse(e.metadata().and_then(|m| m.modified()).ok()));
    for e in kept.into_iter().skip(3) {
        let _ = std::fs::remove_file(e.path());
    }
}

/// Write `bytes` to `remote` through the pipelined SFTP client (crate::sftp),
/// the step's percent following.
#[cfg(feature = "gui")]
fn sftp_put_bytes(inst: &Instance, bytes: &[u8], remote: &str, sink: &ProgressFn) -> Result<(), String> {
    let (mut cmd, pw) = sftp_command(inst, false);
    let child = cmd.spawn().map_err(|e| format!("start ssh: {e}"))?;
    let mut s = crate::sftp::Sftp::start(child, pw.as_deref())?;
    let h = s.open(remote, crate::sftp::O_WRITE | crate::sftp::O_CREAT | crate::sftp::O_TRUNC).map_err(String::from)?;
    let total = bytes.len().max(1);
    let mut pos = 0usize;
    let mut next = || -> Result<Option<Vec<u8>>, String> {
        if pos >= bytes.len() {
            return Ok(None);
        }
        let end = (pos + crate::sftp::CHUNK).min(bytes.len());
        let piece = bytes[pos..end].to_vec();
        pos = end;
        sink(Progress::Percent { value: pos as f32 / total as f32 });
        Ok(Some(piece))
    };
    s.write_from(&h, 0, &mut next, remote).map_err(String::from)?;
    s.close_handle(&h).map_err(String::from)?;
    Ok(())
}

#[cfg(feature = "gui")]
fn upload_compressed(inst: &Instance, local: &Path, remote: &str, sink: &ProgressFn) -> Result<(), String> {
    use std::io::Write as _;
    if !run(inst, "command -v gzip >/dev/null 2>&1 && echo yes || echo no", None).is_ok_and(|o| o.trim() == "yes") {
        return Err("no gzip on the server".into());
    }
    let raw = std::fs::read(local).map_err(|e| format!("read {}: {e}", local.display()))?;
    let mut gz = flate2::write::GzEncoder::new(Vec::with_capacity(raw.len() / 2), flate2::Compression::new(6));
    gz.write_all(&raw).map_err(|e| e.to_string())?;
    let packed = gz.finish().map_err(|e| e.to_string())?;
    let mb = |n: usize| format!("{:.1} MB", n as f64 / 1_000_000.0);
    sink(Progress::Log { line: format!("Copying the agent: {} compressed to {}.", mb(raw.len()), mb(packed.len())) });
    let target = format!("{remote}.gz");
    let (mut cmd, pw) = sftp_command(inst, false);
    let child = cmd.spawn().map_err(|e| format!("start ssh: {e}"))?;
    let mut s = crate::sftp::Sftp::start(child, pw.as_deref())?;
    let h = s.open(&target, crate::sftp::O_WRITE | crate::sftp::O_CREAT | crate::sftp::O_TRUNC).map_err(String::from)?;
    let total = packed.len();
    let mut pos = 0usize;
    let mut next = || -> Result<Option<Vec<u8>>, String> {
        if pos >= total {
            return Ok(None);
        }
        let end = (pos + crate::sftp::CHUNK).min(total);
        let piece = packed[pos..end].to_vec();
        pos = end;
        sink(Progress::Percent { value: pos as f32 / total as f32 });
        Ok(Some(piece))
    };
    s.write_from(&h, 0, &mut next, &target).map_err(String::from)?;
    s.close_handle(&h).map_err(String::from)?;
    drop(s);
    run(inst, &format!("gzip -dc '{target}' > '{remote}' && rm -f '{target}'"), None)?;
    Ok(())
}

fn sftp_copy(inst: &Instance, local: &Path, remote: &str) -> Result<(), String> {
    match sftp_batch(inst, &format!("put \"{}\" \"{remote}\"", local.display())) {
        Ok(()) => Ok(()),
        Err(e) if ["Connection closed", "Connection reset", "Broken pipe", "Connection lost", "timed out"].iter().any(|w| e.contains(w)) => {
            sftp_batch(inst, &format!("reput \"{}\" \"{remote}\"", local.display()))
        }
        Err(e) => Err(e),
    }
}

/// The statistics sampler on the server (crate::stats): installed with the
/// agent, or when an up-to-date agent has none yet. Never fails the deploy.
fn ensure_sampler(inst: &Instance, sink: &ProgressFn, always: bool) {
    if !always && run(inst, "[ -e /etc/systemd/system/sentient-pm-stats.timer ] || [ -e \"$HOME/.config/systemd/user/sentient-pm-stats.timer\" ] && echo yes || echo no", None).is_ok_and(|o| o.trim() == "yes") {
        return;
    }
    match spm_job(inst, "stats-install") {
        Ok(out) => sink(Progress::Log { line: out.trim().to_string() }),
        Err(e) => sink(Progress::Log { line: format!("The statistics sampler was not installed: {e}") }),
    }
}

/// Copy a file with sftp, resuming a part already there (a copy cut off
/// earlier), else from the start.
fn sftp_put(inst: &Instance, local: &Path, remote: &str) -> Result<(), String> {
    match sftp_batch(inst, &format!("reput \"{}\" \"{remote}\"", local.display())) {
        Ok(()) => Ok(()),
        // Nothing there yet to resume.
        Err(e) if e.contains("No such file") || e.contains("stat remote") => sftp_batch(inst, &format!("put \"{}\" \"{remote}\"", local.display())),
        Err(e) => Err(e),
    }
}

fn sftp_batch(inst: &Instance, command: &str) -> Result<(), String> {
    let mut c = Command::new("sftp");
    // BatchMode=no before -b: batch mode would otherwise refuse the passphrase or password prompt.
    c.args(["-o", "BatchMode=no", "-P", &inst.port.to_string(), "-b", "-"])
        .args(["-o", &format!("UserKnownHostsFile={}", known_hosts().display()), "-o", "StrictHostKeyChecking=yes", "-o", "ServerAliveInterval=15"]);
    if inst.auth == Auth::Password {
        c.args(signin::options_checked(inst));
    }
    if let (Auth::Key, Some(k)) = (inst.auth, &inst.key_file) {
        c.args(["-i", &k.display().to_string()]);
    }
    c.arg(format!("{}@{}", inst.user, inst.host));
    for (k, v) in askpass_vars(inst, None) {
        c.env(k, v);
    }
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| format!("start sftp: {e}"))?;
    if let Some(mut s) = child.stdin.take() {
        use std::io::Write as _;
        let _ = writeln!(s, "{command}");
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(t!("The copy to the server failed: {error}", error = String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Run the agent with `args` (crate::remote::agent_cmd): as administrator
/// from the system place, else as the account from its home. A per-user
/// agent refused for want of root says so plainly.
fn agent_run(inst: &Instance, args: &str) -> Result<String, String> {
    // Over the open connection: the agent there is the one this would run.
    if let Some(argv) = conn::split_args(args).filter(|a| a.first().map(String::as_str) == Some("--job")) {
        match conn::call(inst, serve::Work::Job(argv[1..].to_vec()), None) {
            Ok((peer, r)) => {
                if r.code == Some(0) {
                    return Ok(r.out);
                }
                return Err(agent_failure(inst, !peer.root && inst.user != "root", || sudo_password(inst).is_some(), r.err.trim()));
            }
            Err(conn::Fail::Err(e)) => return Err(e),
            Err(conn::Fail::PerCall) => {}
        }
    }
    let pw = sudo_password(inst);
    let mut c = ssh(inst, &agent_cmd(inst, args, pw.is_some()), None);
    if pw.is_some() {
        c.stdin(Stdio::piped());
    }
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| t!("start ssh: {error}", error = e))?;
    if let (Some(pw), Some(mut s)) = (&pw, child.stdin.take()) {
        use std::io::Write as _;
        let _ = writeln!(s, "{pw}");
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    signin::ended(&inst.id, out.status.code(), &stderr);
    let user = stderr.contains(USER_MARK);
    let err = stderr.replace(USER_MARK, "").trim().to_string();
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).to_string());
    }
    Err(agent_failure(inst, user, || pw.is_some(), &err))
}

/// A failed job in plain words: a per-user agent refused for want of root
/// says so; otherwise sudo's refusal, or the job's own error.
fn agent_failure(inst: &Instance, user: bool, password: impl FnOnce() -> bool, err: &str) -> String {
    if user {
        let lower = err.to_lowercase();
        if lower.contains("permission denied") || lower.contains("operation not permitted") || lower.contains("must be root") || lower.contains("as root") {
            return failed(&t!("This takes root on the server, and {user} has no sudo there. Sign in as an account with sudo, or as root, to do it.", user = inst.user), err);
        }
        return explain(err).unwrap_or(err.to_string());
    }
    sudo_error(inst, password(), err)
}

fn sudo_error(inst: &Instance, password: bool, err: &str) -> String {
    if err.contains("a password is required") || err.contains("sudo:") {
        return if password {
            format!("sudo refused the administrator password for {} on the server. Enter it again.", inst.user)
        } else {
            format!("{} needs administrator rights on the server: enter its sudo password, sign in as root, or allow it sudo without a password.", inst.user)
        };
    }
    explain(err).unwrap_or(err.to_string())
}

fn sudo_run(inst: &Instance, cmd: &str, _login: Option<&str>) -> Result<String, String> {
    // Over the open connection, when its agent runs as root.
    match conn::call(inst, serve::Work::Sh { cmd: cmd.to_string(), root: true }, None) {
        Ok((_, r)) if r.code == Some(0) => return Ok(r.out),
        Ok((_, r)) => return Err(sudo_error(inst, sudo_password(inst).is_some(), r.err.trim())),
        Err(conn::Fail::Err(e)) => return Err(e),
        Err(conn::Fail::PerCall) => {}
    }
    let pw = sudo_password(inst);
    let password = pw.as_deref();
    let full = format!("{}sh -c '{}'", sudo(inst, password.is_some()), cmd.replace('\'', "'\\''"));
    let mut c = ssh(inst, &full, None);
    if password.is_some() {
        c.stdin(Stdio::piped());
    }
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| t!("start ssh: {error}", error = e))?;
    if let (Some(pw), Some(mut s)) = (password, child.stdin.take()) {
        use std::io::Write as _;
        let _ = writeln!(s, "{pw}");
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).to_string());
    }
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(sudo_error(inst, password.is_some(), &err))
}

/// Whether the server answers and has the Platform Manager (Err:
/// [`NOT_SET_UP`], or why it cannot be reached).
pub fn ready(inst: &Instance) -> Result<(), String> {
    #[cfg(debug_assertions)]
    if std::env::var_os("SPM_DEBUG_REMOTE_STATUS").is_some() {
        return status(inst).map(|_| ());
    }
    resolve(inst).map(|_| ())
}

/// What [`status`] says before the Platform Manager is on the server.
/// The Platform Manager there has no SENTIENT added yet: nothing to report.
pub const NOT_ADDED: &str = "No SENTIENT is added on this server.";

pub const NOT_SET_UP: &str = "The server agent is not set up on this server. Set up installs it, to read the server's state and work on it.";

/// Whether an error means the agent needs setting up (or choosing): none on
/// the server, or an installed Platform Manager not used as it is yet.
pub fn needs_setup(e: &str) -> bool {
    e == NOT_SET_UP || reuse::is_offer(e)
}

/// What the agent prints on Windows when the account is not an
/// administrator (crate::headless::run).
const NOT_ELEVATED: &str = "Run this from an elevated prompt";

/// Whether a job's answer is the agent's refusal for want of rights.
fn not_elevated(out: &str) -> bool {
    out.contains(NOT_ELEVATED)
}

/// A Windows account that is not an administrator: every job refuses, in
/// words of its own; this says it plainly, whichever way it came back.
fn rights_answer(inst: &Instance, r: Result<String, String>) -> Result<String, String> {
    match r {
        Ok(out) | Err(out) if is_windows(inst) && not_elevated(&out) => Err(not_admin(inst)),
        r => r,
    }
}

/// The Windows account the instance signs in with is not an administrator.
pub fn not_admin(inst: &Instance) -> String {
    not_admin_message(&inst.user, &inst.host)
}

pub fn not_admin_message(user: &str, host: &str) -> String {
    t!(
        "The account {user} on {host} is not an administrator. The Platform Manager needs an administrator account there: add it to the Administrators group, or use an administrator account for this instance.",
        user = user,
        host = host
    )
}

/// Whether an error is [`not_admin`]: in English (an agent's answer), or in
/// the language shown (the text after `{host}`).
pub fn is_not_admin(e: &str) -> bool {
    let shown = t!("The account {user} on {host} is not an administrator. The Platform Manager needs an administrator account there: add it to the Administrators group, or use an administrator account for this instance.");
    let shown = shown.split_once("{host}").map(|(_, rest)| rest.trim()).unwrap_or("");
    e.contains(" is not an administrator. The Platform Manager needs an administrator account there") || (!shown.is_empty() && e.contains(shown))
}

/// The server's state, from its own Platform Manager (`--job status-json`).
pub fn status(inst: &Instance) -> Result<RemoteStatus, String> {
    let t0 = std::time::Instant::now();
    let r = status_now(inst);
    crate::timing::took(&format!("remote-status id={} ok={}", inst.id, r.is_ok()), t0);
    r
}

fn status_now(inst: &Instance) -> Result<RemoteStatus, String> {
    #[cfg(debug_assertions)]
    if let Some(secs) = std::env::var("SPM_DEBUG_REMOTE_SLOW").ok().and_then(|s| s.parse::<u64>().ok()) {
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }
    // Screens: an installed Platform Manager found there (crate::remote::resolve).
    #[cfg(debug_assertions)]
    if std::env::var_os("SPM_DEBUG_REMOTE_INSTALLED").is_some() {
        resolve(inst)?;
    }
    if is_windows(inst) {
        #[cfg(debug_assertions)]
        if std::env::var_os("SPM_DEBUG_REMOTE_STATUS").is_none() {
            return win::status(inst);
        }
        #[cfg(not(debug_assertions))]
        return win::status(inst);
    }
    // Development aid: canned answers by instance id (screens).
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("SPM_DEBUG_REMOTE_STATUS") {
        let all: HashMap<String, RemoteStatus> = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        if let Some(s) = all.get(&inst.id) {
            return Ok(s.clone());
        }
    }
    resolve(inst)?;
    let out = spm_job(inst, "status-json")?;
    let line = out.lines().rev().find(|l| l.trim_start().starts_with('{')).ok_or(t!("The server's Platform Manager gave no status."))?;
    let mut st: RemoteStatus = serde_json::from_str(line).map_err(|e| t!("unexpected status from the server: {error}", error = e))?;
    st.running_job = running_job(inst);
    Ok(st)
}

/// What a card shows.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct RemoteStatus {
    pub installed: bool,
    pub serving: bool,
    pub sentient_version: String,
    pub database: String,
    pub database_bytes: Option<u64>,
    pub disk_free: Option<u64>,
    pub last_backup: Option<String>,
    pub uptime_secs: Option<u64>,
    pub manager_version: String,
    /// A job running there now (started earlier, maybe from a closed window).
    #[serde(default)]
    pub running_job: Option<String>,
    /// SENTIENT's web port there (Open SENTIENT).
    #[serde(default)]
    pub http_port: Option<u16>,
    /// Compose files the stack was started with that are gone since.
    #[serde(default)]
    pub vanished_files: Vec<String>,
    /// It runs from its own compose file (adopted): settings and the
    /// database type need the takeover first.
    #[serde(default)]
    pub external_compose: bool,
    /// The licence's one-word state, read-only from SENTIENT's database
    /// (crate::licence::read_tile); None: not read (an older agent too).
    #[serde(default)]
    pub licence: Option<crate::licence::TileLicence>,
    /// Which SENTIENT versions the licence covers, read the same way
    /// (crate::licence::read_versions): Update labels its versions with it
    /// without a sign-in. None: not read (an older agent too).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub licence_versions: Option<sentient_installer_core::licence_version::Licence>,
    /// Windows: the operator's own WSL distro the Docker stack runs in
    /// (e.g. Ubuntu); None for the Platform Manager's own distro and for
    /// everything else. Jobs for it must run as that Windows account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wsl_distro: Option<String>,
    /// Docker: the version the SENTIENT container runs (None: it does not
    /// say, native, or an older agent). `sentient_version` is the text shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_version: Option<String>,
    /// Docker: the image tag the stack runs under ("latest", "4.4.0.3").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_tag: Option<String>,
    /// No SENTIENT there: whether a Sentient Gateway is (a gateway-only
    /// server, [`RemoteStatus::gateway_only`]). None: SENTIENT is there,
    /// or an older agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<bool>,
}

impl RemoteStatus {
    /// The version updates compare with: what runs, else what is shown (an
    /// older agent sends only that).
    pub fn comparable_version(&self) -> String {
        self.running_version.clone().unwrap_or_else(|| self.sentient_version.clone())
    }

    /// A server with the gateway and no SENTIENT: its pages are the
    /// gateway's and the server's (crate::manager::Page::for_gateway_only).
    pub fn gateway_only(&self) -> bool {
        !self.installed && self.gateway == Some(true)
    }

    /// Docker on a tag that is not a release number (latest, dev): the
    /// update picker can pin it to a release.
    pub fn floating_tag(&self) -> bool {
        self.image_tag.as_deref().is_some_and(|t| !sentient_installer_core::releases::is_numbered(t))
    }
}

/// One service or container on the server (Status).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RemoteService {
    pub name: String,
    pub running: bool,
    pub starting: bool,
    pub detail: String,
}

/// The server's backups and their settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteBackups {
    pub folder: PathBuf,
    pub daily_at: Option<String>,
    pub keep: u32,
    pub list: Vec<crate::backups::Entry>,
    /// What an automatic backup includes (an older agent sends none).
    #[serde(default)]
    pub preset: crate::backups::Preset,
    /// How much telemetry history a backup takes (an older agent sends none).
    #[serde(default)]
    pub history: crate::backups::History,
    /// Free space where the folder is (an older agent sends none).
    #[serde(default)]
    pub free: Option<u64>,
}

/// No JSON line came back: say what did (the last lines it printed), or
/// that it printed nothing at all, instead of only "no answer".
fn no_answer(out: &str) -> String {
    let lines: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        failed(
            t!("The server's Platform Manager printed nothing for this request."),
            t!("It may have stopped at once (a missing file or a blocked program), or it is a windowed build that was not waited for. Run Set up again; if it stays, run it there by hand with --job status-json and look at what it says."),
        )
    } else {
        let tail = lines[lines.len().saturating_sub(6)..].join("\n");
        failed(t!("The server's Platform Manager answered, but not with the data asked for. What it printed:"), &tail)
    }
}

/// Ask the server's Platform Manager for `job` (as administrator) and read
/// the one JSON line it prints.
fn read_json<T: serde::de::DeserializeOwned>(inst: &Instance, job: &str) -> Result<T, String> {
    let out = spm_job(inst, job)?;
    // "null": nothing to report yet, no SENTIENT added there. Not a failure.
    if out.lines().any(|l| l.trim() == "null") {
        return Err(NOT_ADDED.into());
    }
    let line = out.lines().rev().find(|l| { let t = l.trim_start(); t.starts_with('{') || t.starts_with('[') }).ok_or_else(|| no_answer(&out))?;
    serde_json::from_str(line).map_err(|e| t!("unexpected answer from the server: {error}", error = e))
}

/// What the server's Uninstall dialog shows (crate::uninstall::Facts); the
/// agent is brought up to date first (an older one does not know the job).
pub fn uninstall_facts(inst: &Instance) -> Result<crate::uninstall::Facts, String> {
    let _ = deploy(inst, &sentient_installer_core::progress::noop());
    read_json(inst, "uninstall-facts-json")
}

/// Set when the instance list changed outside the Instances page (a
/// server forgotten after its uninstall): the window takes the new list on
/// its next frame (Manager::take_list_change).
pub static LIST_CHANGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Forget a server here (Uninstall's "Remove from Instances").
pub fn forget_instance(id: &str) {
    let mut list = load();
    if let Some(inst) = list.iter().find(|i| i.id == id) {
        untrust(&inst.host, inst.port);
    }
    forget_secret(id);
    reuse::forget(id);
    list.retain(|i| i.id != id);
    let _ = save(&list);
    LIST_CHANGED.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub fn services(inst: &Instance) -> Result<Vec<RemoteService>, String> {
    #[cfg(debug_assertions)]
    if let Some(secs) = std::env::var("SPM_DEBUG_REMOTE_SLOW").ok().and_then(|s| s.parse::<u64>().ok()) {
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }
    #[cfg(debug_assertions)]
    if let Some(t) = std::env::var_os("SPM_DEBUG_REMOTE_SERVICES") {
        return serde_json::from_str(&t.to_string_lossy()).map_err(|e| e.to_string());
    }
    read_json(inst, "services-json")
}

pub fn dbstatus(inst: &Instance) -> Result<crate::dbstatus::DbStatus, String> {
    #[cfg(debug_assertions)]
    if let Some(secs) = std::env::var("SPM_DEBUG_REMOTE_SLOW").ok().and_then(|s| s.parse::<u64>().ok()) {
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }
    #[cfg(debug_assertions)]
    if let Some(p) = std::env::var_os("SPM_DEBUG_DBSTATUS") {
        return std::fs::read_to_string(p).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()));
    }
    read_json(inst, "dbstatus-json")
}

/// The databases that keep the server's shared PostgreSQL running when its
/// stack stops (crate::installation::Platform::pg_other_databases there).
pub fn pg_others(inst: &Instance) -> Result<Vec<String>, String> {
    #[cfg(debug_assertions)]
    if let Some(secs) = std::env::var("SPM_DEBUG_REMOTE_SLOW").ok().and_then(|s| s.parse::<u64>().ok()) {
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }
    #[cfg(debug_assertions)]
    if let Some(v) = std::env::var_os("SPM_DEBUG_REMOTE_PG_OTHERS") {
        let v = v.to_string_lossy().to_string();
        return match v.strip_prefix("error:") {
            Some(e) => Err(e.to_string()),
            None => Ok(v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()),
        };
    }
    #[derive(serde::Deserialize)]
    struct Answer {
        names: Vec<String>,
        error: Option<String>,
    }
    let a: Answer = read_json(inst, "pg-others-json")?;
    match a.error {
        Some(e) => Err(e),
        None => Ok(a.names),
    }
}

/// The server's settings by catalog name (crate::settings::current there).
pub fn settings(inst: &Instance) -> Result<HashMap<String, String>, String> {
    #[cfg(debug_assertions)]
    if let Some(t) = std::env::var_os("SPM_DEBUG_REMOTE_SETTINGS") {
        return serde_json::from_str(&t.to_string_lossy()).map_err(|e| e.to_string());
    }
    read_json(inst, "settings-json")
}

/// Write `text` to `path` on the server (readable by the owner only).
pub fn put_text(inst: &Instance, path: &str, text: &str) -> Result<(), String> {
    if is_windows(inst) {
        // The text on PowerShell's standard input, never in its script: the
        // script is on the server's command line (-EncodedCommand), and
        // these files carry passwords (put_secret_file, put_job_file).
        use base64::Engine as _;
        let b = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
        return win::ps_with_input(inst, &windows_put_script(path), &format!("{b}\n")).map(|_| ());
    }
    let cmd = format!("umask 077 && cat > '{}'", path.replace('\'', ""));
    match conn::call(inst, serve::Work::Sh { cmd: cmd.clone(), root: false }, Some(text.to_string())) {
        Ok((_, r)) => return run_answer(r.code == Some(0), r.out, &r.err).map(|_| ()),
        Err(conn::Fail::Err(e)) => return Err(e),
        Err(conn::Fail::PerCall) => {}
    }
    let mut c = ssh(inst, &cmd, None);
    c.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| t!("start ssh: {error}", error = e))?;
    if let Some(mut s) = child.stdin.take() {
        use std::io::Write as _;
        s.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(explain(&String::from_utf8_lossy(&out.stderr)).unwrap_or_else(|| String::from_utf8_lossy(&out.stderr).trim().to_string())) }
}

/// [`put_text`]'s PowerShell on Windows: one line of base64 from its
/// standard input into `path`.
fn windows_put_script(path: &str) -> String {
    format!("$l = [Console]::In.ReadLine(); [IO.File]::WriteAllText('{}', [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($l.Trim())))", path.replace('\'', "''"))
}

/// Every gateway on the server (its agent's `gateway-list-json`). An agent
/// from before several gateways says only the one it knows of, without an
/// id to name it by ([`crate::gateways::one`] is then left out).
pub fn gateways(inst: &Instance) -> Result<(crate::gateways::List, bool), String> {
    #[cfg(debug_assertions)]
    if let Some(p) = std::env::var_os("SPM_DEBUG_REMOTE_GATEWAYS") {
        let t = std::fs::read_to_string(p).map_err(|e| e.to_string())?;
        return serde_json::from_str(&t).map(|l| (l, true)).map_err(|e| e.to_string());
    }
    // Screens: a canned gateway stands for all.
    if !(cfg!(debug_assertions) && std::env::var_os("SPM_DEBUG_REMOTE_GATEWAY").is_some()) {
        match spm_job(inst, "gateway-list-json") {
            Ok(out) => {
                let line = out.lines().rev().find_map(|l| l.trim().strip_prefix(crate::headless::GW_LIST_LINE).map(str::to_string)).ok_or(t!("The server's Platform Manager gave no gateway state."))?;
                return serde_json::from_str(&line).map(|l| (l, true)).map_err(|e| t!("The gateway settings could not be read: {error}", error = e));
            }
            Err(e) if e == AGENT_OLD => {}
            Err(e) => return Err(e),
        }
    }
    let kv = gateway(inst)?;
    Ok((crate::gateways::List::of_line(&|k| kv.get(k).cloned().unwrap_or_default()), false))
}

/// Rename a gateway on the server (its name on standard input).
pub fn gateway_rename(inst: &Instance, id: &str, name: &str) -> Result<String, String> {
    let argv = ["--json", "gateway-one", id, "gateway-rename"].map(String::from).to_vec();
    let out = job_on_stdin(inst, &argv, &format!("{}\n", name.replace(['\n', '\r'], " ")))?;
    job_answer(true, &out, "")
}

/// A container's or a unit's name as a word of a command line, in sh and in
/// PowerShell (such names have nothing else in them).
fn plain_id(id: &str) -> String {
    id.chars().filter(|c| c.is_ascii_alphanumeric() || "_.-@:".contains(*c)).collect()
}

/// `job` for the gateway `id` as spm_job's command line has it.
fn one_word(id: Option<&str>, job: &str) -> String {
    match id {
        Some(id) => format!("gateway-one {} {job}", plain_id(id)),
        None => job.to_string(),
    }
}

/// The gateway on the server (`gateway-status` there): key → value.
pub fn gateway(inst: &Instance) -> Result<HashMap<String, String>, String> {
    #[cfg(debug_assertions)]
    if let Some(t) = std::env::var_os("SPM_DEBUG_REMOTE_GATEWAY") {
        // A fixture's name (crate::manager::gateway::debug_fixture) or a line.
        let t = t.to_string_lossy().into_owned();
        #[cfg(feature = "gui")]
        let t = crate::manager::gateway::debug_fixture(&t).map(str::to_string).unwrap_or(t);
        return Ok(t.split([' ', '+']).filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect());
    }
    let out = spm_job(inst, "gateway-status")?;
    let line = out.lines().rev().find(|l| l.starts_with("installed=")).ok_or(t!("The server's Platform Manager gave no gateway state."))?;
    // Values with spaces come %20-escaped (headless's gateway-status).
    Ok(line.split(' ').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_string(), v.replace("%20", " ").replace("%25", "%"))).collect())
}

/// The server's gateway settings, without secrets (the agent's
/// `gateway-settings-json`, crate::manager::gateway_settings).
pub fn gateway_settings(inst: &Instance, id: Option<&str>) -> Result<sentient_installer_core::gateway_settings::GwSettings, String> {
    #[cfg(debug_assertions)]
    if let Some(name) = std::env::var("SPM_DEBUG_REMOTE_GATEWAY_SETTINGS").ok().or_else(|| std::env::var("SPM_DEBUG_REMOTE_GATEWAY").ok()) {
        #[cfg(feature = "gui")]
        if let Some(s) = crate::manager::gateway_settings::debug_settings(&name) {
            return Ok(s);
        }
        let _ = name;
    }
    let out = spm_job(inst, &one_word(id, "gateway-settings-json"))?;
    settings_of_output(&out)
}

/// The settings line in a `gateway-settings-json` job's output.
pub fn settings_of_output(out: &str) -> Result<sentient_installer_core::gateway_settings::GwSettings, String> {
    let line = out.lines().rev().find_map(|l| l.trim().strip_prefix(crate::headless::GW_SETTINGS_LINE).map(str::to_string)).ok_or(t!("The server's Platform Manager gave no gateway settings."))?;
    serde_json::from_str(&line).map_err(|e| t!("The gateway settings could not be read: {error}", error = e))
}

/// Set the server's gateway page password: the agent's
/// `gateway-ui-password`, the password as one line on its standard input
/// (never on a command line, in a file or in a log). Waits for the answer.
pub fn gateway_ui_password(inst: &Instance, id: Option<&str>, password: &str) -> Result<String, String> {
    let argv: Vec<String> = std::iter::once("--json".to_string()).chain(crate::gateways::one(id, vec!["gateway-ui-password".into()])).collect();
    let input = Some(format!("{password}\n"));
    let (ok, out, err) = match conn::call(inst, serve::Work::Job(argv.clone()), input.clone()) {
        Ok((_, r)) => (r.code == Some(0), r.out, r.err),
        Err(conn::Fail::Err(e)) => return Err(e),
        Err(conn::Fail::PerCall) => job_with_input(inst, &argv, input.as_deref())?,
    };
    job_answer(ok, &out, &err)
}

/// Test the server's gateway connection to SENTIENT (the agent's
/// `gateway-test`; it prints nothing of the credentials).
pub fn gateway_test(inst: &Instance, id: Option<&str>) -> Result<String, String> {
    let argv: Vec<String> = std::iter::once("--json".to_string()).chain(crate::gateways::one(id, vec!["gateway-test".into()])).collect();
    let (ok, out, err) = match conn::call(inst, serve::Work::Job(argv.clone()), None) {
        Ok((_, r)) => (r.code == Some(0), r.out, r.err),
        Err(conn::Fail::Err(e)) => return Err(e),
        Err(conn::Fail::PerCall) => job_with_input(inst, &argv, None)?,
    };
    job_answer(ok, &out, &err)
}

/// The account's home folder on the server.
pub fn home(inst: &Instance) -> Result<String, String> {
    if is_windows(inst) {
        return Ok(win::ps(inst, "$env:USERPROFILE")?.trim().to_string());
    }
    Ok(run(inst, "printf %s \"$HOME\"", None)?.trim().to_string())
}

pub fn backups(inst: &Instance) -> Result<RemoteBackups, String> {
    // Development aid: canned backups (screens).
    #[cfg(debug_assertions)]
    if let Some(t) = std::env::var_os("SPM_DEBUG_REMOTE_BACKUPS") {
        return serde_json::from_str(&t.to_string_lossy()).map_err(|e| e.to_string());
    }
    read_json(inst, "backups-json")
}

/// Check one of the server's backups (its agent reads it through and
/// remembers the result, each part's too).
pub fn backup_check(inst: &Instance, path: &str) -> Result<(), String> {
    spm_job(inst, &format!("backup-verify {}", job_arg(path)?)).map(|_| ())
}

/// What one of the server's backups holds (the Details dialog).
pub fn backup_details(inst: &Instance, path: &str) -> Result<crate::backups::Details, String> {
    read_json(inst, &format!("backup-details {}", job_arg(path)?))
}

/// A path or name for a job's command line: one argument, quoted for the
/// server's shell (a quote in it is refused, never stripped).
fn job_arg(a: &str) -> Result<String, String> {
    if a.contains(['\'', '"', '\n']) {
        return Err(format!("{a} has a quote in it; pick a folder without one."));
    }
    Ok(format!("'{a}'"))
}

/// Where each store keeps its data on the server, its disks and the old
/// copies kept (crate::movedata there).
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn movedata_overview(inst: &Instance) -> Result<sentient_installer_core::distro::move_data::Overview, String> {
    read_json(inst, "movedata-json")
}

/// A folder on the server checked for a store.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn movedata_check(inst: &Instance, store: sentient_installer_core::distro::move_data::Store, path: &str) -> Result<sentient_installer_core::distro::move_data::Check, String> {
    read_json(inst, &format!("movedata-check {} {}", store.as_str(), job_arg(path)?))
}

/// How long the moves would take, measured on the server's disks.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn movedata_estimate(inst: &Instance, moves: &[sentient_installer_core::distro::move_data::Move]) -> Result<sentient_installer_core::distro::move_data::Estimate, String> {
    read_json(inst, &format!("movedata-estimate {}", job_arg(&crate::movedata::moves_arg(moves))?))
}

/// Ask the move running on the server to stop and put everything back.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn movedata_cancel(inst: &Instance) -> Result<(), String> {
    spm_job(inst, "move-data-cancel").map(|_| ())
}

/// The backup folder chooser on the server (crate::backups::dir_list there).
pub fn dir_list(inst: &Instance, path: &str) -> Result<crate::backups::DirList, String> {
    #[cfg(debug_assertions)]
    if let Some(secs) = std::env::var("SPM_DEBUG_REMOTE_SLOW").ok().and_then(|s| s.parse::<u64>().ok()) {
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }
    #[cfg(debug_assertions)]
    if let Some(l) = debug_dirs(path) {
        return l;
    }
    read_json(inst, &format!("dir-list {}", job_arg(path)?))
}

/// Screens: canned folders, a JSON object of path → DirList
/// (SPM_DEBUG_REMOTE_DIRS names the file); a path missing there fails.
#[cfg(debug_assertions)]
fn debug_dirs(path: &str) -> Option<Result<crate::backups::DirList, String>> {
    let file = std::env::var_os("SPM_DEBUG_REMOTE_DIRS")?;
    let all: std::collections::HashMap<String, crate::backups::DirList> = serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()?;
    Some(all.get(path).cloned().ok_or_else(|| format!("{path} cannot be opened: No such file or directory")))
}

/// Make the folder `name` in `path` on the server; the new folder, listed.
pub fn dir_mkdir(inst: &Instance, path: &str, name: &str) -> Result<crate::backups::DirList, String> {
    read_json(inst, &format!("dir-mkdir {} {}", job_arg(path)?, job_arg(name)?))
}

/// Make the folder writable for the backup job on the server (as root).
pub fn dir_make_writable(inst: &Instance, path: &str) -> Result<crate::backups::DirList, String> {
    read_json(inst, &format!("dir-make-writable {}", job_arg(path)?))
}

/// The server's processor, memory and disk now (the top bar while it is
/// open). No administrator rights needed.
pub fn monitor(inst: &Instance) -> Result<crate::sysmon::Monitor, String> {
    // Development aid: a canned reading (screens).
    #[cfg(debug_assertions)]
    if let Some(t) = std::env::var_os("SPM_DEBUG_REMOTE_MONITOR") {
        return serde_json::from_str(&t.to_string_lossy()).map_err(|e| e.to_string());
    }
    let out = if is_windows(inst) { spm_job(inst, "monitor-json")? } else { run(inst, &format!("{} [ -x $A ] || A=\"{USER_SPM}\"; \"$A\" --job monitor-json", pick_system_agent()), None)? };
    let line = out.lines().rev().find(|l| l.trim_start().starts_with('{')).ok_or("no reading")?;
    serde_json::from_str(line).map_err(|e| e.to_string())
}

/// Shell text that prints the job running on the server, if one is: a
/// systemd unit (`spm-job-<id>.service`) or a per-user one (`user-job-<id>`).
fn running_script() -> String {
    format!("systemctl list-units --type=service --state=running --no-legend --plain 'spm-job-*' 2>/dev/null | head -1; for f in \"{USER_JOBS}\"/*.pid; do [ -e \"$f\" ] && kill -0 \"$(cat \"$f\")\" 2>/dev/null && basename \"$f\" .pid | sed 's/^/user-job-/'; done 2>/dev/null | head -1")
}

/// The id of the job running on the server, if one is.
pub fn running_job(inst: &Instance) -> Option<String> {
    if is_windows(inst) {
        return win::running_job(inst);
    }
    running_of(&run(inst, &running_script(), None).ok()?)
}

/// The job id in [`running_script`]'s answer (a systemd unit's line, or a
/// per-user job's name).
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub(crate) fn running_of(out: &str) -> Option<String> {
    let w = out.split_whitespace().next()?;
    w.strip_prefix("spm-job-").and_then(|w| w.strip_suffix(".service")).or_else(|| w.strip_prefix("user-job-")).map(str::to_string)
}

/// A job's id: the time it starts, and `-<tag>` when it has one.
pub(crate) fn job_id(at: chrono::DateTime<chrono::Utc>, tag: Option<&str>) -> String {
    let id = at.format("%Y%m%d%H%M%S").to_string();
    match tag {
        Some(t) => format!("{id}-{t}"),
        None => id,
    }
}

/// Windows servers whose SENTIENT runs in Docker in the operator's own WSL
/// distro (instance id -> distro), from their last status. WSL distros
/// belong to one Windows account, so jobs for these must not run as SYSTEM.
static USER_DISTRO: std::sync::Mutex<Option<HashMap<String, String>>> = std::sync::Mutex::new(None);

fn remember_user_distro(inst: &Instance, distro: Option<&str>) {
    let mut m = USER_DISTRO.lock().unwrap_or_else(|e| e.into_inner());
    let m = m.get_or_insert_with(HashMap::new);
    match distro {
        Some(d) => {
            m.insert(inst.id.clone(), d.to_string());
        }
        None => {
            m.remove(&inst.id);
        }
    }
}

fn user_distro(inst: &Instance) -> Option<String> {
    USER_DISTRO.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&inst.id).cloned())
}

/// How a job runs on a Windows server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinRun {
    /// A scheduled task as SYSTEM: survives a dropped connection.
    System,
    /// A scheduled task as the connecting account (signed in: its desktop
    /// session; otherwise without one, S4U): sees that account's WSL
    /// distros and survives a dropped connection.
    UserTask,
    /// In the connection's own session, as the connecting account: always
    /// sees its WSL distros, but stops if the connection drops. Short jobs.
    InSession,
}

/// Jobs that look into or act on the operator's WSL distros. Short ones
/// (finding and adding, start/stop) run in the session; long ones (update,
/// backup, take-over, uninstall) as a task of the connecting account.
pub fn win_run_for(args: &[&str], user_distro: bool) -> WinRun {
    let job = args.first().copied().unwrap_or("");
    let looks = matches!(job, "add-if-one" | "add-existing" | "find-existing" | "takeover-plan" | "takeover-check-password");
    if looks {
        return WinRun::InSession;
    }
    if !user_distro {
        return WinRun::System;
    }
    match job {
        "control" | "service" | "logs" | "repair" => WinRun::InSession,
        _ => WinRun::UserTask,
    }
}

/// Start `--job <args>` on the server, detached from this connection.
/// Returns the job's id; its progress goes to a file [`follow`] reads.
pub fn start_job(inst: &Instance, args: &[&str]) -> Result<String, String> {
    start_job_as(inst, args, None)
}

/// Whether the agent that does `inst`'s jobs knows the cancel file
/// (after a [`deploy`] that went well).
pub fn knows_cancel(inst: &Instance) -> bool {
    !matches!(reuse::found(&inst.id), Some(i) if reuse::usable(&inst.id, &i.info) && !i.info.cancel)
}

/// [`start_job`] for an update that can be cancelled from here until its
/// point of no return: this thread's token then reaches it (a file beside
/// its log), and [`follow`] learns when it is too late.
pub fn start_cancellable(inst: &Instance, args: &[&str]) -> Result<String, String> {
    use sentient_installer_core::cancel;
    let Some(token) = cancel::current() else { return start_job(inst, args) };
    cancel::check()?;
    let id = start_with(inst, args, None, true)?;
    let (inst, job) = (inst.clone(), id.clone());
    token.when_requested(move || {
        if is_windows(&inst) {
            win::cancel_job(&inst, &job)
        } else {
            sudo_run(&inst, &format!("[ -e {REMOTE_JOBS}/{job}.log ] && touch {REMOTE_JOBS}/{job}.cancel"), None)
                .or_else(|_| run(&inst, &format!("touch \"{USER_JOBS}/{job}.cancel\""), None))
                .map(|_| ())
        }
        .is_ok()
    });
    Ok(id)
}

/// [`start_job`], its id ending in `-<tag>`: a window opened later knows
/// from the running job's id what it is (crate::remote::install::JOB_TAG).
pub fn start_job_as(inst: &Instance, args: &[&str], tag: Option<&str>) -> Result<String, String> {
    start_with(inst, args, tag, false)
}

fn start_with(inst: &Instance, args: &[&str], tag: Option<&str>, cancel: bool) -> Result<String, String> {
    let args = &with_delta_setting(args, sentient_installer_core::delta::enabled(), reuse::other_version(&inst.id))[..];
    let id = job_id(chrono::Utc::now(), tag);
    let file = |dir: &str| format!("{}{dir}{id}.cancel", sentient_installer_core::cancel::FILE_ARG);
    let windows = cancel.then(|| file(&format!("{}\\", win::JOBS)));
    let linux = cancel.then(|| file(&format!("{REMOTE_JOBS}/")));
    // Beside its log, in the folder that job starts in.
    let own = cancel.then(|| file("./"));
    if is_windows(inst) {
        let args = &args.iter().copied().chain(windows.as_deref()).collect::<Vec<_>>()[..];
        let how = win_run_for(args, user_distro(inst).is_some());
        return win::start_job(inst, &id, args, how).map(|_| id);
    }
    // One job at a time on a server.
    let busy = run(inst, &running_script(), None).unwrap_or_default();
    if !busy.trim().is_empty() {
        return Err(t!("Another job is still running on this server. Wait until it ends.").into());
    }
    let system = run(inst, &format!("{} [ -x $A ] && echo \"$A\" || echo no", pick_system_agent()), None)?.trim().to_string();
    let last = if system != "no" { &linux } else { &own };
    let quoted: Vec<String> = args.iter().copied().chain(last.as_deref()).map(|a| format!("'{}'", a.replace('\'', ""))).collect();
    if system != "no" {
        sudo_run(
            inst,
            &format!(
                "mkdir -p {REMOTE_JOBS} && systemd-run --unit=spm-job-{id} --collect --property=StandardOutput=file:{REMOTE_JOBS}/{id}.log --property=StandardError=file:{REMOTE_JOBS}/{id}.err /bin/sh -c \"{system} --job --json {} && echo 0 > {REMOTE_JOBS}/{id}.code || echo 1 > {REMOTE_JOBS}/{id}.code\"",
                quoted.join(" ")
            ),
            None,
        )?;
    } else {
        // The per-user agent: detached from the connection with setsid; its
        // process id marks it running.
        run(
            inst,
            &format!(
                "mkdir -p \"{USER_JOBS}\" && cd \"{USER_JOBS}\" && (setsid nohup sh -c \"\\\"{USER_SPM}\\\" --job --json {} && echo 0 > {id}.code || echo 1 > {id}.code\" > {id}.log 2> {id}.err < /dev/null & echo $! > {id}.pid)",
                quoted.join(" ")
            ),
            None,
        )?;
    }
    Ok(id)
}

/// An update job's arguments with delta updates off as set here
/// (sentient_installer_core::delta::OFF_ARG): the server does the download.
/// `older`: a Platform Manager of another version is used there, which may
/// take the argument for one more gateway in gateway-update-each.
fn with_delta_setting<'a>(args: &[&'a str], enabled: bool, older: bool) -> Vec<&'a str> {
    let mut args = args.to_vec();
    let update = match args.first() {
        Some(&"gateway-one") => args.get(2) == Some(&"gateway-update"),
        Some(&"gateway-update-each") => !older,
        Some(job) => matches!(*job, "update" | "gateway-update"),
        None => false,
    };
    if update && !enabled {
        args.push(sentient_installer_core::delta::OFF_ARG);
    }
    args
}

/// How a job ended, from its exit code file and the end of its standard
/// error (`<code>\n@@ERR\n<lines>`): Ok for 0 or no code (a job started
/// by an older Platform Manager has none), else its last error line.
pub(crate) fn ended_as(out: &str) -> Result<(), String> {
    let (code, err) = out.split_once("@@ERR").unwrap_or((out, ""));
    let code = code.trim();
    if code.is_empty() || code == "0" {
        return Ok(());
    }
    let why = err.lines().map(|l| l.trim().trim_start_matches("✗ ").trim()).filter(|l| !l.is_empty()).last().map(str::to_string);
    Err(why.unwrap_or_else(|| t!("The job stopped (exit code {code}).", code = code)))
}

/// Follow a job's progress until it ends, reconnecting when the connection
/// drops (the job keeps running there). Blocking.
pub fn follow(inst: &Instance, id: &str, sink: &ProgressFn) -> Result<(), String> {
    let sink = &sentient_installer_core::cancel::watch(&watch_needs_pg_admin(inst, sink));
    if is_windows(inst) {
        return win::follow(inst, id, sink);
    }
    let mut seen = 0usize;
    let mut drops = 0u32;
    loop {
        let mut child = ssh(inst, &format!("L={REMOTE_JOBS}/{id}.log; [ -e $L ] || L=\"{USER_JOBS}/{id}.log\"; tail -n +{} -F \"$L\" 2>/dev/null & TP=$!; while systemctl is-active --quiet spm-job-{id} 2>/dev/null || kill -0 \"$(cat \"{USER_JOBS}/{id}.pid\" 2>/dev/null)\" 2>/dev/null; do sleep 2; done; sleep 2; kill $TP 2>/dev/null; echo '@@END'", seen + 1), None)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| t!("start ssh: {error}", error = e))?;
        let stdout = child.stdout.take().expect("piped");
        let mut ended = false;
        let mut failure: Option<String> = None;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if line == "@@END" {
                ended = true;
                break;
            }
            seen += 1;
            match serde_json::from_str::<Progress>(&line) {
                Ok(Progress::Error { message }) => failure = Some(message),
                Ok(p) => sink(p),
                Err(_) => sink(Progress::Log { line }),
            }
        }
        let _ = child.wait();
        if ended {
            return match failure {
                Some(e) => Err(e),
                // No Error line: how it ended (an agent from before failures
                // were answered as JSON, or one that was killed or crashed).
                None => match run(inst, &format!("cat {REMOTE_JOBS}/{id}.code 2>/dev/null || cat \"{USER_JOBS}/{id}.code\" 2>/dev/null; echo @@ERR; tail -n 20 {REMOTE_JOBS}/{id}.err 2>/dev/null || tail -n 20 \"{USER_JOBS}/{id}.err\" 2>/dev/null"), None) {
                    Ok(out) => ended_as(&out),
                    Err(_) => Ok(()),
                },
            };
        }
        drops += 1;
        sink(Progress::Log { line: format!("The connection to {} was lost; the job keeps running there. Reconnecting…", inst.name) });
        std::thread::sleep(std::time::Duration::from_secs((2 * drops as u64).min(30)));
    }
}

/// add-if-one found one native SENTIENT that needs the PostgreSQL admin
/// password (its `@@NEEDS-PG-ADMIN` line), per instance id, until the
/// window that followed the job takes it ([`take_needs_pg_admin`]).
static NEEDS_PG: Mutex<Option<HashMap<String, crate::adopt::NeedsPgAdmin>>> = Mutex::new(None);

/// `sink`, with add-if-one's marker line taken out and remembered for
/// this instance (the log shows a plain line instead).
fn watch_needs_pg_admin(inst: &Instance, sink: &ProgressFn) -> ProgressFn {
    let (id, inner) = (inst.id.clone(), sink.clone());
    NEEDS_PG.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).remove(&id);
    std::sync::Arc::new(move |p| {
        let ask = match &p {
            Progress::Log { line } => crate::adopt::parse_needs_pg_admin(line),
            _ => None,
        };
        match ask {
            Some(ask) => {
                NEEDS_PG.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(id.clone(), ask);
                inner(Progress::Log { line: "Adding it needs the PostgreSQL admin (postgres) password.".into() });
            }
            None => inner(p),
        }
    })
}

/// The PostgreSQL admin password the last followed job on `id` asked for
/// (once).
pub fn take_needs_pg_admin(id: &str) -> Option<crate::adopt::NeedsPgAdmin> {
    NEEDS_PG.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.remove(id))
}

/// Add the native SENTIENT on the server: `add-existing --native`, with
/// the PostgreSQL admin password as one line on the job's standard input
/// (`--pg-admin-password-stdin`), never on a command line, in a file or in
/// a log; None lets the server set a new one. It runs as the connecting
/// account in the connection's session (WinRun::InSession on Windows), as
/// root on Linux, and waits for the end (a few seconds of checks). Ok: what
/// the server said it did; Err: its message (a wrong password says so).
pub fn add_existing_native(inst: &Instance, pg_admin: Option<&str>) -> Result<String, String> {
    let mut argv: Vec<String> = ["--json", "add-existing", "--native"].iter().map(|a| a.to_string()).collect();
    if pg_admin.is_some() {
        argv.push("--pg-admin-password-stdin".into());
    }
    let input = pg_admin.map(|p| format!("{p}\n"));
    let (ok, out, err) = match conn::call(inst, serve::Work::Job(argv.clone()), input.clone()) {
        Ok((_, r)) => (r.code == Some(0), r.out, r.err),
        Err(conn::Fail::Err(e)) => return Err(e),
        Err(conn::Fail::PerCall) => job_with_input(inst, &argv, input.as_deref())?,
    };
    job_answer(ok, &out, &err)
}

/// `--job <argv>` with `input` on its standard input, over its own ssh
/// call (an agent without serve mode).
fn job_with_input(inst: &Instance, argv: &[String], input: Option<&str>) -> Result<(bool, String, String), String> {
    use std::io::Write as _;
    let (mut c, sudo_pw) = if is_windows(inst) {
        use base64::Engine as _;
        let exe = win::exe(inst)?;
        let args: Vec<String> = argv.iter().map(|a| format!("'{}'", a.replace('\'', "''"))).collect();
        // PowerShell reads the line and pipes it to the agent: it never
        // appears on a command line.
        let script = format!(
            "$ProgressPreference='SilentlyContinue'; [Console]::InputEncoding = New-Object System.Text.UTF8Encoding $false; $OutputEncoding = New-Object System.Text.UTF8Encoding $false; \
             $l = [Console]::In.ReadLine(); $l | & '{}' --job {} 2>&1 | ForEach-Object {{ \"$_\" }}; exit $LASTEXITCODE",
            exe.replace('\'', "''"),
            args.join(" ")
        );
        let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let enc = base64::engine::general_purpose::STANDARD.encode(utf16);
        (ssh(inst, &format!("powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {enc}"), None), None)
    } else {
        let pw = sudo_password(inst);
        let quoted: Vec<String> = argv.iter().map(|a| a.replace('\'', "")).collect();
        (ssh(inst, &agent_cmd(inst, &format!("--job {}", quoted.join(" ")), pw.is_some()), None), pw)
    };
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| t!("start ssh: {error}", error = e))?;
    if let Some(mut s) = child.stdin.take() {
        // sudo reads its password line first; the job reads the next one.
        if let Some(pw) = &sudo_pw {
            let _ = writeln!(s, "{pw}");
        }
        let _ = s.write_all(input.unwrap_or("\n").as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    Ok((out.status.success(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string()))
}

/// A `--json` job's answer: its Error line (or a failed exit) as Err, its
/// Done line (or its last log line) as Ok.
fn job_answer(ok: bool, out: &str, err: &str) -> Result<String, String> {
    let mut done = None;
    let mut last = None;
    for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match serde_json::from_str::<Progress>(line) {
            Ok(Progress::Error { message }) => return Err(message),
            Ok(Progress::Done { message }) => done = Some(message),
            Ok(Progress::Log { line }) => last = Some(line),
            Ok(_) => {}
            Err(_) => last = Some(line.to_string()),
        }
    }
    match (ok, done) {
        (true, Some(m)) => Ok(m),
        (true, None) => Ok(last.unwrap_or_else(|| t!("Added.").into())),
        (false, _) => {
            let e = clean_stderr(err);
            Err(if !e.is_empty() { explain(&e).unwrap_or(e) } else { last.unwrap_or_else(|| t!("The server did not say why.").into()) })
        }
    }
}

/// The last lines of SENTIENT's log on the server.
pub fn logs(inst: &Instance, lines: u32) -> Result<String, String> {
    spm_job(inst, &format!("logs {lines}"))
}

/// Which gateway's log: read only, so an older agent that passes it over
/// does no harm.
fn log_gateway(source: crate::logsource::Source, id: Option<&str>) -> String {
    match id.filter(|_| source == crate::logsource::Source::Gateway) {
        Some(id) => format!(" --gateway {}", plain_id(id)),
        None => String::new(),
    }
}

/// One log source on the server: the last `lines`, or since midnight with
/// `today` (crate::logsource).
pub fn logs_from(inst: &Instance, source: crate::logsource::Source, gateway: Option<&str>, lines: u32, today: bool) -> Result<String, String> {
    #[cfg(debug_assertions)]
    if let Some(t) = std::env::var_os("SPM_DEBUG_REMOTE_LOGS") {
        return std::fs::read_to_string(std::path::Path::new(&t).join(format!("{}.log", source.key()))).map_err(|_| t!("Could not read the {source} log.", source = source.label()));
    }
    spm_job(inst, &format!("logs {lines} --source {}{}{}", source.key(), log_gateway(source, gateway), if today { " --today" } else { "" }))
}

/// Follow a server's log ([`crate::logfollow`] there, `--job logs-follow`):
/// each new line goes to `emit` (false from it: stop) as the server writes
/// it, over the open connection, until `going` says no. Err: it cannot be
/// followed this way (no connection, an older agent) or the follow ended;
/// the Logs page then reads again every few seconds.
pub fn logs_follow(inst: &Instance, source: crate::logsource::Source, gateway: Option<&str>, emit: &mut dyn FnMut(&str) -> bool, going: &dyn Fn() -> bool) -> Result<(), String> {
    let mut args = vec!["logs-follow".to_string(), "--source".into(), source.key().into()];
    if let Some(id) = gateway.filter(|_| source == crate::logsource::Source::Gateway) {
        args.extend(["--gateway".into(), id.to_string()]);
    }
    let mut st = match conn::stream(inst, args) {
        Ok(st) => st,
        Err(conn::Fail::PerCall) => return Err(t!("The server's agent does not follow logs.").into()),
        Err(conn::Fail::Err(e)) => return Err(e),
    };
    loop {
        if !going() {
            st.cancel();
            return Ok(());
        }
        match st.lines.recv_timeout(std::time::Duration::from_millis(250)) {
            Ok(r) => match r.line {
                Some(l) => {
                    if !emit(&l) {
                        st.cancel();
                        return Ok(());
                    }
                }
                // Its last answer: it ended there.
                None => return Err(if r.err.trim().is_empty() { t!("The server stopped following the log.").into() } else { r.err.trim().to_string() }),
            },
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(t!("The connection to the server was lost.").into()),
        }
    }
}

/// A whole log written gzipped to a temporary file on the server for
/// download (`logs-file`): (its path there, log bytes, file bytes).
pub fn logs_file(inst: &Instance, source: crate::logsource::Source, gateway: Option<&str>, lines: u32, today: bool) -> Result<(String, u64, u64), String> {
    let out = spm_job(inst, &format!("logs-file {lines} --source {}{}{}", source.key(), log_gateway(source, gateway), if today { " --today" } else { "" }))?;
    let v: serde_json::Value = out.lines().rev().find_map(|l| serde_json::from_str(l.trim()).ok()).ok_or(t!("The server did not say where it saved the log."))?;
    let path = v["path"].as_str().ok_or(t!("The server did not say where it saved the log."))?.to_string();
    Ok((path, v["bytes"].as_u64().unwrap_or(0), v["packed"].as_u64().unwrap_or(0)))
}

/// Delete the temporary file [`logs_file`] made (only such a file).
pub fn logs_file_remove(inst: &Instance, path: &str) {
    let _ = spm_job(inst, &format!("logs-file-remove '{}'", path.replace('\'', "")));
}

/// ClickHouse parts set aside on the server.
pub fn ch_detached(inst: &Instance) -> Result<Vec<crate::dbstatus::DetachedPart>, String> {
    read_json(inst, "ch-detached")
}

/// Restore (attach) or delete parts set aside: the agent's lines, one per part.
pub fn ch_parts(inst: &Instance, attach: bool, parts: &[(String, String)]) -> Result<String, String> {
    let args: Vec<String> = parts.iter().flat_map(|(t, p)| [t.clone(), p.clone()]).collect();
    spm_job(inst, &format!("{} {}", if attach { "ch-attach" } else { "ch-drop" }, args.join(" ")))
}

/// One part of a live reading of the server (crate::stats::Part). An agent
/// from before the parts answers the whole reading.
pub fn stats_live_part(inst: &Instance, part: crate::stats::Part) -> Result<crate::stats::Sample, String> {
    #[cfg(debug_assertions)]
    if let Some(d) = std::env::var_os("SPM_DEBUG_STATS") {
        return crate::stats::debug_part(std::path::Path::new(&d), part);
    }
    read_json(inst, &format!("stats-live {}", part.arg()))
}

/// The server's statistics history of the last `secs` seconds.
pub fn stats_history(inst: &Instance, secs: i64) -> Result<Vec<crate::stats::Sample>, String> {
    #[cfg(debug_assertions)]
    if let Some(d) = std::env::var_os("SPM_DEBUG_STATS") {
        return Ok(crate::stats::debug_history(std::path::Path::new(&d), secs));
    }
    read_json(inst, &format!("stats-history {secs}"))
}

/// The log sources the server has.
pub fn log_sources(inst: &Instance) -> Result<Vec<crate::logsource::Source>, String> {
    #[cfg(debug_assertions)]
    if std::env::var_os("SPM_DEBUG_REMOTE_LOGS").is_some() {
        return Ok(vec![crate::logsource::Source::Sentient, crate::logsource::Source::Database, crate::logsource::Source::ClickHouse]);
    }
    read_json(inst, "logs 0 --sources")
}

/// Is there a file at `path` on the server (a certificate or key for
/// Platform settings)? Looks only; nothing is read.
pub fn file_exists(inst: &Instance, path: &str) -> Result<bool, String> {
    if is_windows(inst) {
        return Ok(win::ps(inst, &format!("Test-Path -PathType Leaf '{}'", path.replace('\'', "''")))?.trim() == "True");
    }
    let quoted = format!("'{}'", path.replace('\'', "'\\''"));
    Ok(run(inst, &format!("test -f {quoted} && echo yes || echo no"), None)?.trim() == "yes")
}

/// The server runs Windows.
pub fn is_windows(inst: &Instance) -> bool {
    inst.os == Os::Windows || inst.detected.as_ref().is_some_and(|d| d.os == Os::Windows)
}

/// Run `--job <job>` with the server's Platform Manager as administrator
/// and return what it printed.
fn spm_job(inst: &Instance, job: &str) -> Result<String, String> {
    let r = if is_windows(inst) {
        win::job(inst, job)
    } else {
        agent_run(inst, &format!("--job {job}"))
    };
    let r = rights_answer(inst, r);
    // An agent that does not know the job answers with its usage text: that
    // text goes to the activity log, the pages say the agent is out of date.
    r.map_err(|e| {
        if e.contains("usage: --job") || e.contains("Unknown job") {
            crate::maintenance_ops::log_line(&format!("{}: the agent does not know \"{job}\" (out of date)", inst.name));
            // An installed Platform Manager in use: Update agent sets up
            // this version's own beside it.
            if reuse::found(&inst.id).is_some() {
                reuse::refuse(&inst.id);
            }
            AGENT_OLD.to_string()
        } else {
            e
        }
    })
}

/// Run `--job <job>` with the server's Platform Manager as administrator
/// and return what it printed (the Server card, crate::manager::server_card).
pub fn agent_job(inst: &Instance, job: &str) -> Result<String, String> {
    spm_job(inst, job)
}

/// What taking the server's SENTIENT over would do (crate::manager::takeover),
/// with a compose file picked on the server.
pub fn takeover_plan(inst: &Instance, compose: Option<&str>) -> Result<sentient_installer_core::distro::adopt::TakeOverPlan, String> {
    // Screens and click tests: a canned plan; "old" answers as an old agent
    // until the agent was updated (deploy, below), "sudo" as well but the
    // update needs sudo's password.
    #[cfg(debug_assertions)]
    if let Ok(kind) = std::env::var("SPM_DEBUG_REMOTE_TAKEOVER") {
        if (kind == "old" || kind == "sudo") && !DEBUG_AGENT_UPDATED.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(AGENT_OLD.into());
        }
        return Ok(debug_plan(compose));
    }
    let job = match compose {
        Some(c) => format!("takeover-plan --compose '{}'", c.replace('\'', "")),
        None => "takeover-plan".into(),
    };
    let out = spm_job(inst, &job)?;
    if out.lines().any(|l| l.trim() == "null") {
        return Err(NOT_ADDED.into());
    }
    let line = out.lines().rev().find(|l| l.trim_start().starts_with('{')).ok_or(t!("The server's Platform Manager gave no plan."))?;
    serde_json::from_str(line).map_err(|e| t!("unexpected answer from the server: {error}", error = e))
}

/// The plan, updating an agent too old to answer it first (the same update
/// as the Status page's Update agent), then asking again.
pub fn takeover_plan_updating(inst: &Instance, compose: Option<&str>) -> Result<sentient_installer_core::distro::adopt::TakeOverPlan, String> {
    let sink: ProgressFn = std::sync::Arc::new(|_| {});
    after_agent_update(|| takeover_plan(inst, compose), || deploy(inst, &sink))
}

/// Ask; when the agent is too old for it, update the agent and ask once more.
pub(crate) fn after_agent_update<T>(mut ask: impl FnMut() -> Result<T, String>, update: impl FnOnce() -> Result<(), String>) -> Result<T, String> {
    match ask() {
        Err(e) if e == AGENT_OLD => {
            update().map_err(|e| {
                let (head, details) = split_failure(&e);
                failed(&t!("The server agent is out of date and could not be updated first: {reason}", reason = head), details.as_deref().unwrap_or(""))
            })?;
            ask()
        }
        r => r,
    }
}

/// A password for the server's agent, in a file only the account reads
/// (never on a command line); the agent removes it when it read it.
pub fn put_secret_file(inst: &Instance, text: &str) -> Result<String, String> {
    let file = format!("{}/.spm-db-pw-{}", home(inst)?.trim_end_matches('/'), chrono::Utc::now().timestamp_millis());
    put_text(inst, &file, text)?;
    Ok(file)
}

/// Whether the server's PostgreSQL takes `password` (the takeover dialog).
pub fn check_takeover_password(inst: &Instance, ch: bool, password: &str) -> Result<(), String> {
    let file = put_secret_file(inst, password)?;
    let r = spm_job(inst, &format!("takeover-check-password{} --db-password-file '{}'", if ch { " --clickhouse" } else { "" }, file.replace('\'', ""))).map(|_| ());
    remove_file(inst, &file);
    r
}

/// One call to SENTIENT's licence functions on the server, made there by
/// its agent (crate::licence::agent_job). The request (it may hold the
/// sign-in password or token) goes on the agent's standard input
/// (`--request-stdin`), never on its command line, where the server's
/// process list would show it. An older agent that does not know the flag
/// gets it in a file only the account reads, removed once read (by the
/// agent, and by this in case it never ran).
pub fn licence_api(inst: &Instance, req: &crate::licence::Request) -> Result<crate::licence::Reply, String> {
    let text = serde_json::to_string(req).map_err(|e| e.to_string())?;
    let answer = |out: &str| -> Result<crate::licence::Reply, String> {
        let line = out.lines().rev().find(|l| l.trim_start().starts_with('{')).ok_or_else(|| no_answer(out))?;
        serde_json::from_str(line).map_err(|e| t!("unexpected answer from the server: {error}", error = e))
    };
    match job_on_stdin(inst, &licence_stdin_args(), &format!("{text}\n")) {
        Ok(out) => return answer(&out),
        Err(e) if e != AGENT_OLD => return Err(e),
        Err(_) => {}
    }
    let file = format!("{}/.spm-licence-{}", home(inst)?.trim_end_matches('/'), chrono::Utc::now().timestamp_millis());
    put_text(inst, &file, &text)?;
    let out = spm_job(inst, &format!("licence-api --request-file '{}'", file.replace('\'', "")));
    remove_file(inst, &file);
    answer(&out?)
}

/// The agent's arguments for a licence call: the request itself goes on
/// its standard input.
pub(crate) fn licence_stdin_args() -> Vec<String> {
    vec!["licence-api".into(), "--request-stdin".into()]
}

/// `--job <argv>` with `input` on the agent's standard input (over the open
/// connection, else its own ssh call), as administrator where jobs run so:
/// what it printed, or its error in plain words. A job the agent does not
/// know is [`AGENT_OLD`].
fn job_on_stdin(inst: &Instance, argv: &[String], input: &str) -> Result<String, String> {
    let r = match conn::call(inst, serve::Work::Job(argv.to_vec()), Some(input.to_string())) {
        Ok((_, r)) if r.code == Some(0) => Ok(r.out),
        Ok((peer, r)) => Err(agent_failure(inst, !peer.root && inst.user != "root", || sudo_password(inst).is_some(), r.err.trim())),
        Err(conn::Fail::Err(e)) => Err(e),
        Err(conn::Fail::PerCall) => {
            let (ok, out, err) = job_with_input(inst, argv, Some(input))?;
            if ok {
                Ok(out)
            } else {
                let user = err.contains(USER_MARK);
                let err = clean_stderr(&err.replace(USER_MARK, ""));
                Err(agent_failure(inst, user, || sudo_password(inst).is_some(), if err.is_empty() { out.trim() } else { err.trim() }))
            }
        }
    };
    rights_answer(inst, r).map_err(|e| if e.contains("usage: --job") || e.contains("Unknown job") { AGENT_OLD.to_string() } else { e })
}

// ---------------------------------------------------------------------------
// Install the gateway on the server (crate::manager::remote_pages)
// ---------------------------------------------------------------------------

/// How a gateway install runs it on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayInstall {
    Native,
    Docker,
    Windows,
}

/// The secrets of a gateway install: they travel on the agent's standard
/// input (`gateway-install-secrets`) and are written only on the server.
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct GatewaySecrets {
    pub token: String,
    #[serde(default)]
    pub ui_password: String,
    /// Not secret, and with them because a name has spaces: the gateway's
    /// name and its local page's port (`gateway-add`).
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub page_port: Option<u16>,
}

/// Never printed: a log line or a panic message must not carry them.
impl std::fmt::Debug for GatewaySecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GatewaySecrets { .. }")
    }
}

/// The install job's arguments: what the command line may carry (the
/// platform's host and port, the release), never a secret ([`GatewaySecrets`]
/// went ahead on standard input, `--staged` takes them there).
/// On Linux a job of its own name (`gateway-add`): an agent too old for a
/// gateway beside others refuses it, where it would replace the one there.
pub fn gateway_install_args(host: &str, port: u16, version: &str, how: GatewayInstall) -> Vec<String> {
    let job = if how == GatewayInstall::Windows { "gateway-install" } else { "gateway-add" };
    let mut a = vec![job.to_string(), host.to_string(), port.to_string()];
    if how == GatewayInstall::Native {
        a.push("--native".into());
    }
    if !version.is_empty() {
        a.push("--version".into());
        a.push(version.to_string());
    }
    a.push("--staged".into());
    a
}

/// A gateway job's arguments with a file at hand for the release.
pub fn from_gateway_file(mut args: Vec<String>, file: Option<&Path>) -> Vec<String> {
    if let Some(f) = file {
        if let Some(i) = args.iter().position(|a| a == "--version") {
            args.drain(i..(i + 2).min(args.len()));
        }
        args.extend(["--file".to_string(), f.display().to_string()]);
    }
    args
}

/// What a gateway file copied to a server is called there: the job it is for
/// removes it (crate::headless).
pub const GATEWAY_FILE: &str = ".spm-gateway-file-";

/// `args` with the gateway file they name (`--file <path here>`) copied to
/// the server and named as it is there; others as they are. Blocking, with
/// progress. The copy is read and checked again by the job.
pub fn with_gateway_file(inst: &Instance, mut args: Vec<String>, sink: &ProgressFn) -> Result<Vec<String>, String> {
    let Some(i) = args.iter().position(|a| a == "--file").map(|i| i + 1).filter(|i| *i < args.len()) else { return Ok(args) };
    let local = PathBuf::from(&args[i]);
    let size = std::fs::metadata(&local).map_err(|e| format!("{} could not be read: {e}", local.display()))?.len();
    let sep = if is_windows(inst) { "\\" } else { "/" };
    // The package managers and Windows go by the ending.
    let name = local.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let ending = [".deb", ".rpm", ".pkg.tar.zst", ".exe", ".tar.gz", ".tar"].into_iter().find(|e| name.ends_with(e)).unwrap_or(".bin");
    let there = format!("{}{sep}{GATEWAY_FILE}{}{ending}", home(inst)?.trim_end_matches(['/', '\\']), chrono::Utc::now().timestamp_millis());
    sink(Progress::Step { name: GATEWAY_FILE_STEP.into() });
    sink(Progress::Log { line: format!("{} ({})", local.display(), sentient_installer_core::size::label(size)) });
    let put = with_progress(inst, &there, &|sent| sink(Progress::Percent { value: sent as f32 / size.max(1) as f32 }), || sftp_put(inst, &local, &sftp_path(inst, &there)));
    let whole = put.and_then(|()| if remote_size(inst, &there) == size { Ok(()) } else { Err("The file did not reach the server whole.".to_string()) });
    if let Err(e) = whole {
        remove_file(inst, &there);
        return Err(e);
    }
    args[i] = there;
    Ok(args)
}

pub const GATEWAY_FILE_STEP: &str = "Copying the gateway file to the server";

/// Install the gateway on the server: the secrets on the agent's standard
/// input first (kept there in a file only root reads; on Windows only SYSTEM
/// and the Administrators), then the install as a job of its own (the
/// gateway's package or Docker on Linux, its installer on
/// Windows), followed to its end. Blocking.
pub fn gateway_install(inst: &Instance, args: Vec<String>, secrets: GatewaySecrets, sink: &ProgressFn) -> Result<(), String> {
    let args = with_gateway_file(inst, args, sink)?;
    sink(Progress::Step { name: "Sending the access token".into() });
    let line = serde_json::to_string(&secrets).map_err(|e| e.to_string())?;
    drop(secrets);
    job_on_stdin(inst, &["--json".to_string(), "gateway-install-secrets".to_string()], &format!("{line}\n"))?;
    drop(line);
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    start_job(inst, &a).and_then(|id| follow(inst, &id, sink))
}

/// Whether a migration could start on the server now (crate::migration::
/// preflight). An older agent checks this itself when the migration starts.
pub fn migrate_preflight(inst: &Instance) -> Result<(), String> {
    match spm_job(inst, "migrate-preflight") {
        Ok(_) => Ok(()),
        Err(e) if e == AGENT_OLD => Ok(()),
        Err(e) => Err(e),
    }
}

/// The agent on the server answered a job it does not know: it is older
/// than this Platform Manager. Pages show one notice with Update agent.
pub const AGENT_OLD: &str = "The agent on this server is out of date.";

/// Delete a file on the server (the settings file after applying).
pub fn remove_file(inst: &Instance, path: &str) {
    let _ = if is_windows(inst) {
        win::ps(inst, &format!("Remove-Item -Force -ErrorAction SilentlyContinue '{}'", path.replace('\'', "''")))
    } else {
        run(inst, &format!("rm -f '{}'", path.replace('\'', "")), None)
    };
}

/// An error in two parts: a plain headline, and the technical details the
/// screen shows behind "Show details" (crate::manager::instances).
/// A job's failure as a plain headline and its technical details: split at
/// DETAILS, or, for a raw command error, a plain headline with the raw text
/// as the details.
pub fn split_failure(m: &str) -> (String, Option<String>) {
    if let Some((h, d)) = m.split_once(DETAILS) {
        return (h.to_string(), Some(d.to_string()));
    }
    // Long but written as sentences (a step's own explanation, ending with a
    // full stop) stays whole; long raw output gets a headline.
    let sentences = m.trim_end().ends_with('.') && m.lines().count() == 1;
    let raw = m.contains("docker ") || m.contains("exit status") || m.contains("exited") || m.lines().count() > 2 || (m.len() > 200 && !sentences);
    if !raw {
        return (m.to_string(), None);
    }
    let headline = if m.contains("no such file") || m.contains("not found") && m.contains(".yml") {
        t!("A compose file SENTIENT's stack needs is missing.")
    } else if m.contains("permission denied") || m.contains("Permission denied") {
        t!("The server refused the action: not enough rights.")
    } else {
        t!("The action did not finish on the server.")
    };
    (headline.to_string(), Some(m.to_string()))
}

pub fn failed(headline: &str, details: &str) -> String {
    if details.trim().is_empty() { headline.to_string() } else { format!("{headline}{DETAILS}{}", details.trim()) }
}

/// Where [`failed`] splits the headline from the details.
pub const DETAILS: &str = "\n\nDetails: ";

/// A server's processor, for its Linux agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    X86_64,
    Aarch64,
}

/// The system a server agent is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum System {
    Linux(Arch),
    Windows,
}

impl System {
    /// How the messages name it.
    pub fn label(self) -> &'static str {
        match self {
            System::Linux(Arch::X86_64) => "Linux (x86_64)",
            System::Linux(Arch::Aarch64) => "Linux (ARM64)",
            System::Windows => "Windows",
        }
    }
}

/// The agent's file name for a server's system (as the release publishes it).
pub fn agent_name(system: System) -> &'static str {
    match system {
        System::Linux(Arch::X86_64) => "sentient-platform-manager-agent-linux-x86_64",
        System::Linux(Arch::Aarch64) => "sentient-platform-manager-agent-linux-aarch64",
        System::Windows => "sentient-platform-manager-agent-windows-x86_64.exe",
    }
}

/// Why no server agent could be had for a system: this package does not
/// carry it, and the download (the fallback, for published releases) did
/// not give one either. Its text names the cause and what to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoAgent {
    /// This version is not a published release (a test or local build).
    NotPublished { system: System, version: String },
    /// The release is published without this system's agent.
    NotInRelease { system: System, version: String },
    /// The download failed (no connection, the release site refused…).
    Download { system: System, version: String, error: String },
    /// What was downloaded does not match its published checksum.
    Checksum { system: System, version: String },
}

impl std::fmt::Display for NoAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let fix = |s: &System| t!("Install the Platform Manager on that computer, or use a Platform Manager package that includes the {system} agent.", system = s.label());
        let text = match self {
            NoAgent::NotPublished { system, version } => t!(
                "This package has no {system} agent, and this build ({version}) is not a published release, so none can be downloaded. {fix}",
                system = system.label(),
                version = version,
                fix = fix(system)
            ),
            NoAgent::NotInRelease { system, version } => t!("This package has no {system} agent, and the published release {version} has none either. {fix}", system = system.label(), version = version, fix = fix(system)),
            NoAgent::Download { system, version, .. } => t!(
                "This package has no {system} agent, and the one published with {version} could not be downloaded. Check this computer's internet connection and try again. {fix}",
                system = system.label(),
                version = version,
                fix = fix(system)
            ),
            NoAgent::Checksum { system, version } => t!(
                "This package has no {system} agent, and the one downloaded for {version} does not match its published checksum, so it was not used. Try again. {fix}",
                system = system.label(),
                version = version,
                fix = fix(system)
            ),
        };
        f.write_str(&text)
    }
}

impl NoAgent {
    /// The message with the technical details behind "Show details".
    pub fn message(&self) -> String {
        let details = match self {
            NoAgent::Download { error, .. } => error.clone(),
            NoAgent::NotPublished { system, version } | NoAgent::NotInRelease { system, version } | NoAgent::Checksum { system, version } => {
                format!("{} for Platform Manager {version}", agent_name(*system))
            }
        };
        failed(&self.to_string(), &details)
    }
}

/// The agent this build carries for `system` (build.rs).
fn embedded_agent(system: System) -> Option<&'static [u8]> {
    match system {
        System::Linux(Arch::X86_64) => embedded::LINUX,
        System::Linux(Arch::Aarch64) => embedded::LINUX_AARCH64,
        System::Windows => embedded::WINDOWS,
    }
}

/// The server agent for a system (Linux static, with no desktop
/// libraries; Windows): the one beside the program (`agents/`), else the one
/// this program carries, else, for a published release, the one published
/// with this version, checked against its SHA-256.
fn agent_file(system: System, sink: &ProgressFn) -> Result<PathBuf, String> {
    let name = agent_name(system);
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = std::env::var_os("SPM_AGENT_DIR") {
        dirs.push(PathBuf::from(d));
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
        dirs.push(dir.join("agents"));
        dirs.push(dir.join("..").join("lib").join("sentient-platform-manager").join("agents"));
    }
    if let Some(found) = dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file()) {
        return Ok(found);
    }
    // Carried inside this program: written out once per version.
    if let Some(bytes) = embedded_agent(system) {
        return write_out(name, bytes);
    }
    #[cfg(debug_assertions)]
    if std::env::var_os("SPM_DEBUG_NO_DOWNLOAD").is_some() {
        return Err(NoAgent::NotPublished { system, version: crate::updates::manager_version().to_string() }.message());
    }
    released_agent(system, sink).map_err(|e| e.message())
}

/// The agents this program carries, each written out (`--job agents`).
pub fn carried_agents() -> Vec<(System, Result<Option<PathBuf>, String>)> {
    [System::Linux(Arch::X86_64), System::Linux(Arch::Aarch64), System::Windows]
        .into_iter()
        .map(|s| (s, embedded_agent(s).map(|b| write_out(agent_name(s), b)).transpose()))
        .collect()
}

/// This program as the computer itself can run it, when it runs as a
/// Flatpak: the host cannot start a file inside the sandbox (/app), and the
/// GUI build is linked against the Flatpak runtime's libraries. The static
/// server agent it carries is the same job code and runs anywhere, so the
/// root helper (`pkexec <agent> --root-session`) and root jobs
/// (`<agent> --job ...`) use it, written out under prefs_dir, a folder the
/// host sees at the same path. None outside a Flatpak.
pub fn host_self() -> Option<PathBuf> {
    if !sentient_installer_core::host::in_flatpak() {
        return None;
    }
    let system = if cfg!(target_arch = "aarch64") { System::Linux(Arch::Aarch64) } else { System::Linux(Arch::X86_64) };
    let file = write_out(agent_name(system), embedded_agent(system)?).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).ok()?;
    }
    Some(file)
}

/// Write a carried agent out (crate::updates::prefs_dir/remote-builds), once
/// per version and build.
fn write_out(name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let dir = crate::updates::prefs_dir().join("remote-builds");
    let file = dir.join(format!("{}-{}-{name}", crate::updates::manager_version(), crate::updates::build_commit()));
    if std::fs::metadata(&file).map(|m| m.len() as usize).ok() != Some(bytes.len()) {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        std::fs::write(&file, bytes).map_err(|e| format!("write {}: {e}", file.display()))?;
    }
    Ok(file)
}

/// The agents this build carries (build.rs).
mod embedded {
    include!(concat!(env!("OUT_DIR"), "/agents.rs"));
}

/// The agent published with this Platform Manager's version.
fn released_agent(system: System, sink: &ProgressFn) -> Result<PathBuf, NoAgent> {
    use sentient_installer_core::releases;
    let name = agent_name(system);
    let version = crate::updates::manager_version().to_string();
    let download = |error: String| NoAgent::Download { system, version: version.clone(), error };
    let dir = crate::updates::prefs_dir().join("remote-builds");
    std::fs::create_dir_all(&dir).map_err(|e| download(e.to_string()))?;
    sink(Progress::Step { name: format!("Getting the server agent of Platform Manager {version}") });
    let all = releases::fetch(releases::MANAGER_REPO).map_err(download)?;
    let r = all
        .iter()
        .find(|r| releases::is_manager(r) && releases::manager_version_of(r) == version)
        .ok_or_else(|| NoAgent::NotPublished { system, version: version.clone() })?;
    let asset = r.assets.iter().find(|a| a.name == name).ok_or_else(|| NoAgent::NotInRelease { system, version: version.clone() })?;
    let sha = crate::updates::published_sha256(r, asset).ok_or_else(|| NoAgent::Checksum { system, version: version.clone() })?;
    let file = dir.join(format!("{version}-{name}"));
    let ok = |f: &Path| sentient_installer_core::manifest::sha256_file(f).is_ok_and(|h| h.eq_ignore_ascii_case(&sha));
    if !ok(&file) {
        let resp = sentient_installer_core::net::agent()
            .get(&asset.browser_download_url)
            .set("User-Agent", "SENTIENT-Platform-Manager")
            .call()
            .map_err(|e| download(format!("download {name}: {e}")))?;
        let mut out = std::fs::File::create(&file).map_err(|e| download(e.to_string()))?;
        std::io::copy(&mut resp.into_reader(), &mut out).map_err(|e| download(format!("download {name}: {e}")))?;
        if !ok(&file) {
            let _ = std::fs::remove_file(&file);
            return Err(NoAgent::Checksum { system, version });
        }
    }
    Ok(file)
}


/// Windows servers: OpenSSH Server, commands in PowerShell, the Platform
/// Manager under ProgramData, jobs as scheduled tasks running as SYSTEM
/// (they outlive the connection), progress in a file polled from here.
mod win {
    use super::*;

    pub const DIR: &str = r"C:\ProgramData\SENTIENT\Platform Manager\remote";
    pub const EXE: &str = r"C:\ProgramData\SENTIENT\Platform Manager\remote\sentient-platform-manager.exe";
    pub(super) const JOBS: &str = r"C:\ProgramData\SENTIENT\Platform Manager\remote\jobs";

    /// The running job `id` is to stop, if it still can
    /// (sentient_installer_core::cancel).
    pub fn cancel_job(inst: &Instance, id: &str) -> Result<(), String> {
        ps(inst, &format!("Set-Content -Encoding ascii '{JOBS}\\{id}.cancel' ''")).map(|_| ())
    }

    /// The program each Windows instance's jobs run with, as last resolved
    /// (crate::remote::resolve): this Platform Manager's own copy at EXE,
    /// or the installed one.
    static AGENT_EXE: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

    pub fn set_exe(id: &str, agent: &Agent) {
        let exe = match agent {
            Agent::Own => EXE.to_string(),
            Agent::Installed(path) => path.clone(),
        };
        AGENT_EXE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(id.to_string(), exe);
    }

    /// The program to run jobs with (resolved once, then remembered).
    pub fn exe(inst: &Instance) -> Result<String, String> {
        let known = AGENT_EXE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&inst.id).cloned());
        match known {
            Some(exe) => Ok(exe),
            None => resolve(inst).map(|a| match a {
                Agent::Own => EXE.to_string(),
                Agent::Installed(path) => path,
            }),
        }
    }

    /// Look for this Platform Manager's own agent, else an installed
    /// Platform Manager, and ask that one what it is (one connection).
    pub fn probe(inst: &Instance) -> Result<reuse::Probe, String> {
        let out = ps(
            inst,
            &format!(
                "if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole('Administrators')) {{ '@@NOTADMIN'; exit 0 }}; \
                 if (Test-Path -PathType Leaf '{EXE}') {{ '@@OWN' }} else {{ {}; \
                 if ($i) {{ '@@INSTALLED ' + $i; & $i --job agent-info 2>&1 | ForEach-Object {{ \"$_\" }} }} else {{ '@@NONE' }} }}; exit 0",
                reuse::windows_find_script()
            ),
        )?;
        if out.lines().any(|l| l.trim() == "@@NOTADMIN") || not_elevated(&out) {
            return Err(not_admin(inst));
        }
        Ok(reuse::parse_probe(&out))
    }

    /// Run a PowerShell script on the server (encoded, so no quoting
    /// passes through cmd).
    pub fn ps(inst: &Instance, script: &str) -> Result<String, String> {
        // Over the open connection (its agent starts PowerShell there).
        match conn::call(inst, serve::Work::Ps(winshell::encode(script)), None) {
            Ok((_, r)) => return run_answer(r.code == Some(0), r.out, &r.err),
            Err(conn::Fail::Err(e)) => return Err(e),
            Err(conn::Fail::PerCall) => {}
        }
        // The same line in cmd and in PowerShell (the server's DefaultShell).
        run(inst, &winshell::encoded(script), None)
    }

    /// [`ps`] with `input` on PowerShell's standard input (a secret goes
    /// there, never into the script, which is on the command line).
    pub fn ps_with_input(inst: &Instance, script: &str, input: &str) -> Result<String, String> {
        match conn::call(inst, serve::Work::Ps(winshell::encode(script)), Some(input.to_string())) {
            Ok((_, r)) => return run_answer(r.code == Some(0), r.out, &r.err),
            Err(conn::Fail::Err(e)) => return Err(e),
            Err(conn::Fail::PerCall) => {}
        }
        let mut c = ssh(inst, &winshell::encoded(script), None);
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().map_err(|e| t!("start ssh: {error}", error = e))?;
        if let Some(mut s) = child.stdin.take() {
            use std::io::Write as _;
            let _ = s.write_all(input.as_bytes());
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        signin::ended(&inst.id, out.status.code(), &String::from_utf8_lossy(&out.stderr));
        run_answer(out.status.success(), String::from_utf8_lossy(&out.stdout).to_string(), &String::from_utf8_lossy(&out.stderr))
    }

    /// `--job <job>` with the agent: over the open connection (its agent is
    /// this Platform Manager's own, at EXE), else through PowerShell, piped
    /// so it waits for a windowed build too, with its errors in the output.
    pub fn job(inst: &Instance, job: &str) -> Result<String, String> {
        if let Some(argv) = conn::split_args(job) {
            match conn::call(inst, serve::Work::Job(argv), None) {
                Ok((_, r)) if r.code == Some(0) => return Ok(format!("{}{}", r.out, r.err)),
                Ok((_, r)) => return Err(if r.err.trim().is_empty() { r.out } else { r.err }),
                Err(conn::Fail::Err(e)) => return Err(e),
                Err(conn::Fail::PerCall) => {}
            }
        }
        exe(inst).and_then(|exe| ps(inst, &format!("& '{}' --job {job} 2>&1 | ForEach-Object {{ \"$_\" }}", exe.replace('\'', "''"))))
    }

    pub fn deploy(inst: &Instance, sink: &ProgressFn) -> Result<(), String> {
        let file = agent_file(System::Windows, sink)?;
        let want = sentient_installer_core::manifest::sha256_file(&file)?;
        let have = ps(inst, &format!("if (Test-Path '{EXE}') {{ (Get-FileHash -Algorithm SHA256 '{EXE}').Hash }}")).unwrap_or_default();
        if have.trim().eq_ignore_ascii_case(&want) {
            sink(Progress::Log { line: "The Platform Manager on the server is up to date.".into() });
            return Ok(());
        }
        sink(Progress::Step { name: "Copying the Platform Manager to the server".into() });
        ps(inst, &format!("New-Item -ItemType Directory -Force '{JOBS}' | Out-Null"))?;
        let upload = format!("{DIR}\\upload.exe");
        let sftp_path = format!("/{}", upload.replace('\\', "/"));
        // A leftover upload is used when it is this build, else replaced.
        let staged = ps(inst, &format!("if (Test-Path '{upload}') {{ (Get-FileHash -Algorithm SHA256 '{upload}').Hash }}")).unwrap_or_default();
        if !staged.trim().eq_ignore_ascii_case(&want) {
            let _ = ps(inst, &format!("Remove-Item -Force -ErrorAction SilentlyContinue '{upload}'"));
            super::sftp_copy(inst, &file, &sftp_path).map_err(|e| super::failed(t!("The agent could not be copied to the server. Nothing on the server was changed."), &e))?;
        }
        let got = ps(inst, &format!("if (Test-Path '{upload}') {{ (Get-FileHash -Algorithm SHA256 '{upload}').Hash }}"))?;
        if !got.trim().eq_ignore_ascii_case(&want) {
            // Another copy (another window) may have put this build in
            // place meanwhile: then it is up to date, not a failure.
            let now = ps(inst, &format!("if (Test-Path '{EXE}') {{ (Get-FileHash -Algorithm SHA256 '{EXE}').Hash }}")).unwrap_or_default();
            if now.trim().eq_ignore_ascii_case(&want) {
                sink(Progress::Log { line: "The Platform Manager on the server is up to date.".into() });
                return Ok(());
            }
            let _ = ps(inst, &format!("Remove-Item -Force -ErrorAction SilentlyContinue '{upload}'"));
            return Err(t!("The copy on the server does not match (checksum); nothing was replaced. Try again.").into());
        }
        // Windows PowerShell 5.1's Move-Item -Force does not replace a file
        // ("Cannot create a file when that file already exists"): the old
        // agent is renamed aside (a running exe can be), the new one moved
        // in, the old one put back on a failure, and removed when it can be
        // (a running one stays until the next deploy removes it).
        let put = ps(inst, &replace_script(&upload, EXE)).map_err(|e| super::failed(t!("The agent could not be put in place. The agent there is unchanged."), &e))?;
        if !put.lines().any(|l| l.trim().eq_ignore_ascii_case(&want)) {
            return Err(super::failed(t!("The agent put in place does not match (checksum). Try again."), put.trim()));
        }
        set_exe(&inst.id, &Agent::Own);
        // The connection's agent is the old one (or none): made again.
        conn::close(&inst.id);
        if reuse::found(&inst.id).is_some() {
            sink(Progress::Log { line: format!("This version's agent is set up beside the Platform Manager installed on the server, at {EXE}; the installed one is not changed.") });
        }
        Ok(())
    }

    /// PowerShell that puts `from` in place of `to` on Windows PowerShell
    /// 5.1 and later, then prints the new file's SHA-256.
    pub(crate) fn replace_script(from: &str, to: &str) -> String {
        let (f, t) = (from.replace('\'', "''"), to.replace('\'', "''"));
        format!(
            "$ErrorActionPreference='Stop'; $f='{f}'; $t='{t}'; \
             Get-ChildItem -Force -ErrorAction SilentlyContinue -Path ($t + '.old*') | Remove-Item -Force -ErrorAction SilentlyContinue; \
             $o = $null; \
             try {{ \
               if (Test-Path -LiteralPath $t -PathType Leaf) {{ $o = $t + '.old-' + [DateTime]::UtcNow.Ticks; Rename-Item -LiteralPath $t -NewName (Split-Path -Leaf $o) }}; \
               Move-Item -LiteralPath $f -Destination $t \
             }} catch {{ \
               $m = $_.Exception.Message; \
               if ($o -and (Test-Path -LiteralPath $o) -and -not (Test-Path -LiteralPath $t)) {{ Rename-Item -LiteralPath $o -NewName (Split-Path -Leaf $t) }}; \
               [Console]::Error.WriteLine($m); exit 1 \
             }}; \
             if ($o) {{ Remove-Item -Force -ErrorAction SilentlyContinue -LiteralPath $o }}; \
             (Get-FileHash -Algorithm SHA256 -LiteralPath $t).Hash"
        )
    }

    pub fn status(inst: &Instance) -> Result<RemoteStatus, String> {
        resolve(inst)?;
        let out = job(inst, "status-json").or_else(|e| if not_elevated(&e) { Ok(e) } else { Err(e) })?;
        if not_elevated(&out) {
            return Err(not_admin(inst));
        }
        let line = out.lines().rev().find(|l| l.trim_start().starts_with('{')).ok_or(t!("The server's Platform Manager gave no status."))?;
        let mut st: RemoteStatus = serde_json::from_str(line).map_err(|e| t!("unexpected status from the server: {error}", error = e))?;
        st.running_job = running_job(inst);
        super::remember_user_distro(inst, st.wsl_distro.as_deref());
        Ok(st)
    }

    pub fn running_job(inst: &Instance) -> Option<String> {
        let out = ps(inst, "Get-ScheduledTask -TaskName 'spm-job-*' -ErrorAction SilentlyContinue | Where-Object State -eq 'Running' | Select-Object -First 1 -ExpandProperty TaskName").ok()?;
        out.trim().strip_prefix("spm-job-").map(str::to_string)
    }

    /// Jobs run in the connection's session ([`super::WinRun::InSession`]):
    /// None while running, then how the call itself ended (the job's own
    /// result is in its log).
    static IN_SESSION: Mutex<Option<HashMap<String, Option<Result<(), String>>>>> = Mutex::new(None);

    fn in_session_state(id: &str) -> Option<Option<Result<(), String>>> {
        IN_SESSION.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(id).cloned())
    }

    fn set_in_session(id: &str, state: Option<Result<(), String>>) {
        IN_SESSION.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(id.to_string(), state);
    }

    /// A job's arguments for cmd.exe and PowerShell alike: each in double
    /// quotes, any quote in it dropped (hosts, ports, versions and paths
    /// never carry one; a secret never comes here, it goes on standard input).
    pub(crate) fn job_args(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| format!("\"{}\"", a.replace(['"', '\''], ""))).collect()
    }

    /// The scheduled task's cmd.exe argument: the agent with `--job --json`
    /// and the job's arguments, its output to the job's files.
    pub(crate) fn task_cmdline(exe: &str, id: &str, args: &[&str]) -> String {
        format!("/c \"\"{exe}\" --job --json {} > \"{JOBS}\\{id}.log\" 2> \"{JOBS}\\{id}.err\"\"", job_args(args).join(" "))
    }

    pub fn start_job(inst: &Instance, id: &str, args: &[&str], how: super::WinRun) -> Result<(), String> {
        let quoted = job_args(args);
        let exe = exe(inst)?;
        if how == super::WinRun::InSession {
            // As the connecting account, in this connection's session: the
            // only place its WSL distros are certain to be visible. The
            // progress file is the same; `.user` marks it, `.done` ends it.
            let busy = ps(
                inst,
                &format!(
                    "New-Item -ItemType Directory -Force '{JOBS}' | Out-Null; \
                     if (Get-ScheduledTask -TaskName 'spm-job-*' -ErrorAction SilentlyContinue | Where-Object State -eq 'Running') {{ 'BUSY'; exit }}; \
                     Remove-Item -Force -ErrorAction SilentlyContinue '{JOBS}\\{id}.done'; Set-Content -Encoding ascii '{JOBS}\\{id}.user' ''; 'READY'"
                ),
            )?;
            if busy.contains("BUSY") {
                return Err(t!("Another job is still running on this server. Wait until it ends.").into());
            }
            if !busy.contains("READY") {
                return Err(t!("The job did not start on the server: {error}", error = busy.trim()));
            }
            let script = format!(
                "& '{}' --job --json {} > '{JOBS}\\{id}.log' 2> '{JOBS}\\{id}.err'; Set-Content -Encoding ascii '{JOBS}\\{id}.done' \"$LASTEXITCODE\"",
                exe.replace('\'', "''"),
                quoted.join(" ")
            );
            set_in_session(id, None);
            let (inst, id) = (inst.clone(), id.to_string());
            std::thread::spawn(move || {
                let r = ps(&inst, &script).map(|_| ());
                set_in_session(&id, Some(r));
            });
            return Ok(());
        }
        let cmdline = task_cmdline(&exe, id, args);
        // SYSTEM, or the connecting account: with its desktop session when
        // it is signed in there, else S4U (no password stored).
        let principal = match how {
            super::WinRun::UserTask => {
                "$u = [Security.Principal.WindowsIdentity]::GetCurrent().Name; \
                 $signed = Get-CimInstance Win32_Process -Filter \"Name='explorer.exe'\" -ErrorAction SilentlyContinue | \
                   Where-Object { $o = Invoke-CimMethod -InputObject $_ -MethodName GetOwner; \"$($o.Domain)\\$($o.User)\" -eq $u }; \
                 $lt = if ($signed) { 'Interactive' } else { 'S4U' }; \
                 $p = New-ScheduledTaskPrincipal -UserId $u -LogonType $lt -RunLevel Highest;"
            }
            _ => "$p = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest;",
        };
        let script = format!(
            "New-Item -ItemType Directory -Force '{JOBS}' | Out-Null; \
             if (Get-ScheduledTask -TaskName 'spm-job-*' -ErrorAction SilentlyContinue | Where-Object State -eq 'Running') {{ 'BUSY'; exit }}; \
             $a = New-ScheduledTaskAction -Execute 'cmd.exe' -Argument '{}'; \
             {principal} \
             $s = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries; \
             Register-ScheduledTask -TaskName 'spm-job-{id}' -Action $a -Principal $p -Settings $s -Force | Out-Null; \
             Start-ScheduledTask -TaskName 'spm-job-{id}'; 'STARTED'",
            cmdline.replace('\'', "''")
        );
        let out = ps(inst, &script)?;
        if out.contains("BUSY") {
            return Err(t!("Another job is still running on this server. Wait until it ends.").into());
        }
        if !out.contains("STARTED") {
            return Err(t!("The job did not start on the server: {error}", error = out.trim()));
        }
        Ok(())
    }

    /// Poll the job's progress file until its task stops; a dropped
    /// connection only delays the next poll.
    pub fn follow(inst: &Instance, id: &str, sink: &ProgressFn) -> Result<(), String> {
        let mut seen = 0usize;
        let mut failure: Option<String> = None;
        let mut drops = 0u32;
        let read = |skip: usize| {
            ps(
                inst,
                &format!(
                    "$f='{JOBS}\\{id}.log'; if (Test-Path $f) {{ Get-Content -Encoding UTF8 $f | Select-Object -Skip {skip} }}; \
                     $t = Get-ScheduledTask -TaskName 'spm-job-{id}' -ErrorAction SilentlyContinue; \
                     $u = (Test-Path '{JOBS}\\{id}.user') -and -not (Test-Path '{JOBS}\\{id}.done'); \
                     if (($t -and $t.State -eq 'Running') -or $u) {{ '@@RUNNING' }} else {{ '@@END' }}"
                ),
            )
        };
        loop {
            match read(seen) {
                Ok(out) => {
                    drops = 0;
                    let mut ended = false;
                    for line in out.lines() {
                        match line.trim_end() {
                            "@@RUNNING" => {}
                            "@@END" => ended = true,
                            l => {
                                seen += 1;
                                match serde_json::from_str::<Progress>(l) {
                                    Ok(Progress::Error { message }) => failure = Some(message),
                                    Ok(p) => sink(p),
                                    Err(_) => sink(Progress::Log { line: l.to_string() }),
                                }
                            }
                        }
                    }
                    // A job run in the session whose call ended without its
                    // end marker (the connection dropped): it stopped there.
                    if !ended {
                        if let Some(Some(Err(e))) = in_session_state(id) {
                            failure.get_or_insert(t!(
                                "The job ran in the connection's session and stopped when the connection to {name} ended: {error}",
                                name = inst.name,
                                error = e
                            ));
                            ended = true;
                        }
                    }
                    if ended {
                        // What it wrote between the read and the end.
                        if let Ok(rest) = read(seen) {
                            for l in rest.lines().filter(|l| !l.starts_with("@@")) {
                                match serde_json::from_str::<Progress>(l) {
                                    Ok(Progress::Error { message }) => failure = Some(message),
                                    Ok(p) => sink(p),
                                    Err(_) => sink(Progress::Log { line: l.to_string() }),
                                }
                            }
                        }
                        // No Error line: how it ended (its exit code, the end of its errors).
                        if failure.is_none() {
                            if let Ok(out) = ps(inst, &format!("if (Test-Path '{JOBS}\\{id}.done') {{ Get-Content '{JOBS}\\{id}.done' }}; '@@ERR'; if (Test-Path '{JOBS}\\{id}.err') {{ Get-Content -Tail 20 '{JOBS}\\{id}.err' }}")) {
                                if let Err(e) = super::ended_as(&out) {
                                    failure = Some(e);
                                }
                            }
                        }
                        let _ = ps(
                            inst,
                            &format!(
                                "Unregister-ScheduledTask -TaskName 'spm-job-{id}' -Confirm:$false -ErrorAction SilentlyContinue; \
                                 Remove-Item -Force -ErrorAction SilentlyContinue '{JOBS}\\{id}.user', '{JOBS}\\{id}.done'"
                            ),
                        );
                        return match failure {
                            Some(e) => Err(e),
                            None => Ok(()),
                        };
                    }
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
                Err(_) => {
                    drops += 1;
                    sink(Progress::Log { line: format!("The connection to {} was lost; the job keeps running there. Reconnecting…", inst.name) });
                    std::thread::sleep(std::time::Duration::from_secs((2 * drops as u64).min(30)));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {

    /// What detect reads on a server: Debian 12's answer, as the throwaway
    /// spm-e2e-debian-12 container gave it, and Alpine's (musl on standard error).
    #[test]
    fn detect_reads_the_servers_c_library() {
        use sentient_installer_core::glibc::Libc;
        let debian = "Linux x86_64\ndebian|Debian GNU/Linux 12 (bookworm)\nnone\n\nldd (Debian GLIBC 2.36-9+deb12u14) 2.36\nCopyright (C) 2022 Free Software Foundation, Inc.\nThis is free software; see the source for copying conditions.  There is NO\n";
        let d = super::parse_unix_detect(debian).unwrap();
        assert_eq!((d.distro.as_str(), d.os_name.as_str(), d.install.as_str()), ("debian", "Debian GNU/Linux 12 (bookworm)", ""));
        assert_eq!(d.libc, Libc::Glibc { version: "2.36".into() });
        let alpine = "Linux x86_64\nalpine|Alpine Linux v3.22\ndocker\n\nmusl libc (x86_64)\nVersion 1.2.5\nDynamic Program Loader\n";
        let a = super::parse_unix_detect(alpine).unwrap();
        assert_eq!((a.install.as_str(), a.libc), ("Docker", Libc::Musl { version: "1.2.5".into() }));
        // A record saved before the field reads as unknown.
        let old: super::Detected = serde_json::from_str(r#"{"os":"linux","os_name":"Debian","distro":"debian","arch":"x86_64","install":""}"#).unwrap();
        assert_eq!(old.libc, Libc::Unknown);
        assert!(super::parse_unix_detect("Windows_NT\n").is_none());
    }

    /// The gateway install's command line (the server's process list, the
    /// job's unit) carries the host, the port and the release, never the
    /// access token or the page's password: they go on standard input.
    #[test]
    fn the_gateway_install_argv_has_no_secret() {
        let token = "Xk7pQ2mW9rTzL4vB8nYd";
        let pw = "Page-Pw-2718";
        let secrets = super::GatewaySecrets { token: token.into(), ui_password: pw.into(), ..Default::default() };
        let argv = super::gateway_install_args("192.168.2.10", 1883, "4.16.2", GatewayInstall::Windows);
        assert_eq!(argv, vec!["gateway-install", "192.168.2.10", "1883", "--version", "4.16.2", "--staged"]);
        assert_eq!(super::gateway_install_args("192.168.2.10", 1883, "4.16.2", GatewayInstall::Native)[..4], ["gateway-add", "192.168.2.10", "1883", "--native"]);
        assert!(!super::gateway_install_args("a", 1883, "", GatewayInstall::Docker).contains(&"--native".to_string()));
        assert!(argv.iter().all(|a| !a.contains(token) && !a.contains(pw)), "{argv:?}");
        // The secrets themselves never print.
        assert!(!format!("{secrets:?}").contains(token) && !format!("{secrets:?}").contains(pw));
        // What goes on standard input round-trips on the agent's side.
        let line = serde_json::to_string(&secrets).unwrap();
        let back: super::GatewaySecrets = serde_json::from_str(&line).unwrap();
        assert_eq!((back.token.as_str(), back.ui_password.as_str()), (token, pw));
    }

    /// A licence call's request (a sign-in password in it) goes on the
    /// agent's standard input: the command line names only the flag, and
    /// this Platform Manager never sends the older inline form.
    #[test]
    fn the_licence_request_goes_on_stdin() {
        let argv = super::licence_stdin_args();
        assert_eq!(argv, vec!["licence-api", "--request-stdin"]);
        let src = include_str!("remote.rs");
        assert!(!src.contains(concat!("--request", "-b64")), "remote.rs still sends the request inline");
    }

    /// A file put on a Windows server: its text on PowerShell's standard
    /// input, not in the script on the command line.
    #[test]
    fn a_windows_file_is_written_from_stdin() {
        let script = super::windows_put_script("C:\\Users\\ops\\.spm-db-pw-1");
        assert!(script.contains("[Console]::In.ReadLine()") && script.contains("'C:\\Users\\ops\\.spm-db-pw-1'"), "{script}");
        assert!(!script.contains("FromBase64String('"));
    }

    /// A Windows server's SFTP path is handed to PowerShell without its
    /// leading slash (Remove-Item read "/C" as a drive).
    #[test]
    fn a_windows_sftp_path_loses_its_leading_slash() {
        assert_eq!(super::windows_path("/C:/Users/spmtest/Downloads/x"), "C:/Users/spmtest/Downloads/x");
        assert_eq!(super::windows_path("C:/Users/x"), "C:/Users/x");
        assert_eq!(super::windows_path("/home/ops/x"), "/home/ops/x");
        assert_eq!(super::windows_path("/C:/"), "C:/");
    }

    /// The trust step shows the ed25519 key when there is one, whatever
    /// order ssh-keyscan printed them in, and names that key's file.
    #[test]
    fn the_shown_host_key_is_the_strongest_and_its_file_matches() {
        let keys = "vm ecdsa-sha2-nistp256 AAAAE2\nvm ssh-rsa AAAAB3\nvm ssh-ed25519 AAAAC3\n";
        assert_eq!(super::shown_key(keys), Some("vm ssh-ed25519 AAAAC3"));
        assert_eq!(super::host_key_file(keys), "ssh_host_ed25519_key.pub");
        let keys = "vm ssh-rsa AAAAB3\nvm ecdsa-sha2-nistp256 AAAAE2\n";
        assert_eq!(super::host_key_file(keys), "ssh_host_ecdsa_key.pub");
        assert_eq!(super::host_key_file("vm ssh-rsa AAAAB3\n"), "ssh_host_rsa_key.pub");
    }

    use super::*;

    /// A server's job that printed no Error line ended as its exit code
    /// says: 0 or none (a job of an older Platform Manager) is success; any
    /// other is a failure with its last error line, never success.
    #[test]
    fn a_job_ends_as_its_exit_code_says() {
        assert_eq!(ended_as("0\n@@ERR\n"), Ok(()));
        assert_eq!(ended_as("@@ERR\nsomething\n"), Ok(()));
        assert_eq!(ended_as("1\n@@ERR\nwarning: x\n✗ docker stop gw failed.\n\n"), Err("docker stop gw failed.".into()));
        assert_eq!(ended_as("1\n@@ERR\n"), Err("The job stopped (exit code 1).".into()));
    }

    /// The built-in terminal's ssh: a terminal requested, and the kept
    /// password only in a variable for the askpass helper, never on the
    /// command line.
    #[test]
    fn the_terminal_ssh_never_carries_the_password_in_argv() {
        let secret = "Plant-Pw-3141";
        let inst = Instance { id: "term-pw".into(), name: "t".into(), color: PALETTE[0].into(), os: Os::Linux, host: "198.51.100.4".into(), port: 22, user: "ops".into(), auth: Auth::Password, key_file: None, key_has_passphrase: false, host_key: None, detected: None };
        SESSION.lock().unwrap().get_or_insert_with(HashMap::new).insert(inst.id.clone(), secret.into());
        if std::env::var_os("SPM_TEST_ASKPASS").is_none() {
            std::env::set_var("SPM_TEST_ASKPASS", "/usr/bin/true");
        }
        let (argv, env) = terminal_command(&inst, "exec /bin/sh");
        SESSION.lock().unwrap().as_mut().map(|m| m.remove(&inst.id));
        assert_eq!(&argv[..2], ["ssh", "-tt"]);
        assert!(argv.iter().all(|a| !a.contains(secret)), "{argv:?}");
        assert_eq!(argv.last().map(String::as_str), Some("exec /bin/sh"));
        assert!(argv.iter().any(|a| a == "PreferredAuthentications=password"), "{argv:?}");
        assert!(argv.iter().any(|a| a == "NumberOfPasswordPrompts=1"), "{argv:?}");
        assert!(env.iter().any(|(k, v)| k == "SPM_ASKPASS_VALUE" && v == secret));
        assert!(env.iter().any(|(k, v)| k == "SSH_ASKPASS_REQUIRE" && v == "force"));
    }

    #[test]
    fn a_json_jobs_answer_is_its_done_or_error_line() {
        let done = format!(
            "{}\n{}\n",
            serde_json::to_string(&Progress::Step { name: "Checking".into() }).unwrap(),
            serde_json::to_string(&Progress::Done { message: "Added: SENTIENT 4.3.0".into() }).unwrap()
        );
        assert_eq!(job_answer(true, &done, ""), Ok("Added: SENTIENT 4.3.0".into()));
        let wrong = serde_json::to_string(&Progress::Error { message: "The PostgreSQL admin (postgres) password you gave does not work.".into() }).unwrap();
        assert_eq!(job_answer(false, &wrong, ""), Err("The PostgreSQL admin (postgres) password you gave does not work.".into()));
        assert_eq!(job_answer(false, "", "boom"), Err("boom".into()));
        assert!(job_answer(false, "", "").is_err());
    }

    #[test]
    fn the_pg_admin_marker_is_taken_out_of_the_log_and_kept_once() {
        let inst = Instance { id: "srv-pg-marker".into(), name: "plant-b".into(), color: PALETTE[0].into(), os: Os::Windows, host: "203.0.113.20".into(), port: 22, user: "ops".into(), auth: Auth::Key, key_file: None, key_has_passphrase: false, host_key: None, detected: None };
        let seen: std::sync::Arc<Mutex<Vec<String>>> = Default::default();
        let s2 = seen.clone();
        let sink: ProgressFn = std::sync::Arc::new(move |p| {
            if let Progress::Log { line } = p {
                s2.lock().unwrap().push(line);
            }
        });
        let watched = watch_needs_pg_admin(&inst, &sink);
        watched(Progress::Log { line: "Looking".into() });
        watched(Progress::Log { line: "@@NEEDS-PG-ADMIN Windows services (SentientServer) | C:\\SENTIENT".into() });
        let lines = seen.lock().unwrap().clone();
        assert_eq!(lines[0], "Looking");
        assert!(!lines[1].contains("@@"));
        let ask = take_needs_pg_admin("srv-pg-marker").unwrap();
        assert_eq!(ask.kind, "Windows services (SentientServer)");
        assert_eq!(ask.location, "C:\\SENTIENT");
        assert_eq!(take_needs_pg_admin("srv-pg-marker"), None);
    }

    /// Delta updates off here: the server's update job is told so, and no
    /// other job.
    #[test]
    fn delta_updates_off_reach_the_servers_update_jobs() {
        let off = |args: &[&'static str]| with_delta_setting(args, false, false).last() == Some(&"--no-delta");
        assert!(off(&["update", "--latest"]));
        assert!(off(&["gateway-update", "4.23.2"]));
        assert!(off(&["gateway-one", "sentient-gateway", "gateway-update", "4.23.2"]));
        assert!(off(&["gateway-update-each", "4.23.2", "a", "b"]));
        assert!(!off(&["gateway-one", "sentient-gateway", "gateway-control", "stop"]));
        assert!(!off(&["control", "restart"]));
        assert_eq!(with_delta_setting(&["update", "--latest"], true, false), ["update", "--latest"]);
        // Another version there would read it as a gateway's name.
        assert_eq!(with_delta_setting(&["gateway-update-each", "4.23.2", "a"], false, true).len(), 3);
    }

    #[test]
    fn windows_jobs_for_a_user_wsl_distro_never_run_as_system() {
        // Finding and adding always look into the account's distros.
        for job in ["add-if-one", "add-existing", "find-existing", "takeover-plan"] {
            assert_eq!(win_run_for(&[job], false), WinRun::InSession, "{job}");
            assert_eq!(win_run_for(&[job], true), WinRun::InSession, "{job}");
        }
        // Without a user distro, jobs stay SYSTEM tasks (survive a drop).
        for job in ["update", "scheduled-backup", "control", "uninstall"] {
            assert_eq!(win_run_for(&[job], false), WinRun::System, "{job}");
        }
        // With one: short jobs in the session, long ones as the account's task.
        assert_eq!(win_run_for(&["control", "restart"], true), WinRun::InSession);
        assert_eq!(win_run_for(&["logs"], true), WinRun::InSession);
        for job in ["update", "scheduled-backup", "take-over-compose", "uninstall", "replace"] {
            assert_eq!(win_run_for(&[job], true), WinRun::UserTask, "{job}");
        }
        assert_eq!(win_run_for(&[], false), WinRun::System);
    }

    /// A gateway install on a Windows server: a scheduled task as SYSTEM (or
    /// the account's own task, elevated, beside its WSL distro), its cmd.exe
    /// line the agent with the host, port and release only, each quoted.
    #[test]
    fn the_windows_gateway_install_runs_as_a_task_with_no_secret() {
        let argv = gateway_install_args("192.168.2.10", 1883, "4.16.3", GatewayInstall::Windows);
        let a: Vec<&str> = argv.iter().map(String::as_str).collect();
        assert_eq!(win_run_for(&a, false), WinRun::System);
        assert_eq!(win_run_for(&a, true), WinRun::UserTask);
        assert_eq!(win_run_for(&["gateway-install-secrets"], false), WinRun::System);
        let line = win::task_cmdline(win::EXE, "20261119-101500", &a);
        assert_eq!(
            line,
            r#"/c ""C:\ProgramData\SENTIENT\Platform Manager\remote\sentient-platform-manager.exe" --job --json "gateway-install" "192.168.2.10" "1883" "--version" "4.16.3" "--staged" > "C:\ProgramData\SENTIENT\Platform Manager\remote\jobs\20261119-101500.log" 2> "C:\ProgramData\SENTIENT\Platform Manager\remote\jobs\20261119-101500.err"""#
        );
    }

    /// No argument closes its quotes early, for cmd.exe or PowerShell.
    #[test]
    fn windows_job_arguments_keep_their_quotes() {
        assert_eq!(win::job_args(&["a b", r#"x" & calc & ""#, "it's"]), vec![r#""a b""#, r#""x & calc & ""#, r#""its""#]);
    }

    #[test]
    fn stderr_noise_and_clixml_are_cleaned() {
        let raw = "** WARNING: connection is not using a post-quantum key exchange algorithm.\n** This session may be vulnerable to \"store now, decrypt later\" attacks.\n** The server may need to be upgraded. See https://openssh.com/pq.html\n#< CLIXML\n<Objs Version=\"1.1.0.1\" xmlns=\"http://schemas.microsoft.com/powershell/2004/04\"><Obj S=\"progress\" RefId=\"0\"><TN RefId=\"0\"><T>System.Management.Automation.PSCustomObject</T></TN></Obj><S S=\"Error\">Move-Item : Cannot create a file when that file already exists._x000D__x000A_</S><S S=\"Error\">At line:1 char:40_x000D__x000A_</S></Objs>";
        assert_eq!(clean_stderr(raw), "Move-Item : Cannot create a file when that file already exists.\nAt line:1 char:40");
        assert_eq!(clean_stderr("ssh: connect to host x port 22: Connection timed out\n"), "ssh: connect to host x port 22: Connection timed out");
    }

    #[test]
    fn the_windows_replace_renames_the_old_file_aside() {
        let s = win::replace_script(r"C:\d\upload.exe", r"C:\d\it's.exe");
        assert!(s.contains("Rename-Item -LiteralPath $t"));
        assert!(!s.contains("Move-Item -Force"));
        assert!(s.contains("$t='C:\\d\\it''s.exe'"));
        assert!(s.ends_with("(Get-FileHash -Algorithm SHA256 -LiteralPath $t).Hash"));
    }

    #[test]
    fn text_stays_readable_on_any_colour() {
        assert_eq!(text_on("#187074"), 0xffffff);
        assert_eq!(text_on("#6b4fa0"), 0xffffff);
        assert_eq!(text_on("#f5e663"), 0x1f2328);
        assert_eq!(parse_hex("#a1B2c3"), Some(0xa1b2c3));
        assert_eq!(parse_hex("red"), None);
    }

    /// Against a scratch sshd: SPM_TEST_SSH="host port user keyfile passphrase",
    /// SPM_TEST_ASKPASS a script printing $SPM_ASKPASS_VALUE, XDG_CONFIG_HOME a scratch folder.
    #[test]
    #[ignore]
    fn connects_checks_the_host_key_and_detects_the_system() {
        let spec = std::env::var("SPM_TEST_SSH").expect("SPM_TEST_SSH");
        let v: Vec<&str> = spec.split_whitespace().collect();
        let port: u16 = v[1].parse().unwrap();
        let _ = std::fs::remove_file(known_hosts());
        let mut inst = Instance {
            id: "t1".into(),
            name: "lab".into(),
            color: PALETTE[0].into(),
            os: Os::Linux,
            host: v[0].into(),
            port,
            user: v[2].into(),
            auth: Auth::Key,
            key_file: Some(v[3].into()),
            key_has_passphrase: true,
            host_key: None,
            detected: None,
        };
        // Not trusted yet: refused.
        let e = run(&inst, "true", Some(v[4])).unwrap_err();
        assert!(e.contains("not the one accepted") || e.contains("Host key"), "{e}");
        let (keys, fp) = scan(v[0], port).unwrap();
        assert!(fp.starts_with("SHA256:"), "{fp}");
        trust(&keys).unwrap();
        inst.host_key = Some(fp);
        assert_eq!(run(&inst, "echo hi", Some(v[4])).unwrap().trim(), "hi");
        // Wrong passphrase: refused plainly.
        assert!(run(&inst, "true", Some("wrong")).unwrap_err().contains("refused the sign-in"));
        let d = detect(&inst, Some(v[4])).unwrap();
        assert_eq!(d.os, Os::Linux);
        assert!(!d.arch.is_empty() && !d.os_name.is_empty(), "{d:?}");
        eprintln!("{d:?}");
        // Copying: a first copy, then a copy cut off halfway and resumed.
        set_secret(&inst.id, v[4]);
        let dir = std::env::temp_dir().join(format!("spm-sftp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("big.bin");
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &data).unwrap();
        let dst = dir.join("copy.bin");
        let _ = std::fs::remove_file(&dst);
        sftp_put(&inst, &src, &dst.display().to_string()).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), data);
        std::fs::write(&dst, &data[..1_000_000]).unwrap();
        sftp_put(&inst, &src, &dst.display().to_string()).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), data);
        let _ = std::fs::remove_dir_all(&dir);
        // A changed key afterwards is refused.
        std::fs::write(known_hosts(), keys.replace("AAAA", "AAAB")).unwrap();
        assert!(run(&inst, "true", Some(v[4])).unwrap_err().contains("not the one accepted"));
        untrust(v[0], port);
    }

    /// A delta update end to end: SPM_E2E (port), SPM_E2E_KEY, SPM_E2E_SUDO,
    /// SPM_E2E_A and SPM_E2E_B (folders with two different agents);
    /// XDG_CONFIG_HOME scratch. A goes up whole, B as a patch against A.
    #[test]
    #[ignore]
    fn updates_the_agent_with_a_delta() {
        let port: u16 = std::env::var("SPM_E2E").expect("SPM_E2E").parse().unwrap();
        let _ = std::fs::remove_file(known_hosts());
        let mut inst = Instance {
            id: format!("delta{port}"),
            name: format!("delta {port}"),
            color: PALETTE[0].into(),
            os: Os::Linux,
            host: "127.0.0.1".into(),
            port,
            user: "ops".into(),
            auth: Auth::Key,
            key_file: Some(std::env::var("SPM_E2E_KEY").unwrap().into()),
            key_has_passphrase: false,
            host_key: None,
            detected: None,
        };
        let (keys, fp) = scan("127.0.0.1", port).unwrap();
        trust(&keys).unwrap();
        inst.host_key = Some(fp);
        inst.detected = Some(detect(&inst, None).unwrap());
        set_secret(&sudo_key(&inst.id), &std::env::var("SPM_E2E_SUDO").unwrap());
        let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let l2 = lines.clone();
        let sink: ProgressFn = std::sync::Arc::new(move |p| {
            if let Progress::Log { line } = &p {
                eprintln!("  {line}");
                l2.lock().unwrap().push(line.clone());
            }
        });
        for (dir, delta) in [("SPM_E2E_A", false), ("SPM_E2E_B", true)] {
            std::env::set_var("SPM_AGENT_DIR", std::env::var(dir).unwrap());
            lines.lock().unwrap().clear();
            deploy(&inst, &sink).unwrap_or_else(|e| panic!("{dir}: {e}"));
            let me = agent_file(System::Linux(Arch::X86_64), &sink).unwrap();
            let want = sentient_installer_core::manifest::sha256_file(&me).unwrap();
            let there = run(&inst, &format!("sha256sum {REMOTE_SPM} | cut -d' ' -f1"), None).unwrap();
            assert_eq!(there.trim(), want, "{dir} is in place");
            let used = lines.lock().unwrap().iter().any(|l| l.starts_with("Delta update of the agent"));
            assert_eq!(used, delta, "{dir}: delta update used");
        }
        untrust("127.0.0.1", port);
    }

    /// End to end against a bare server: SPM_E2E="port", SPM_E2E_KEY,
    /// SPM_E2E_SUDO, SPM_AGENT_DIR (the static agent), XDG_CONFIG_HOME scratch.
    #[test]
    #[ignore]
    fn sets_up_a_bare_server_and_runs_a_job() {
        let port: u16 = std::env::var("SPM_E2E").expect("SPM_E2E").parse().unwrap();
        let _ = std::fs::remove_file(known_hosts());
        let mut inst = Instance {
            id: format!("e2e{port}"),
            name: format!("e2e {port}"),
            color: PALETTE[0].into(),
            os: Os::Linux,
            host: "127.0.0.1".into(),
            port,
            user: "ops".into(),
            auth: Auth::Key,
            key_file: Some(std::env::var("SPM_E2E_KEY").unwrap().into()),
            key_has_passphrase: false,
            host_key: None,
            detected: None,
        };
        let (keys, fp) = scan("127.0.0.1", port).unwrap();
        trust(&keys).unwrap();
        inst.host_key = Some(fp);
        let d = detect(&inst, None).unwrap();
        eprintln!("detected: {d:?}");
        inst.detected = Some(d);
        assert_eq!(ready(&inst).unwrap_err(), NOT_SET_UP);
        let sink: ProgressFn = std::sync::Arc::new(|p| eprintln!("  {p:?}"));
        // sudo asks for a password: without one kept, Set up asks for it
        // (crate::manager::remote_pages::ask_sudo_password) and changes nothing;
        // a wrong one is refused the same way.
        forget_one(&sudo_key(&inst.id));
        let e = deploy(&inst, &sink).unwrap_err();
        assert!(e.contains("needs administrator rights"), "{e}");
        set_secret(&sudo_key(&inst.id), "wrong-password");
        let e = deploy(&inst, &sink).unwrap_err();
        assert!(e.contains("sudo refused"), "{e}");
        assert_eq!(ready(&inst).unwrap_err(), NOT_SET_UP);
        set_secret(&sudo_key(&inst.id), &std::env::var("SPM_E2E_SUDO").unwrap());
        deploy(&inst, &sink).unwrap();
        ready(&inst).unwrap();
        let st = status(&inst).unwrap();
        eprintln!("status: {st:?}");
        assert!(!st.installed);
        let m = monitor(&inst).unwrap();
        assert!(m.mem_total > 0);
        // Deploying again finds it up to date.
        deploy(&inst, &sink).unwrap();
        // A staging file left by an earlier attempt never blocks a retry:
        // the complete one is used, a partial one is replaced.
        let me = agent_file(System::Linux(Arch::X86_64), &sink).unwrap();
        let want = sentient_installer_core::manifest::sha256_file(&me).unwrap();
        let home = home(&inst).unwrap();
        let staging = format!("{}/.spm-upload-{}", home.trim_end_matches('/'), &want[..12]);
        for partial in [false, true] {
            sftp_copy(&inst, &me, &staging).unwrap();
            if partial {
                run(&inst, &format!("truncate -s 100000 {staging}"), None).unwrap();
            }
            // An older agent in place, so the deploy has to copy.
            sudo_run(&inst, &format!("sh -c 'printf old > {REMOTE_SPM}'"), None).unwrap();
            deploy(&inst, &sink).unwrap_or_else(|e| panic!("retry with a {} staging file: {e}", if partial { "partial" } else { "complete" }));
            let there = run(&inst, &format!("sha256sum {REMOTE_SPM} | cut -d' ' -f1"), None).unwrap();
            assert_eq!(there.trim(), want);
            assert!(run(&inst, &format!("test -e {staging} && echo left || echo gone"), None).unwrap().contains("gone"), "the staging file is removed");
        }
        // Statistics: the sampler came with the agent; readings land in the
        // history and read back; a live reading answers.
        assert_eq!(run(&inst, "systemctl is-enabled sentient-pm-stats.timer", None).unwrap().trim(), "enabled");
        spm_job(&inst, "stats-sample").unwrap();
        spm_job(&inst, "stats-sample").unwrap();
        let h = stats_history(&inst, 3600).unwrap();
        assert!(h.len() >= 2, "{} readings", h.len());
        assert!(h.iter().all(|s| s.mem_total > 0 && s.cores > 0), "{h:?}");
        let live = stats_live_part(&inst, crate::stats::Part::System).unwrap();
        assert!(live.mem_total > 0 && live.boot > 0, "{live:?}");
        assert!(live.services.is_empty() && live.db.is_none(), "the system part alone: {live:?}");
        eprintln!("stats: {} readings, live cpu {:.1} %, {} cores", h.len(), live.cpu, live.cores);
        // Opening a server with an older agent on it (crate::manager::
        // remote_pages::refresh_agent: ready, then deploy) replaces it.
        sudo_run(&inst, &format!("sh -c 'printf old-agent > {REMOTE_SPM}'"), None).unwrap();
        assert!(ready(&inst).is_ok());
        deploy(&inst, &sink).unwrap();
        let there = run(&inst, &format!("sha256sum {REMOTE_SPM} | cut -d' ' -f1"), None).unwrap();
        let here = sentient_installer_core::manifest::sha256_file(&agent_file(System::Linux(Arch::X86_64), &sink).unwrap()).unwrap();
        assert_eq!(there.trim(), here, "the older agent was replaced");
        // A detached job, followed to its end.
        let id = start_job(&inst, &["find-existing"]).unwrap();
        follow(&inst, &id, &sink).unwrap();
        assert!(running_job(&inst).is_none());
        let e = logs(&inst, 10).unwrap_err();
        eprintln!("logs without SENTIENT: {e}");
        // Nothing added: a calm "not added", not a failure.
        assert_eq!(services(&inst).unwrap_err(), NOT_ADDED);
        assert_eq!(backups(&inst).unwrap_err(), NOT_ADDED);
        assert!(!status(&inst).unwrap().installed);
        // After Set up: no SENTIENT there, so nothing is added and it says so.
        let id = start_job(&inst, &["add-if-one"]).unwrap();
        let said = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let s2 = said.clone();
        let collect: ProgressFn = std::sync::Arc::new(move |p| {
            if let Progress::Done { message } = p {
                s2.lock().unwrap().push(message);
            }
        });
        follow(&inst, &id, &collect).unwrap();
        let said = said.lock().unwrap().join(" ");
        eprintln!("add-if-one: {said}");
        assert!(said.contains("No SENTIENT found"), "{said}");
        backup_jobs_on_the_server(&inst, &sink);
        let _ = std::fs::remove_file(known_hosts());
    }

    /// The plan the agent prints (headless takeover-plan) reads back here
    /// (crate::remote::takeover_plan), files with their found flags.
    #[test]
    fn takeover_plan_reads_back() {
        use sentient_installer_core::distro::adopt::TakeOverPlan;
        let p = TakeOverPlan { project: "p".into(), files: vec![("/a/compose.yml".into(), false)], env_files: vec![("/a/.env".into(), true)], loopback_port: Some(15432), ..Default::default() };
        let out = format!("some log line\n{}\n", serde_json::to_string(&p).unwrap());
        let line = out.lines().rev().find(|l| l.trim_start().starts_with('{')).unwrap();
        let back: TakeOverPlan = serde_json::from_str(line).unwrap();
        assert_eq!(back.files, p.files);
        assert_eq!(back.env_files, p.env_files);
        assert_eq!(back.loopback_port, Some(15432));
    }

    /// The takeover button on a server: a current agent answers at once; an
    /// old one is updated first and then answers; a failed update says so
    /// (with sudo's message, which the dialog turns into the password prompt).
    #[test]
    fn an_old_agent_is_updated_before_the_plan() {
        use std::cell::Cell;
        // Current agent: asked once, never updated.
        let current = Cell::new(0);
        assert_eq!(after_agent_update(|| { current.set(current.get() + 1); Ok::<_, String>("plan") }, || panic!("no update for a current agent")), Ok("plan"));
        assert_eq!(current.get(), 1);
        // Old agent: updated, then asked again.
        let asked = Cell::new(0);
        let updated = Cell::new(false);
        let ask = || {
            asked.set(asked.get() + 1);
            if updated.get() { Ok("plan") } else { Err(AGENT_OLD.to_string()) }
        };
        assert_eq!(after_agent_update(ask, || { updated.set(true); Ok(()) }), Ok("plan"));
        assert_eq!(asked.get(), 2);
        // The update fails: the reason, nothing asked again.
        let e = after_agent_update(|| Err::<&str, _>(AGENT_OLD.to_string()), || Err("ops needs administrator rights on the server: sudo asks for a password.".into())).unwrap_err();
        assert!(e.contains("could not be updated first") && e.contains("needs administrator rights"), "{e}");
        #[cfg(feature = "gui")]
        assert!(crate::manager::remote_pages::needs_sudo_password(&e));
        // Another failure passes through untouched.
        assert_eq!(after_agent_update(|| Err::<&str, _>("ssh: timeout".into()), || panic!()), Err("ssh: timeout".to_string()));
    }

    #[test]
    fn tells_what_sudo_allows() {
        assert_eq!(classify_admin("GROUPS ops sudo\nADMIN_OK\n", "", true), Admin::Yes);
        assert_eq!(classify_admin("NO_SUDO\n", "", false), Admin::No);
        assert_eq!(classify_admin("GROUPS solo\n", "sudo: a password is required", false), Admin::No);
        assert!(matches!(classify_admin("GROUPS ops sudo\n", "sudo: a password is required", false), Admin::NeedsPassword(_)));
        assert!(matches!(classify_admin("GROUPS solo\n", "Sorry, try again.", true), Admin::NeedsPassword(_)));
        assert_eq!(classify_admin("GROUPS solo\n", "solo is not in the sudoers file.", true), Admin::No);
    }

    /// End to end against a Windows server with OpenSSH and an administrator
    /// account (SPM_E2E_WIN="host", SPM_E2E_WIN_USER, SPM_E2E_KEY,
    /// SPM_AGENT_DIR with the Windows agent, SPM_E2E_GW_VERSION): set up,
    /// install the gateway with secrets on standard input, and check that the
    /// secret file is gone and the service runs.
    #[test]
    #[ignore]
    fn installs_the_gateway_on_a_windows_server() {
        let host = std::env::var("SPM_E2E_WIN").expect("SPM_E2E_WIN");
        let user = std::env::var("SPM_E2E_WIN_USER").unwrap_or_else(|_| "spmtest".into());
        let version = std::env::var("SPM_E2E_GW_VERSION").unwrap_or_else(|_| "4.16.3".into());
        let _ = std::fs::remove_file(known_hosts());
        let mut inst = Instance {
            id: "e2e-win".into(),
            name: "e2e windows".into(),
            color: PALETTE[0].into(),
            os: Os::Windows,
            host: host.clone(),
            port: 22,
            user,
            auth: Auth::Key,
            key_file: Some(std::env::var("SPM_E2E_KEY").unwrap().into()),
            key_has_passphrase: false,
            host_key: None,
            detected: None,
        };
        let (keys, fp) = scan(&host, 22).unwrap();
        trust(&keys).unwrap();
        inst.host_key = Some(fp);
        let d = detect(&inst, None).unwrap();
        eprintln!("detected: {d:?}");
        assert_eq!(d.os, Os::Windows);
        inst.detected = Some(d);
        let sink: ProgressFn = std::sync::Arc::new(|p| eprintln!("  {p:?}"));
        deploy(&inst, &sink).unwrap();
        ready(&inst).unwrap();
        let token = "e2e-gw-token-7Qx2Lp9V".to_string();
        let page = "e2e-page-Pw-3kT8".to_string();
        // SPM_E2E_GW_FILE: from a file here, the server's internet cut.
        let file = std::env::var_os("SPM_E2E_GW_FILE").map(PathBuf::from);
        gateway_install(&inst, from_gateway_file(gateway_install_args("192.168.122.1", 1883, &version, GatewayInstall::Windows), file.as_deref()), GatewaySecrets { token: token.clone(), ui_password: page.clone(), ..Default::default() }, &sink).unwrap();
        let svc = win::ps(&inst, "(Get-Service SentientGateway).Status").unwrap();
        eprintln!("service: {}", svc.trim());
        assert!(svc.contains("Running"), "{svc}");
        let left = win::ps(&inst, "Test-Path 'C:\\ProgramData\\SENTIENT\\gateway-install.secret'").unwrap();
        assert!(left.trim().eq_ignore_ascii_case("false"), "the secret file is removed: {left}");
        // And to another version, older or newer, from a file too.
        for f in std::env::var("SPM_E2E_GW_THEN").unwrap_or_default().split(',').filter(|f| !f.is_empty()) {
            let want = sentient_installer_core::gateway_file::read(Path::new(f)).unwrap().version;
            let args = with_gateway_file(&inst, vec!["gateway-update".into(), "--file".into(), f.into()], &sink).unwrap();
            let a: Vec<&str> = args.iter().map(String::as_str).collect();
            start_job(&inst, &a).and_then(|id| follow(&inst, &id, &sink)).unwrap();
            let now = gateway(&inst).unwrap();
            assert_eq!((now["version"].as_str(), now["running"].as_str(), now["host"].as_str()), (want.as_str(), "true", "192.168.122.1"));
            assert!(remote_size(&inst, &args[2]) == 0, "the copied file is removed");
        }
        // Neither secret in the job logs or the installer's log.
        let hits = win::ps(&inst, &format!(
            "Get-ChildItem -Recurse -File -ErrorAction SilentlyContinue 'C:\\ProgramData\\SENTIENT','C:\\Windows\\Temp','C:\\Windows\\SystemTemp' | Select-String -SimpleMatch -List -Pattern '{token}','{page}' | ForEach-Object {{ $_.Path }}"
        )).unwrap_or_default();
        assert!(hits.trim().is_empty(), "a secret was found in: {hits}");
    }

    /// End to end against a Linux server with systemd and no gateway
    /// (SPM_E2E_LINUX="host", SPM_E2E_LINUX_USER with sudo, SPM_E2E_KEY,
    /// SPM_AGENT_DIR with the static agent, SPM_E2E_GW_VERSION,
    /// SPM_E2E_GW_HOST and SPM_E2E_GW_TOKEN: a SENTIENT and a gateway device
    /// of it; SPM_E2E_GW_WAY=native|docker): install, check it runs that way
    /// and is connected, that the token is in no log, then remove it.
    #[test]
    #[ignore]
    fn installs_the_gateway_on_a_linux_server() {
        let host = std::env::var("SPM_E2E_LINUX").expect("SPM_E2E_LINUX");
        let version = std::env::var("SPM_E2E_GW_VERSION").expect("SPM_E2E_GW_VERSION");
        let (to, token) = (std::env::var("SPM_E2E_GW_HOST").unwrap(), std::env::var("SPM_E2E_GW_TOKEN").unwrap());
        let native = std::env::var("SPM_E2E_GW_WAY").as_deref() != Ok("docker");
        // SPM_E2E_GW_FILE: from a file here; the server has no internet and
        // no SENTIENT to connect to.
        let file = std::env::var_os("SPM_E2E_GW_FILE").map(PathBuf::from);
        let mut inst = Instance {
            id: "e2e-linux".into(),
            name: "e2e linux".into(),
            color: PALETTE[0].into(),
            os: Os::Linux,
            host: host.clone(),
            port: 22,
            user: std::env::var("SPM_E2E_LINUX_USER").unwrap_or_else(|_| "root".into()),
            auth: Auth::Key,
            key_file: Some(std::env::var("SPM_E2E_KEY").unwrap().into()),
            key_has_passphrase: false,
            host_key: None,
            detected: None,
        };
        let (keys, fp) = scan(&host, 22).unwrap();
        trust(&keys).unwrap();
        inst.host_key = Some(fp);
        inst.detected = Some(detect(&inst, None).unwrap());
        let sink: ProgressFn = std::sync::Arc::new(|p| eprintln!("  {p:?}"));
        deploy(&inst, &sink).unwrap();
        ready(&inst).unwrap();
        let before = gateway(&inst).unwrap();
        eprintln!("before: {before:?}");
        assert_eq!(before["installed"], "false");
        assert!(!native || !before["native"].starts_with("no/"), "{}", before["native"]);
        gateway_install(&inst, from_gateway_file(gateway_install_args(&to, 1883, &version, if native { GatewayInstall::Native } else { GatewayInstall::Docker }), file.as_deref()), GatewaySecrets { token: token.clone(), ..Default::default() }, &sink).unwrap();
        let after = gateway(&inst).unwrap();
        eprintln!("after: {after:?}");
        assert_eq!((after["kind"].as_str(), after["running"].as_str(), after["version"].as_str()), (if native { "service" } else { "docker" }, "true", version.as_str()));
        assert_eq!(after["host"], to);
        assert!(after["recorded"] == "true" || after["managed"] == "true");
        // A container's read may not say (None).
        let connected = gateway_settings(&inst, None).unwrap().connected;
        assert!(file.is_some() || connected == Some(true) || (!native && connected.is_none()), "{connected:?}");
        if file.is_some() {
            assert!(run(&inst, "ls -a ~", None).unwrap().lines().all(|l| !l.starts_with(GATEWAY_FILE)), "the copied file is removed");
        }
        // The token to look for in a file: sudo logs its command line. The
        // host is looked for the same way, to know the search finds things.
        let home = home(&inst).unwrap();
        let find = |what: &str| {
            let f = format!("{home}/.e2e-find");
            put_text(&inst, &f, &format!("{what}\n")).unwrap();
            let hits = sudo_run(&inst, &format!("{{ journalctl --no-pager | grep -F -f {f}; grep -rlF -f {f} /var/lib/sentient-platform-manager /var/log /tmp 2>/dev/null; }}; rm -f {f}"), None).unwrap();
            hits.trim().to_string()
        };
        assert!(!find(&to).is_empty(), "the search finds nothing at all");
        let hits = find(&token);
        assert!(hits.is_empty(), "the token was found in: {hits}");
        start_job(&inst, &["gateway-remove"]).and_then(|id| follow(&inst, &id, &sink)).unwrap();
        assert_eq!(gateway(&inst).unwrap()["installed"], "false");
    }

    /// An account without sudo (SPM_E2E_NOSUDO="user", same key): the agent
    /// goes in its home, its jobs run as it, a job that needs root says so.
    #[test]
    #[ignore]
    fn sets_up_for_an_account_without_sudo() {
        let port: u16 = std::env::var("SPM_E2E").expect("SPM_E2E").parse().unwrap();
        let user = std::env::var("SPM_E2E_NOSUDO").unwrap_or_else(|_| "solo".into());
        let _ = std::fs::remove_file(known_hosts());
        let mut inst = Instance {
            id: format!("e2e-nosudo{port}"),
            name: format!("e2e no sudo {port}"),
            color: PALETTE[0].into(),
            os: Os::Linux,
            host: "127.0.0.1".into(),
            port,
            user,
            auth: Auth::Key,
            key_file: Some(std::env::var("SPM_E2E_KEY").unwrap().into()),
            key_has_passphrase: false,
            host_key: None,
            detected: None,
        };
        let (keys, fp) = scan("127.0.0.1", port).unwrap();
        trust(&keys).unwrap();
        inst.host_key = Some(fp);
        inst.detected = Some(detect(&inst, None).unwrap());
        forget_one(&sudo_key(&inst.id));
        let _ = run(&inst, &format!("rm -rf \"{USER_DIR}\""), None);
        assert_eq!(probe_admin(&inst), Admin::No);
        assert_eq!(ready(&inst).unwrap_err(), NOT_SET_UP);
        let sink: ProgressFn = std::sync::Arc::new(|p| eprintln!("  {p:?}"));
        deploy(&inst, &sink).unwrap();
        ready(&inst).unwrap();
        assert!(run(&inst, &format!("test -x \"{USER_SPM}\" && echo yes"), None).unwrap().contains("yes"));
        let st = status(&inst).unwrap();
        assert!(!st.installed);
        assert!(monitor(&inst).unwrap().mem_total > 0);
        // Up to date the second time.
        deploy(&inst, &sink).unwrap();
        // A detached job as the account, followed to its end.
        let id = start_job(&inst, &["find-existing"]).unwrap();
        follow(&inst, &id, &sink).unwrap();
        assert!(running_job(&inst).is_none());
        // A long one shows as running while it runs.
        let id = run(&inst, &format!("mkdir -p \"{USER_JOBS}\" && cd \"{USER_JOBS}\" && (setsid nohup sleep 6 >/dev/null 2>&1 < /dev/null & echo $! > e2esleep.pid) && echo e2esleep"), None).unwrap();
        assert_eq!(running_job(&inst).as_deref(), Some(id.trim()));
        assert!(start_job(&inst, &["find-existing"]).unwrap_err().contains("Another job"));
        std::thread::sleep(std::time::Duration::from_secs(7));
        assert!(running_job(&inst).is_none());
        // A job refused for want of root (Docker's socket, a root-owned
        // folder) says so: a stand-in agent that fails like one.
        run(&inst, &format!("cp \"{USER_SPM}\" \"{USER_SPM}.real\" && printf '#!/bin/sh\\necho \"Got permission denied while trying to connect to the Docker daemon socket\" >&2\\nexit 1\\n' > \"{USER_SPM}\""), None).unwrap();
        let e = spm_job(&inst, "services-json").unwrap_err();
        eprintln!("root-only job as {}: {e}", inst.user);
        assert!(e.contains("takes root"), "{e}");
        run(&inst, &format!("mv \"{USER_SPM}.real\" \"{USER_SPM}\""), None).unwrap();
        ready(&inst).unwrap();
        let _ = run(&inst, &format!("rm -rf \"{USER_DIR}\""), None);
        let _ = std::fs::remove_file(known_hosts());
    }

    /// A backup file the way sentient-backup-core writes one: a tar with a
    /// manifest listing each part's SHA-256 (`recorded` wrong: damaged).
    fn backup_file(path: &Path, damaged: bool) {
        let data = b"dump";
        let tmp = path.with_extension("part");
        std::fs::write(&tmp, data).unwrap();
        let sha = sentient_installer_core::manifest::sha256_file(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);
        let manifest = serde_json::json!({
            "format_version": 2, "tool_version": "e2e", "created_at": "2026-11-15T00:00:00Z",
            "source": {"database": "sentient", "postgres_version": "18", "timescaledb_version": null},
            "components": [], "telemetry": {"mode": "none"},
            "files": [{"path": "db/dump.pgc.zst", "bytes": data.len(), "sha256": if damaged { "0".repeat(64) } else { sha }}],
            "file_stores": [], "encryption": {"scheme": "none"}
        });
        let mut tar = tar::Builder::new(std::fs::File::create(path).unwrap());
        let mj = serde_json::to_vec(&manifest).unwrap();
        for (n, bytes) in [("manifest.json", mj.as_slice()), ("db/dump.pgc.zst", data.as_slice())] {
            let mut h = tar::Header::new_gnu();
            h.set_size(bytes.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            tar.append_data(&mut h, n, bytes).unwrap();
        }
        tar.finish().unwrap();
    }

    /// The Backup page's jobs against a server with an added SENTIENT (an
    /// installation record; no running stack): the automatic backup's
    /// schedule, Verify, Delete, and Restore reaching the restore.
    fn backup_jobs_on_the_server(inst: &Instance, sink: &ProgressFn) {
        let job = |args: &[&str]| -> Result<(), String> {
            let id = start_job(inst, args)?;
            follow(inst, &id, sink)
        };
        let record = crate::installation::InstallationRecord {
            sentient_version: "4.4.0.1".into(),
            manager_version: crate::updates::manager_version().into(),
            engine: crate::installation::Engine::Docker,
            install_dir: "/opt/sentient".into(),
            pg_dir: "/opt/sentient".into(),
            state_dir: "/opt/sentient".into(),
            stack: Default::default(),
            installed_at: "2026-11-15T00:00:00Z".into(),
            kiosk: None,
            changes_done: Vec::new(),
            shortcuts: Vec::new(),
            installed: None,
        };
        let dir = std::env::temp_dir().join(format!("spm-e2e-bk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("installation.json"), serde_json::to_string(&record).unwrap()).unwrap();
        backup_file(&dir.join("good.sentient-backup"), false);
        backup_file(&dir.join("bad.sentient-backup"), true);
        for f in ["installation.json", "good.sentient-backup", "bad.sentient-backup"] {
            sftp_put(inst, &dir.join(f), &format!("/tmp/{f}")).unwrap();
        }
        sudo_run(
            inst,
            "sh -c 'mkdir -p /var/lib/sentient-platform-manager /var/backups/sentient && mv /tmp/installation.json /var/lib/sentient-platform-manager/ && mv /tmp/good.sentient-backup /tmp/bad.sentient-backup /var/backups/sentient/'",
            None,
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        // A log that cannot be read is an error for the page, never a line.
        let e = logs_from(inst, crate::logsource::Source::Sentient, None, 10, false).unwrap_err();
        assert!(e.contains("Could not read"), "{e}");
        assert!(log_sources(inst).unwrap().contains(&crate::logsource::Source::Database));
        let b = backups(inst).unwrap();
        assert_eq!(b.list.len(), 2, "{:?}", b.list.iter().map(|e| &e.name).collect::<Vec<_>>());
        assert!(b.daily_at.is_none());

        // Schedule: saved, and the timer registered and enabled.
        job(&["backup-auto", "02:30", "14", "configuration"]).unwrap();
        let b = backups(inst).unwrap();
        assert_eq!(b.daily_at.as_deref(), Some("02:30"));
        assert_eq!(b.keep, 14);
        assert_eq!(b.preset, crate::backups::Preset::Configuration);
        let timer = sudo_run(inst, "cat /etc/systemd/system/sentient-backup.timer", None).unwrap();
        assert!(timer.contains("OnCalendar=*-*-* 02:30:00"), "{timer}");
        assert_eq!(sudo_run(inst, "systemctl is-enabled sentient-backup.timer", None).unwrap().trim(), "enabled");
        assert!(job(&["backup-auto", "25:99", "14", "configuration"]).is_err());
        // Off: the timer goes.
        job(&["backup-auto", "off", "7", "everything"]).unwrap();
        assert!(backups(inst).unwrap().daily_at.is_none());
        assert!(sudo_run(inst, "test -e /etc/systemd/system/sentient-backup.timer && echo there || echo gone", None).unwrap().contains("gone"));

        // Verify: the good file passes and is remembered; the damaged one fails.
        job(&["backup-verify", "/var/backups/sentient/good.sentient-backup"]).unwrap();
        let e = job(&["backup-verify", "/var/backups/sentient/bad.sentient-backup"]).unwrap_err();
        assert!(e.contains("damaged"), "{e}");
        let b = backups(inst).unwrap();
        let state = |n: &str| b.list.iter().find(|e| e.name == n).and_then(|e| e.check.as_ref()).map(|c| c.ok);
        assert_eq!(state("good"), Some(true));
        assert_eq!(state("bad"), Some(false));
        // Only files in the backup folder.
        let e = job(&["backup-verify", "/etc/passwd"]).unwrap_err();
        assert!(e.contains("is not a backup"), "{e}");

        // Delete: the damaged one goes.
        job(&["backup-delete", "/var/backups/sentient/bad.sentient-backup"]).unwrap();
        assert_eq!(backups(inst).unwrap().list.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["good"]);
        assert!(job(&["backup-delete", "/etc/passwd"]).is_err());

        // Restore: the job reaches the restore and stops plainly where the
        // server has no running stack to restore into.
        let e = job(&["replace", "/var/backups/sentient/good.sentient-backup"]).unwrap_err();
        eprintln!("restore without a running stack: {e}");
        assert!(!e.is_empty());
        sudo_run(inst, "rm -f /var/lib/sentient-platform-manager/installation.json", None).unwrap();
    }

    #[test]
    fn a_windows_account_without_administrator_rights_is_named() {
        let mut inst = Instance { id: "w".into(), name: "w".into(), color: PALETTE[0].into(), os: Os::Windows, host: "plant-pc".into(), port: 22, user: "operator".into(), auth: Auth::Password, key_file: None, key_has_passphrase: false, host_key: None, detected: None };
        let want = "The account operator on plant-pc is not an administrator. The Platform Manager needs an administrator account there: add it to the Administrators group, or use an administrator account for this instance.";
        // The agent's refusal, on stdout (piped 2>&1) or as the error.
        let piped = "sentient-platform-manager.exe : Run this from an elevated prompt (Run as administrator).".to_string();
        assert_eq!(rights_answer(&inst, Ok(piped.clone())).unwrap_err(), want);
        assert_eq!(rights_answer(&inst, Err(piped.clone())).unwrap_err(), want);
        assert!(is_not_admin(want) && !needs_setup(want));
        // Other answers pass through.
        assert_eq!(rights_answer(&inst, Ok("{\"installed\":true}".into())).unwrap(), "{\"installed\":true}");
        assert_eq!(rights_answer(&inst, Err("timed out".into())).unwrap_err(), "timed out");
        // Linux has its own sudo messages.
        inst.os = Os::Linux;
        assert_eq!(rights_answer(&inst, Ok(piped.clone())).unwrap(), piped);
    }

    #[test]
    fn a_missing_agent_says_why_and_what_to_do() {
        let e = NoAgent::NotPublished { system: System::Windows, version: "0.8.0-rc12".into() }.message();
        let (head, details) = split_failure(&e);
        assert_eq!(
            head,
            "This package has no Windows agent, and this build (0.8.0-rc12) is not a published release, so none can be downloaded. Install the Platform Manager on that computer, or use a Platform Manager package that includes the Windows agent."
        );
        assert_eq!(details.as_deref(), Some("sentient-platform-manager-agent-windows-x86_64.exe for Platform Manager 0.8.0-rc12"));
        let e = NoAgent::Download { system: System::Linux(Arch::Aarch64), version: "0.8.0".into(), error: "download: timed out".into() }.message();
        assert!(e.starts_with("This package has no Linux (ARM64) agent, and the one published with 0.8.0 could not be downloaded."), "{e}");
        assert!(e.ends_with("timed out"));
    }

    /// The agent command runs this Platform Manager's own agent beside an
    /// installed one first, then the one at REMOTE_SPM, then the per-user one.
    #[test]
    fn the_own_agent_beside_an_installed_one_comes_first() {
        let inst = Instance { id: "t".into(), name: "t".into(), color: PALETTE[0].into(), os: Os::Linux, host: "h".into(), port: 22, user: "ops".into(), auth: Auth::Key, key_file: None, key_has_passphrase: false, host_key: None, detected: None };
        let c = agent_cmd(&inst, "--job status-json", false);
        let own = c.find(reuse::LINUX_OWN).unwrap();
        let sys = c.find(&format!("[ -x {REMOTE_SPM} ]")).unwrap();
        let user = c.find("$HOME/.local/share").unwrap();
        assert!(own < sys && sys < user, "{c}");
        assert!(c.contains(&format!("sudo -n sh -c '{} --job status-json'", reuse::LINUX_OWN)), "{c}");
        // Run by a shell, the choice picks the right program. The script is
        // the Linux server's (POSIX sh, exec bits, / paths): run it only on a
        // unix host; the command-line checks above run everywhere.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = std::env::temp_dir().join(format!("spm-pick-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let pick = pick_system_agent().replace(reuse::LINUX_OWN, &dir.join("own").display().to_string()).replace(REMOTE_SPM, &dir.join("sys").display().to_string());
            let out = |s: &str| String::from_utf8(Command::new("sh").arg("-c").arg(format!("{s} echo $A")).output().unwrap().stdout).unwrap();
            assert!(out(&pick).trim().ends_with("/sys"));
            std::fs::write(dir.join("own"), "").unwrap();
            std::fs::set_permissions(dir.join("own"), std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(out(&pick).trim().ends_with("/own"));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// An installed Platform Manager on the test bed is used as the agent,
    /// offered when its version differs, and never replaced: SPM_E2E="port",
    /// SPM_E2E_KEY, SPM_AGENT_DIR (this branch's static agent),
    /// XDG_CONFIG_HOME scratch. The account needs sudo without a password.
    /// The installed one is a stand-in at REMOTE_SPM that answers
    /// agent-info as a full Platform Manager and runs this branch's agent
    /// for everything else; what was there is put back at the end.
    #[test]
    #[ignore]
    fn reuses_an_installed_manager_on_the_test_bed() {
        let port: u16 = std::env::var("SPM_E2E").expect("SPM_E2E").parse().unwrap();
        let mut inst = Instance {
            id: format!("e2e-reuse-{port}"),
            name: "e2e reuse".into(),
            color: PALETTE[0].into(),
            os: Os::Linux,
            host: "127.0.0.1".into(),
            port,
            user: "ops".into(),
            auth: Auth::Key,
            key_file: Some(std::env::var("SPM_E2E_KEY").unwrap().into()),
            key_has_passphrase: false,
            host_key: None,
            detected: None,
        };
        let (keys, fp) = scan("127.0.0.1", port).unwrap();
        trust(&keys).unwrap();
        inst.host_key = Some(fp);
        inst.detected = Some(detect(&inst, None).unwrap());
        let sink: ProgressFn = std::sync::Arc::new(|p| eprintln!("  {p:?}"));
        let logs = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
        let logged: ProgressFn = {
            let logs = logs.clone();
            std::sync::Arc::new(move |p| {
                if let Progress::Log { line } = &p {
                    logs.lock().unwrap().push(line.clone());
                }
                eprintln!("  {p:?}");
            })
        };
        let dir = "/opt/sentient-platform-manager";
        let sh = |c: &str| sudo_run(&inst, c, None).unwrap();
        sh(&format!("cp -a {REMOTE_SPM} {REMOTE_SPM}.r-bak && rm -rf /var/lib/sentient-platform-manager/agent"));
        // This branch's agent, and the stand-in in front of it.
        let me = agent_file(System::Linux(Arch::X86_64), &sink).unwrap();
        let home = home(&inst).unwrap();
        let staged = format!("{}/.spm-r-real", home.trim_end_matches('/'));
        sftp_copy(&inst, &me, &staged).unwrap();
        sh(&format!("install -m 0755 {staged} {dir}/spm-real && rm -f {staged}"));
        sh(&format!("printf '#!/bin/sh\\nif [ \"$1 $2\" = \"--job agent-info\" ]; then cat {dir}/fake-info.json; exit 0; fi\\nexec {dir}/spm-real \"$@\"\\n' > {REMOTE_SPM} && chmod 755 {REMOTE_SPM}"));
        let fake = |info: &reuse::AgentInfo| sh(&format!("printf '%s\\n' '{}' > {dir}/fake-info.json", serde_json::to_string(info).unwrap()));
        let stand_in = run(&inst, &format!("sha256sum {REMOTE_SPM} | cut -d' ' -f1"), None).unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let ours = reuse::AgentInfo::this();
            // The same version: used as it is, nothing copied.
            fake(&reuse::AgentInfo { window: true, ..ours.clone() });
            ready(&inst).unwrap();
            let st = status(&inst).unwrap();
            eprintln!("status (installed, same): {st:?}");
            deploy(&inst, &logged).unwrap();
            assert!(logs.lock().unwrap().iter().any(|l| l.contains("installed on the server does the work")));
            assert_eq!(run(&inst, &format!("[ -e {} ] && echo yes || echo no", reuse::LINUX_OWN), None).unwrap().trim(), "no");
            // Another version, same protocol: offered, used once chosen.
            fake(&reuse::AgentInfo { version: "0.0.1-rc1".into(), window: true, ..ours.clone() });
            let e = ready(&inst).unwrap_err();
            assert!(reuse::is_offer(&e) && e.contains("0.0.1-rc1, older than this one") && needs_setup(&e), "{e}");
            assert_eq!(reuse::fit(&reuse::found(&inst.id).unwrap().info, &ours), reuse::Fit::Compatible);
            use_installed(&inst).unwrap();
            ready(&inst).unwrap();
            status(&inst).unwrap();
            // Another protocol: Set up puts this version's agent beside it.
            fake(&reuse::AgentInfo { version: "9.0.0".into(), protocol: PROTOCOL + 1, window: true, ..ours.clone() });
            let e = ready(&inst).unwrap_err();
            assert!(reuse::is_offer(&e) && e.contains("newer than this one") && e.contains("beside it"), "{e}");
            deploy(&inst, &logged).unwrap();
            assert!(logs.lock().unwrap().iter().any(|l| l.contains("set up beside the Platform Manager installed")));
            ready(&inst).unwrap();
            // Jobs run with the own agent now (its agent-info is the real one),
            // and the installed one is unchanged.
            let info = reuse::parse_info(&spm_job(&inst, "agent-info").unwrap());
            assert_eq!(info, reuse::AgentInfo { window: false, ..ours.clone() });
            assert!(!status(&inst).unwrap().manager_version.is_empty());
            let id = start_job(&inst, &["kept"]).unwrap();
            follow(&inst, &id, &sink).unwrap();
            assert_eq!(run(&inst, &format!("sha256sum {REMOTE_SPM} | cut -d' ' -f1"), None).unwrap(), stand_in);
            // Deploying again finds the own agent up to date.
            logs.lock().unwrap().clear();
            deploy(&inst, &logged).unwrap();
            assert!(logs.lock().unwrap().iter().any(|l| l.contains("up to date")), "{:?}", logs.lock().unwrap());
        }));
        sh(&format!("mv -f {REMOTE_SPM}.r-bak {REMOTE_SPM} && rm -f {dir}/spm-real {dir}/fake-info.json && rm -rf /var/lib/sentient-platform-manager/agent"));
        reuse::forget(&inst.id);
        if let Err(e) = result {
            std::panic::resume_unwind(e);
        }
    }

    #[test]
    fn ssh_messages_read_plainly() {
        assert!(explain("@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@").unwrap().contains("not the one accepted"));
        assert!(explain("Permission denied (publickey).").unwrap().contains("refused the sign-in"));
        assert!(explain("something else").is_none());
    }
}

// ---------------------------------------------------------------------------
// Restore (crate::restore_flow): jobs, the upload from this computer, a
// backup copied from another instance, the history
// ---------------------------------------------------------------------------

/// A file only the account reads on the server, for a job to take (a
/// restore request, a passphrase): the job removes it once read.
pub fn put_job_file(inst: &Instance, kind: &str, text: &str) -> Result<String, String> {
    let sep = if is_windows(inst) { "\\" } else { "/" };
    let file = format!("{}{sep}.spm-restore-{kind}-{}", home(inst)?.trim_end_matches(['/', '\\']), chrono::Utc::now().timestamp_millis());
    put_text(inst, &file, text)?;
    Ok(file)
}

/// The arguments of a restore job: `restore-inspect <file>` or
/// `restore-precheck|restore-run <request>`, the passphrase in a file.
pub fn restore_args(inst: &Instance, job: &str, req: &crate::restore_flow::Request, passphrase: Option<&str>) -> Result<Vec<String>, String> {
    let mut args = vec![job.to_string()];
    if job == "restore-inspect" {
        args.push(req.file.display().to_string());
    } else {
        args.push(put_job_file(inst, "request", &serde_json::to_string(req).map_err(|e| e.to_string())?)?);
    }
    if let Some(p) = passphrase.filter(|p| !p.is_empty()) {
        args.push("--passphrase-file".into());
        args.push(put_job_file(inst, "pass", p)?);
    }
    Ok(args)
}

/// Run a job on the server and follow it to its end (the agent brought up
/// to date first), as the pages' long jobs do. Blocking.
pub fn run_followed(inst: &Instance, args: &[String], sink: &ProgressFn) -> Result<(), String> {
    let updated = deploy(inst, sink);
    if let Err(e) = &updated {
        sink(Progress::Log { line: format!("The agent could not be updated: {}", split_failure(e).0) });
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match (start_job(inst, &a).and_then(|id| follow(inst, &id, sink)), updated) {
        (Err(e), Err(u)) if e == AGENT_OLD || e.contains("usage: --job") => Err(failed(t!("The agent on this server could not be updated, and the one there is too old for this."), &split_failure(&u).1.unwrap_or(u.clone()))),
        (r, _) => r,
    }
}

/// The restores on the server, newest first.
pub fn restore_history(inst: &Instance) -> Result<Vec<crate::restore_flow::Entry>, String> {
    #[cfg(debug_assertions)]
    if let Some(p) = std::env::var_os("SPM_DEBUG_RESTORE_HISTORY") {
        return std::fs::read_to_string(p).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()));
    }
    let out = spm_job(inst, "restore-history-json")?;
    let line = out.lines().rev().find(|l| l.trim_start().starts_with('[')).ok_or_else(|| no_answer(&out))?;
    serde_json::from_str(line).map_err(|e| t!("unexpected answer from the server: {error}", error = e))
}

/// One restore's log on the server.
pub fn restore_log(inst: &Instance, id: &str) -> Result<String, String> {
    #[cfg(debug_assertions)]
    if let Some(t) = std::env::var_os("SPM_DEBUG_RESTORE_LOG") {
        return Ok(t.to_string_lossy().replace("\\n", "\n"));
    }
    spm_job(inst, &format!("restore-log {}", job_arg(id)?))
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The size of a file on the server (0 when it is not there).
pub fn remote_size(inst: &Instance, path: &str) -> u64 {
    let out = if is_windows(inst) {
        win::ps(inst, &format!("if (Test-Path -LiteralPath '{0}') {{ (Get-Item -LiteralPath '{0}').Length }} else {{ 0 }}", path.replace('\'', "''")))
    } else {
        run(inst, &format!("stat -c %s {} 2>/dev/null || echo 0", shell_quote(path)), None)
    };
    out.ok().and_then(|o| o.trim().parse().ok()).unwrap_or(0)
}

/// Whether the account itself can write in `folder` on the server (the
/// upload runs as the account, not as administrator).
pub fn can_write(inst: &Instance, folder: &str) -> Result<bool, String> {
    #[cfg(debug_assertions)]
    if let Ok(v) = std::env::var("SPM_DEBUG_REMOTE_WRITABLE") {
        return Ok(v != "no");
    }
    if is_windows(inst) {
        let p = format!("{}\\.spm-write-test", folder.trim_end_matches('\\'));
        return Ok(win::ps(inst, &format!("try {{ New-Item -Force -ItemType File -Path '{0}' | Out-Null; Remove-Item -Force '{0}'; 'yes' }} catch {{ 'no' }}", p.replace('\'', "''")))?.trim() == "yes");
    }
    Ok(run(inst, &format!("mkdir -p {0} 2>/dev/null; [ -w {0} ] && echo yes || echo no", shell_quote(folder)), None)?.trim() == "yes")
}

fn join_remote(inst: &Instance, folder: &str, name: &str) -> String {
    if is_windows(inst) { format!("{}\\{name}", folder.trim_end_matches('\\')) } else { format!("{}/{name}", folder.trim_end_matches('/')) }
}

/// The sftp path of a server path (Windows: `/C:/…`).
fn sftp_path(inst: &Instance, path: &str) -> String {
    if is_windows(inst) { format!("/{}", path.replace('\\', "/")) } else { path.to_string() }
}

fn rename_remote(inst: &Instance, from: &str, to: &str) -> Result<(), String> {
    if is_windows(inst) {
        // Move-Item -Force does not replace a file on PowerShell 5.1.
        win::ps(inst, &win::replace_script(from, to)).map(|_| ())
    } else {
        run(inst, &format!("mv -f {} {}", shell_quote(from), shell_quote(to)), None).map(|_| ())
    }
}

/// Watch a file on the server grow while `work` runs: `progress(sent)`
/// every two seconds.
fn with_progress<T>(inst: &Instance, path: &str, progress: &(dyn Fn(u64) + Sync), work: impl FnOnce() -> T) -> T {
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                progress(remote_size(inst, path));
                for _ in 0..20 {
                    if done.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
        });
        let r = work();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        r
    })
}

/// Upload a backup from this computer into `folder` on the server, with its
/// `.sha256` and its parts (R5). A broken upload goes on from where it
/// stopped: the part already there (`<name>.part`) is kept and continued.
/// Returns the file's path on the server. `progress(sent, total)`.
pub fn upload_backup(inst: &Instance, local: &Path, folder: &str, progress: &(dyn Fn(u64, u64) + Sync)) -> Result<String, String> {
    let (_, files) = sentient_backup_core::parts::resolve(local).map_err(|e| e.to_string())?;
    let total: u64 = files.iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
    let mut before = 0u64;
    for f in &files {
        let name = f.file_name().ok_or("no file name")?.to_string_lossy().to_string();
        let dest = join_remote(inst, folder, &name);
        let part = format!("{dest}.part");
        let len = std::fs::metadata(f).map(|m| m.len()).unwrap_or(0);
        let base = before;
        let r = with_progress(inst, &part, &|sent| progress(base + sent.min(len), total), || sftp_put(inst, f, &sftp_path(inst, &part)));
        if let Err(e) = r {
            let sent = remote_size(inst, &part);
            return Err(format!("{}\n{}", UPLOAD_BROKE, serde_json::json!({"sent": base + sent, "total": total, "why": e})));
        }
        if remote_size(inst, &part) != len {
            return Err(format!("{}\n{}", UPLOAD_BROKE, serde_json::json!({"sent": base + remote_size(inst, &part), "total": total, "why": "The size on the server does not match."})));
        }
        rename_remote(inst, &part, &dest)?;
        before += len;
        progress(before, total);
    }
    let sidecar = sentient_backup_core::parts::sidecar_path(local);
    if sidecar.is_file() {
        let name = sidecar.file_name().unwrap_or_default().to_string_lossy().to_string();
        sftp_put(inst, &sidecar, &sftp_path(inst, &join_remote(inst, folder, &name)))?;
    }
    let key = crate::secrets_key::beside(local);
    if key.is_file() {
        let name = key.file_name().unwrap_or_default().to_string_lossy().to_string();
        let _ = sftp_put(inst, &key, &sftp_path(inst, &join_remote(inst, folder, &name)));
    }
    Ok(join_remote(inst, folder, &local.file_name().unwrap_or_default().to_string_lossy()))
}

/// The first line of an upload's error that went on part of the way; the
/// second is JSON {sent, total, why}.
pub const UPLOAD_BROKE: &str = "UPLOAD-BROKE";

/// How a backup travels from another instance (R6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyWay {
    /// The source sends it straight to the target over SSH.
    Direct,
    /// Down to this computer's pipe and up again, never stored here.
    ThroughHere,
}

/// Whether `src` reaches `dst`'s SSH port (server to server copies).
pub fn reaches(src: &Instance, dst: &Instance) -> bool {
    #[cfg(debug_assertions)]
    if let Ok(v) = std::env::var("SPM_DEBUG_REMOTE_REACHES") {
        return v == "yes";
    }
    if is_windows(src) {
        return win::ps(src, &format!("(Test-NetConnection -ComputerName '{}' -Port {} -WarningAction SilentlyContinue).TcpTestSucceeded", dst.host.replace('\'', ""), dst.port)).is_ok_and(|o| o.trim() == "True");
    }
    run(src, &format!("timeout 6 bash -c '</dev/tcp/{}/{}' 2>/dev/null && echo yes || echo no", dst.host.replace(['\'', ' '], ""), dst.port), None).is_ok_and(|o| o.trim() == "yes")
}

/// Copy a backup (and its `.sha256` and key file) from `src` into `folder`
/// on `dst`. Returns its path on `dst`.
pub fn copy_between(src: &Instance, dst: &Instance, path: &str, folder: &str, way: CopyWay, progress: &(dyn Fn(u64, u64) + Sync)) -> Result<String, String> {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path).to_string();
    let dest = join_remote(dst, folder, &name);
    let part = format!("{dest}.part");
    let total = remote_size(src, path);
    let windows = is_windows(src) || is_windows(dst);
    let r = if windows {
        // Through a file here: sftp down, then up (Windows has no cat to pipe).
        let dir = std::env::temp_dir().join(format!("spm-copy-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let local = dir.join(&name);
        let got = sftp_batch(src, &format!("get \"{}\" \"{}\"", sftp_path(src, path), local.display()));
        let r = got.and_then(|_| with_progress(dst, &part, &|s| progress(s, total), || sftp_put(dst, &local, &sftp_path(dst, &part))));
        let _ = std::fs::remove_dir_all(&dir);
        r
    } else {
        match way {
            CopyWay::ThroughHere => with_progress(dst, &part, &|s| progress(s, total), || pipe_copy(src, dst, path, &part)),
            CopyWay::Direct => with_progress(dst, &part, &|s| progress(s, total), || direct_copy(src, dst, path, &part)),
        }
    };
    r?;
    if remote_size(dst, &part) != total {
        return Err(t!("The copy on {target} is {size} bytes, the backup on {source} {total}. Try again.", target = dst.name, size = remote_size(dst, &part), source = src.name, total = total));
    }
    rename_remote(dst, &part, &dest)?;
    // The checksum file and the secrets key go along (small).
    for extra in [format!("{path}.sha256"), path.trim_end_matches(".sentient-backup").to_string() + ".key"] {
        if remote_size(src, &extra) > 0 {
            let n = extra.rsplit(['/', '\\']).next().unwrap_or(&extra).to_string();
            let text = if is_windows(src) { win::ps(src, &format!("Get-Content -Raw -LiteralPath '{}'", extra.replace('\'', "''"))) } else { run(src, &format!("cat {}", shell_quote(&extra)), None) };
            if let Ok(t) = text {
                let _ = put_text(dst, &join_remote(dst, folder, &n), &t);
            }
        }
    }
    Ok(dest)
}

/// `ssh src cat` into `ssh dst cat >>`, resuming a part already there.
fn pipe_copy(src: &Instance, dst: &Instance, path: &str, part: &str) -> Result<(), String> {
    let have = remote_size(dst, part);
    let mut reader = ssh(src, &format!("tail -c +{} {}", have + 1, shell_quote(path)), None).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| t!("start ssh: {error}", error = e))?;
    let out = reader.stdout.take().ok_or("no output")?;
    let mut writer = ssh(dst, &format!("cat >> {}", shell_quote(part)), None).stdin(Stdio::from(out)).stderr(Stdio::piped()).spawn().map_err(|e| t!("start ssh: {error}", error = e))?;
    let w = writer.wait().map_err(|e| e.to_string())?;
    let r = reader.wait_with_output().map_err(|e| e.to_string())?;
    if !r.status.success() {
        return Err(t!("Reading the backup on {name} failed: {error}", name = src.name, error = String::from_utf8_lossy(&r.stderr).trim()));
    }
    if !w.success() {
        return Err(t!("Writing the copy on {name} failed.", name = dst.name));
    }
    Ok(())
}

/// The source sends the file itself: a key made for this one copy is
/// allowed on the target (restricted) and given to the source, then both
/// are removed.
/// The host-key pattern known_hosts uses for `host` on `port`.
fn host_pattern(host: &str, port: u16) -> String {
    if port == 22 { host.to_string() } else { format!("[{host}]:{port}") }
}

/// The keys this Platform Manager pinned for `pattern`, from the output of
/// `ssh-keygen -F <pattern>`, as plain `<pattern> <type> <key>` lines (a
/// hashed host name is written out again; markers like @revoked are left).
fn pinned_lines(found: &str, pattern: &str) -> String {
    found
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('@'))
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.len() >= 3).then(|| format!("{pattern} {} {}\n", f[1], f[2]))
        })
        .collect()
}

/// `dst`'s host keys as this Platform Manager pinned them.
fn pinned_host_keys(dst: &Instance) -> Result<String, String> {
    let pattern = host_pattern(&dst.host, dst.port);
    let out = Command::new("ssh-keygen").args(["-F", &pattern, "-f"]).arg(known_hosts()).output().map_err(|e| format!("ssh-keygen: {e}"))?;
    let lines = pinned_lines(&String::from_utf8_lossy(&out.stdout), &pattern);
    if lines.is_empty() {
        return Err(t!("This computer has no pinned host key for {name}, so the other server could not check whom it sends the backup to. Connect to {name} from here once, or copy through this computer instead.", name = dst.name));
    }
    Ok(lines)
}

/// The scp the source server runs: only `dst`'s pinned keys in a known_hosts
/// file of their own (`known` on the source), checked strictly.
fn direct_copy_command(dst: &Instance, key: &str, known: &str, path: &str, part: &str) -> String {
    format!(
        "scp -q -i {} -P {} -o StrictHostKeyChecking=yes -o UserKnownHostsFile={} -o GlobalKnownHostsFile=/dev/null -o BatchMode=yes {} {}",
        shell_quote(key),
        dst.port,
        shell_quote(known),
        shell_quote(path),
        shell_quote(&format!("{}@{}:{}", dst.user, dst.host, part))
    )
}

fn direct_copy(src: &Instance, dst: &Instance, path: &str, part: &str) -> Result<(), String> {
    // Before anything is set up: the source checks dst's key against the one
    // pinned here, or there is no copy.
    let known_keys = pinned_host_keys(dst)?;
    let tag = format!("spm-restore-copy-{}", chrono::Utc::now().timestamp_millis());
    let dir = std::env::temp_dir().join(&tag);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let key = dir.join("key");
    let made = Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-C", &tag, "-f"]).arg(&key).output().map_err(|e| format!("ssh-keygen: {e}"))?;
    if !made.status.success() {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(t!("A key for the copy could not be made on this computer.").into());
    }
    let public = std::fs::read_to_string(key.with_extension("pub")).map_err(|e| e.to_string())?;
    let private = std::fs::read_to_string(&key).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&dir);
    let cleanup = || {
        let _ = run(dst, &format!("sed -i '/{tag}/d' ~/.ssh/authorized_keys"), None);
        let _ = run(src, &format!("rm -f ~/.{tag} ~/.{tag}.known_hosts"), None);
    };
    let r = (|| -> Result<(), String> {
        run(dst, &format!("mkdir -p ~/.ssh && chmod 700 ~/.ssh && echo {} >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys", shell_quote(&format!("restrict {}", public.trim()))), None)?;
        let base = home(src)?.trim_end_matches('/').to_string();
        let (key_at, known_at) = (format!("{base}/.{tag}"), format!("{base}/.{tag}.known_hosts"));
        put_text(src, &key_at, &private)?;
        put_text(src, &known_at, &known_keys)?;
        run(src, &direct_copy_command(dst, &key_at, &known_at, path, part), None)
            .map(|_| ())
            .map_err(|e| t!("{source} could not send it to {target} ({error}). Copy through this computer instead.", source = src.name, target = dst.name, error = e))
    })();
    cleanup();
    r
}

#[cfg(test)]
mod direct_copy_tests {
    use super::*;

    fn dst(port: u16) -> Instance {
        serde_json::from_value(serde_json::json!({"id": "b", "name": "Plant B", "color": "#6b4fa0", "host": "plantb.local", "port": port, "user": "ops"})).unwrap()
    }

    #[test]
    fn the_source_checks_the_pinned_key_strictly() {
        let c = direct_copy_command(&dst(2242), "/home/ops/.k", "/home/ops/.k.known_hosts", "/var/backups/a b.sentient-backup", "/var/backups/a b.part");
        assert!(c.contains("-o StrictHostKeyChecking=yes"), "{c}");
        assert!(c.contains("-o UserKnownHostsFile='/home/ops/.k.known_hosts'"), "{c}");
        assert!(c.contains("-o GlobalKnownHostsFile=/dev/null"), "{c}");
        assert!(!c.contains("accept-new") && !c.contains("UserKnownHostsFile=/dev/null"), "{c}");
        assert!(c.contains("-P 2242"));
        assert!(c.ends_with("'/var/backups/a b.sentient-backup' 'ops@plantb.local:/var/backups/a b.part'"), "{c}");
    }

    #[test]
    fn pinned_keys_are_written_for_the_host_as_the_source_names_it() {
        let found = "# Host [plantb.local]:2242 found: line 3\n|1|abc=|def= ssh-ed25519 AAAAC3Nz\n@revoked * ssh-rsa AAAAB3\n[plantb.local]:2242 ecdsa-sha2-nistp256 AAAAE2 comment\n";
        assert_eq!(pinned_lines(found, "[plantb.local]:2242"), "[plantb.local]:2242 ssh-ed25519 AAAAC3Nz\n[plantb.local]:2242 ecdsa-sha2-nistp256 AAAAE2\n");
        assert_eq!(pinned_lines("", "x"), "");
        assert_eq!(host_pattern("plantb.local", 22), "plantb.local");
        assert_eq!(host_pattern("10.0.0.5", 2242), "[10.0.0.5]:2242");
    }
}

/// Ask the restore running on the server to stop before its switch.
pub fn restore_cancel(inst: &Instance) -> Result<(), String> {
    spm_job(inst, "restore-cancel").map(|_| ())
}

/// The backups in another folder on the server.
pub fn backups_in(inst: &Instance, folder: &str) -> Result<Vec<crate::backups::Entry>, String> {
    #[cfg(debug_assertions)]
    if let Some(t) = std::env::var_os("SPM_DEBUG_REMOTE_BACKUPS") {
        return serde_json::from_str::<RemoteBackups>(&t.to_string_lossy()).map(|b| b.list).map_err(|e| e.to_string());
    }
    let out = spm_job(inst, &format!("backup-list {}", job_arg(folder)?))?;
    let line = out.lines().rev().find(|l| l.trim_start().starts_with('[')).ok_or_else(|| no_answer(&out))?;
    serde_json::from_str(line).map_err(|e| t!("unexpected answer from the server: {error}", error = e))
}

/// Copy a backup from a server into `folder` on this computer (another
/// instance's backup restored here), with its `.sha256`.
pub fn download_backup(src: &Instance, path: &str, folder: &Path, progress: &(dyn Fn(u64, u64) + Sync)) -> Result<PathBuf, String> {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path).to_string();
    let total = remote_size(src, path);
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let dest = folder.join(&name);
    let part = folder.join(format!("{name}.part"));
    let done = std::sync::atomic::AtomicBool::new(false);
    let r = std::thread::scope(|s| {
        s.spawn(|| {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                progress(std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0), total);
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        });
        let r = sftp_batch(src, &format!("reget \"{}\" \"{}\"", sftp_path(src, path), part.display())).or_else(|_| sftp_batch(src, &format!("get \"{}\" \"{}\"", sftp_path(src, path), part.display())));
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        r
    });
    r?;
    if std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0) != total {
        return Err(t!("The copy here does not have the backup's size. Try again.").into());
    }
    std::fs::rename(&part, &dest).map_err(|e| e.to_string())?;
    let _ = sftp_batch(src, &format!("get \"{}.sha256\" \"{}.sha256\"", sftp_path(src, path), dest.display()));
    Ok(dest)
}

/// The restore jobs against the shared test bed (read-only there: a backup
/// is made into /tmp, inspected, pre-checked, uploaded and copied; nothing
/// is restored). SPM_E2E_RESTORE=<instance id>, XDG_CONFIG_HOME with the
/// instances, SPM_AGENT_DIR with the static agent.
#[cfg(test)]
mod restore_live {
    use super::*;

    #[test]
    #[ignore]
    fn restore_jobs_on_the_test_bed() {
        let id = std::env::var("SPM_E2E_RESTORE").expect("SPM_E2E_RESTORE");
        let inst = load().into_iter().find(|i| i.id == id).expect("instance");
        let lines: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let l2 = lines.clone();
        let sink: ProgressFn = std::sync::Arc::new(move |p| {
            let line = match p {
                Progress::Step { name } => format!(">> {name}"),
                Progress::Log { line } => line,
                Progress::Done { message } => format!("done: {message}"),
                Progress::Error { message } => format!("error: {message}"),
                _ => return,
            };
            l2.lock().unwrap().push(line);
        });
        let take = || std::mem::take(&mut *lines.lock().unwrap());
        deploy(&inst, &sink).expect("deploy");
        run(&inst, "rm -rf /tmp/spme && mkdir -p /tmp/spme/up /tmp/spme/copy && chmod 777 /tmp/spme /tmp/spme/up /tmp/spme/copy", None).unwrap();
        // A small, well-formed backup (SPM_E2E_BACKUP, made by the test's
        // script): the test bed's SENTIENT is a stand-in with no schema.
        let fake = PathBuf::from(std::env::var("SPM_E2E_BACKUP").expect("SPM_E2E_BACKUP"));
        let file = upload_backup(&inst, &fake, "/tmp/spme", &|_, _| {}).expect("first upload");
        let file = file.as_str();
        // Inspect: sound, the parts listed and checked.
        let req = crate::restore_flow::Request { file: file.into(), ..Default::default() };
        let args = restore_args(&inst, "restore-inspect", &req, None).unwrap();
        run_followed(&inst, &args, &sink).expect("inspect");
        let got = take();
        let i: crate::restore_flow::Inspection = crate::restore_flow::read_data(&got, "inspect").expect("inspection");
        assert!(i.sound(), "{:?}", i.parts);
        assert!(got.iter().filter(|l| l.starts_with("PART\t")).count() > i.parts.len());
        eprintln!("inspect: {} parts, {} bytes, here {:?}", i.parts.len(), i.file_bytes, i.here);
        // Not a backup.
        run(&inst, "echo nope > /tmp/spme/x.sentient-backup", None).unwrap();
        let bad = crate::restore_flow::Request { file: "/tmp/spme/x.sentient-backup".into(), ..Default::default() };
        let args = restore_args(&inst, "restore-inspect", &bad, None).unwrap();
        assert!(run_followed(&inst, &args, &sink).is_err());
        let u: crate::restore_flow::Unreadable = crate::restore_flow::read_data(&take(), "unreadable").expect("unreadable");
        assert!(matches!(u, crate::restore_flow::Unreadable::NotABackup(_)), "{u:?}");
        // Pre-check: configuration only with Keep (orphans), and everything.
        for scope in [sentient_backup_core::restore_scope::Scope::Configuration, sentient_backup_core::restore_scope::Scope::Everything] {
            let req = crate::restore_flow::Request { file: file.into(), scope: scope.clone(), keep_telemetry: true, safety_backup: true, ..Default::default() };
            let args = restore_args(&inst, "restore-precheck", &req, None).unwrap();
            if let Err(e) = run_followed(&inst, &args, &sink) {
                panic!("precheck: {e}\n{}", take().join("\n"));
            }
            let p: crate::restore_flow::Precheck = crate::restore_flow::read_data(&take(), "precheck").expect("precheck answer");
            eprintln!("precheck {scope:?}: disks {:?}\n  estimate {:?} upgrade {:?} settings {} same {} orphans {:?} live {:?}", p.disks, p.estimate, p.upgrade, p.settings.len(), p.same, p.orphans, p.live);
            assert!(!p.disks.is_empty() && p.disks.iter().all(|d| d.free.is_some()));
        }
        // History answers (an empty list is fine).
        let h = restore_history(&inst).expect("history");
        eprintln!("history: {} entries", h.len());
        // Upload from here, with resume: a partial part first.
        let dir = std::env::temp_dir().join(format!("spme-up-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("up.sentient-backup");
        let data: Vec<u8> = (0..30_000_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&local, &data).unwrap();
        put_text(&inst, "/tmp/spme/up/up.sentient-backup.part", "").unwrap();
        run(&inst, "head -c 10000000 /dev/zero > /tmp/spme/up/up.sentient-backup.part.tmp; true", None).unwrap();
        assert!(can_write(&inst, "/tmp/spme/up").unwrap());
        assert!(!can_write(&inst, "/root/spme").unwrap_or(false));
        let seen = std::sync::Mutex::new(Vec::new());
        let path = upload_backup(&inst, &local, "/tmp/spme/up", &|s, t| seen.lock().unwrap().push((s, t))).expect("upload");
        assert_eq!(remote_size(&inst, &path), data.len() as u64);
        let sum = run(&inst, &format!("sha256sum {path}"), None).unwrap();
        let mine = sentient_backup_core::util::sha256_file(&local).unwrap().0;
        assert!(sum.starts_with(&mine), "{sum} vs {mine}");
        let readings = seen.lock().unwrap().clone();
        eprintln!("upload: {} progress readings, last {:?}", readings.len(), readings.last());
        // Resume: cut the file on the server to a part and send again.
        run(&inst, &format!("head -c 12000000 {path} > {path}.part && rm {path}"), None).unwrap();
        let path = upload_backup(&inst, &local, "/tmp/spme/up", &|_, _| {}).expect("resumed upload");
        assert!(run(&inst, &format!("sha256sum {path}"), None).unwrap().starts_with(&mine));
        // Another instance: the same server as the source. Through this
        // computer works; server to server needs the source to reach the
        // target's address, which inside the test bed (a port mapped on
        // this computer) it does not: the check says so and the copy fails
        // with the plain advice, leaving no key behind.
        run(&inst, "mkdir -p /tmp/spme/copy /tmp/spme/copy2", None).unwrap();
        let p = copy_between(&inst, &inst, file, "/tmp/spme/copy", CopyWay::ThroughHere, &|_, _| {}).expect("copy through here");
        assert_eq!(remote_size(&inst, &p), remote_size(&inst, file));
        eprintln!("copy through this computer: {p}");
        let reach = reaches(&inst, &inst);
        eprintln!("reaches itself at {}:{}: {reach}", inst.host, inst.port);
        match copy_between(&inst, &inst, file, "/tmp/spme/copy2", CopyWay::Direct, &|_, _| {}) {
            Ok(p) => assert!(reach && remote_size(&inst, &p) == remote_size(&inst, file)),
            Err(e) => {
                assert!(!reach && e.contains("Copy through this computer instead"), "{e}");
                assert!(!run(&inst, "grep -c spm-restore-copy ~/.ssh/authorized_keys || true", None).unwrap().trim().starts_with('1'));
                eprintln!("direct copy refused as expected: {e}");
            }
        }
        // Down to this computer.
        let got = download_backup(&inst, file, &dir, &|_, _| {}).expect("download");
        assert_eq!(std::fs::metadata(&got).unwrap().len(), remote_size(&inst, file));
        let _ = run(&inst, "rm -rf /tmp/spme", None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

