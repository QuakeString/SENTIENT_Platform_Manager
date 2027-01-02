// Copyright © 2016-2027 The SENTIENT Authors
//! Password sign-ins that cannot lock the account on the server.
//!
//! Windows locks an account after a few wrong passwords, and the Platform
//! Manager reads a server every few seconds over several ssh calls. So a
//! password is tried once: the first call of a server signs in alone (the
//! others wait for it), one try, one method. A refused password is not sent
//! again until the user enters it again or asks for another try
//! ([`allow`]). Every later ssh call then asks the server without offering
//! the password ("none"), which fails the same way and counts as no try.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};

use super::{Auth, Instance};

#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum Known {
    /// Not signed in since the start, or since the password changed.
    #[default]
    Unknown,
    Works,
    Refused,
}

#[derive(Default)]
struct Entry {
    /// Who signs in where: another user or address starts again.
    who: String,
    known: Known,
    /// The server takes passwords as keyboard-interactive only.
    interactive: bool,
    /// Held by the one first sign-in.
    first: Arc<Mutex<()>>,
}

static SEEN: Mutex<Option<HashMap<String, Entry>>> = Mutex::new(None);

fn seen() -> MutexGuard<'static, Option<HashMap<String, Entry>>> {
    SEEN.lock().unwrap_or_else(|e| e.into_inner())
}

fn with<T>(inst: &Instance, f: impl FnOnce(&mut Entry) -> T) -> T {
    let who = format!("{}|{}|{}", inst.host, inst.port, inst.user);
    let mut g = seen();
    let e = g.get_or_insert_with(HashMap::new).entry(inst.id.clone()).or_default();
    if e.who != who {
        *e = Entry { who, ..Default::default() };
    }
    f(e)
}

/// What a page says after a refusal.
pub fn refused_text() -> String {
    t!("The server refused the password. To avoid locking the account, it is not tried again. Correct it with Edit.").to_string()
}

pub fn is_refused_text(e: &str) -> bool {
    e == refused_text()
}

/// Whether the server refused this instance's password and nobody entered
/// it again since.
pub fn refused(inst: &Instance) -> bool {
    inst.auth == Auth::Password && with(inst, |e| e.known == Known::Refused)
}

pub fn refused_id(id: &str) -> bool {
    seen().as_ref().and_then(|m| m.get(id)).is_some_and(|e| e.known == Known::Refused)
}

/// The user entered the password again, or asked for another try.
pub fn allow(id: &str) {
    let was = {
        let mut g = seen();
        match g.as_mut().and_then(|m| m.get_mut(id)) {
            Some(e) => std::mem::take(&mut e.known) == Known::Refused,
            None => false,
        }
    };
    if was {
        // Its connection gave up: made again on the next use.
        super::conn::close(id);
    }
}

/// Another password: it has not signed in yet.
pub fn changed(id: &str) {
    allow(id);
}

/// ssh's own "refused the sign-in" (not a command's "permission denied").
pub fn is_denied(code: Option<i32>, stderr: &str) -> bool {
    code == Some(255) && (stderr.contains("Permission denied (") || stderr.contains("Too many authentication failures"))
}

/// Only keyboard-interactive is offered: the password was not tried.
fn interactive_only(stderr: &str) -> bool {
    stderr.rsplit_once("Permission denied (").is_some_and(|(_, l)| {
        let l = l.split(')').next().unwrap_or("");
        l.contains("keyboard-interactive") && !l.split(',').any(|m| m == "password")
    })
}

/// A call ended: a refusal there (the password was changed on the server)
/// stops the next ones.
pub fn ended(id: &str, code: Option<i32>, stderr: &str) {
    if !is_denied(code, stderr) {
        return;
    }
    if let Some(e) = seen().as_mut().and_then(|m| m.get_mut(id)) {
        if e.known == Known::Works {
            e.known = Known::Refused;
        }
    }
}

fn options(method: &str) -> Vec<String> {
    ["-o", &format!("PreferredAuthentications={method}"), "-o", "NumberOfPasswordPrompts=1"].map(String::from).to_vec()
}

fn method(inst: &Instance) -> &'static str {
    if with(inst, |e| e.interactive) { "keyboard-interactive" } else { "password" }
}

/// ssh's sign-in options as far as known now, without waiting (the built-in
/// terminal, a password not saved yet).
pub fn options_now(inst: &Instance, once: bool) -> Vec<String> {
    match inst.auth {
        Auth::Key => ["-o", "PreferredAuthentications=publickey"].map(String::from).to_vec(),
        Auth::Password if !once && refused(inst) => options("none"),
        Auth::Password => options(method(inst)),
    }
}

/// ssh's sign-in options for a call with the kept password. Blocking: the
/// first call signs in once to find out whether the password works.
pub fn options_checked(inst: &Instance) -> Vec<String> {
    if inst.auth == Auth::Key {
        return options_now(inst, false);
    }
    let first = with(inst, |e| (e.known == Known::Unknown).then(|| e.first.clone()));
    if let Some(first) = first {
        let _one = first.lock().unwrap_or_else(|e| e.into_inner());
        if with(inst, |e| e.known == Known::Unknown) {
            // ssh would send an empty password without one (a keyring that
            // is still locked): nothing to try, asked again next time.
            if super::secret(&inst.id).is_none() {
                return options("none");
            }
            if !check(inst) {
                // No answer: the call itself says why, without the same
                // long wait again.
                let mut o = vec!["-o".to_string(), "ConnectTimeout=4".to_string()];
                o.extend(options_now(inst, false));
                return o;
            }
        }
    }
    options_now(inst, false)
}

/// Sign in once. False: the server gave no answer about the password.
fn check(inst: &Instance) -> bool {
    for _ in 0..2 {
        // The same words in sh, cmd and PowerShell.
        let out = super::ssh_command(inst, &options_now(inst, false), &[], "exit 0", None).stdout(Stdio::null()).output();
        let Ok(out) = out else { return false };
        let err = String::from_utf8_lossy(&out.stderr);
        if out.status.code() != Some(255) {
            with(inst, |e| e.known = Known::Works);
            return true;
        }
        if !is_denied(out.status.code(), &err) {
            return false;
        }
        if learn(inst, &err) {
            continue;
        }
        with(inst, |e| e.known = Known::Refused);
        return true;
    }
    false
}

/// The refusal named other methods than the one used: whether to try again
/// with the other one (no password was sent).
pub fn learn(inst: &Instance, stderr: &str) -> bool {
    inst.auth == Auth::Password && interactive_only(stderr) && with(inst, |e| !std::mem::replace(&mut e.interactive, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ssh_s_own_refusal_counts() {
        assert!(is_denied(Some(255), "ops@10.0.0.4: Permission denied (publickey,password,keyboard-interactive)."));
        assert!(is_denied(Some(255), "Received disconnect from 10.0.0.4 port 22:2: Too many authentication failures"));
        assert!(!is_denied(Some(1), "cat: /etc/shadow: Permission denied"));
        assert!(!is_denied(Some(255), "ssh: connect to host 10.0.0.4 port 22: Connection timed out"));
        assert!(interactive_only("ops@h: Permission denied (publickey,keyboard-interactive)."));
        assert!(!interactive_only("ops@h: Permission denied (publickey,password,keyboard-interactive)."));
        assert!(!interactive_only("ops@h: Permission denied (publickey)."));
    }

    /// After a refusal no call offers the password, until it is entered
    /// again or the user asks for another try; a password being entered is
    /// tried whatever was before.
    #[test]
    fn a_refused_password_is_not_offered_again() {
        let mut inst = Instance { id: "signin-refused".into(), name: "t".into(), color: super::super::PALETTE[0].into(), os: super::super::Os::Windows, host: "198.51.100.9".into(), port: 22, user: "ops".into(), auth: Auth::Password, key_file: None, key_has_passphrase: false, host_key: None, detected: None };
        let none = |o: Vec<String>| o.iter().any(|a| a == "PreferredAuthentications=none");
        with(&inst, |e| e.known = Known::Works);
        ended(&inst.id, Some(1), "Permission denied");
        assert!(!refused(&inst));
        ended(&inst.id, Some(255), "ops@h: Permission denied (password).");
        assert!(refused(&inst));
        assert!(none(options_checked(&inst)) && none(options_now(&inst, false)));
        assert!(!none(options_now(&inst, true)));
        allow(&inst.id);
        assert!(!refused(&inst));
        with(&inst, |e| e.known = Known::Refused);
        inst.user = "other".into();
        assert!(!refused(&inst));
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Against a scratch sshd (SPM_LOCK_SSH="host port user", its host key
    /// trusted, SPM_TEST_ASKPASS a script printing $SPM_ASKPASS_VALUE,
    /// SPM_TEST_SERVE=1): a wrong password is sent once, however many calls
    /// run at the same time and however long; the right one works after.
    #[test]
    #[ignore]
    fn a_wrong_password_is_sent_once() {
        let spec = std::env::var("SPM_LOCK_SSH").unwrap();
        let v: Vec<&str> = spec.split_whitespace().collect();
        let (log, right) = (std::env::var("SPM_LOCK_LOG").unwrap(), std::env::var("SPM_LOCK_PW").unwrap());
        let tries = || std::fs::read_to_string(&log).unwrap().lines().filter(|l| l.starts_with("Failed password") || l.starts_with("Failed keyboard")).count();
        let (keys, _) = super::super::scan(v[0], v[1].parse().unwrap()).unwrap();
        super::super::trust(&keys).unwrap();
        let inst = Instance { id: "lock".into(), name: "t".into(), color: super::super::PALETTE[0].into(), os: super::super::Os::Linux, host: v[0].into(), port: v[1].parse().unwrap(), user: v[2].into(), auth: Auth::Password, key_file: None, key_has_passphrase: false, host_key: None, detected: Some(Default::default()) };
        let secs: u64 = std::env::var("SPM_LOCK_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(20);
        let round = |inst: &Instance| {
            let all: Vec<_> = (0..6).map(|i| { let inst = inst.clone(); std::thread::spawn(move || if i % 2 == 0 { super::super::status(&inst).map(|_| String::new()) } else { super::super::run(&inst, "echo hi", None) }) }).collect();
            all.into_iter().map(|t| t.join().unwrap()).collect::<Vec<_>>()
        };
        let t0 = tries();
        super::super::set_secret(&inst.id, "wrong");
        let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        while std::time::Instant::now() < end {
            for r in round(&inst) { println!("{r:?}"); }
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
        println!("TRIES wrong={}", tries() - t0);
        let one = tries() - t0;
        allow(&inst.id);
        round(&inst);
        println!("TRIES after try again={}", tries() - t0 - one);
        let t1 = tries();
        assert!(super::super::detect(&inst, Some("wrong2")).is_err());
        println!("TRIES edit form={}", tries() - t1);
        super::super::set_secret(&inst.id, &right);
        let t2 = tries();
        let r = super::super::run(&inst, "echo hi", None);
        println!("RIGHT {r:?} tries={}", tries() - t2);
        assert_eq!(r.unwrap().trim(), "hi");
        assert_eq!((one, tries() - t2), (1, 0));
    }
}
