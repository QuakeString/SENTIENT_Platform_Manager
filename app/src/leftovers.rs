// Copyright © 2016-2026 The SENTIENT Authors

//! What an earlier SENTIENT install left on this computer once its
//! installation record is gone (an uninstall that kept the database, a
//! failed install, a Platform Manager removed by hand), and removing all of
//! it from Setup with one button.
//!
//! Before this, a new install found the old PostgreSQL and ClickHouse still
//! holding their ports and the operator had to remove services, a hidden
//! account, a WSL machine and folders by hand.

use sentient_installer_core::progress::ProgressFn;
#[cfg(windows)]
use sentient_installer_core::progress::Progress;

/// Descriptions of what is left, empty when nothing is. Blocking.
#[cfg(windows)]
pub fn find(default_pg_dir: &std::path::Path) -> Vec<String> {
    use sentient_installer_core::{clickhouse_wsl, distro, native};
    let mut found = native::leftovers(default_pg_dir);
    let disk = clickhouse_wsl::work_dir();
    let size = disk.join("distro").exists().then(|| native::size_words(dir_bytes(&disk)));
    let port = distro::DeployConfig::default().ch_http_port;
    let holds = sentient_installer_core::checks::port_busy(port);
    let account = clickhouse_wsl::ACCOUNT;
    match (clickhouse_wsl::is_installed(), size) {
        (true, Some(size)) if holds => found.push(t!("ClickHouse in WSL2 with its account ({account}) and disk ({size}), holds port {port}", account = account, size = size, port = port)),
        (true, Some(size)) => found.push(t!("ClickHouse in WSL2 with its account ({account}) and disk ({size})", account = account, size = size)),
        (true, None) if holds => found.push(t!("ClickHouse in WSL2 and its account ({account}), holds port {port}", account = account, port = port)),
        (true, None) => found.push(t!("ClickHouse in WSL2 and its account ({account})", account = account)),
        (false, Some(size)) => found.push(t!("ClickHouse's disk in {folder} ({size})", folder = disk.display(), size = size)),
        (false, None) => {}
    }
    if distro::is_registered() {
        found.push(t!("The WSL distribution “{name}” of an earlier Docker install", name = distro::DISTRO));
    }
    found
}

#[cfg(not(windows))]
pub fn find(_: &std::path::Path) -> Vec<String> {
    // Development aid: pretend an earlier install was left (screens).
    #[cfg(debug_assertions)]
    if std::env::var_os("SPM_DEBUG_LEFTOVERS").is_some() {
        return vec![
            "SENTIENT service (SentientServer): installed, stopped".into(),
            "PostgreSQL service (sentient-postgresql): running, holds port 5432".into(),
            "PostgreSQL data in C:\\PostgreSQL\\18 (1.2 GB)".into(),
            "ClickHouse in WSL2 with its account (sentient-ch) and disk (310 MB), holds port 8123".into(),
        ];
    }
    Vec::new()
}

/// The bytes in a folder and everything under it.
#[cfg_attr(not(windows), allow(dead_code))]
fn dir_bytes(dir: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_bytes(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Remove everything [`find`] lists, with every database in it. Cannot be
/// undone. Only for Setup, where no installation record exists.
#[cfg(windows)]
pub fn remove(default_pg_dir: std::path::PathBuf, sink: ProgressFn) -> Result<(), String> {
    use sentient_installer_core::{clickhouse_wsl, distro, native};
    native::remove_leftovers(&sink, &default_pg_dir)?;
    if clickhouse_wsl::is_installed() {
        // With the account's password the account deletes its distro first;
        // without it, the account goes and its machine is stopped below.
        crate::kept::remove_clickhouse(&sink)?;
    } else {
        clickhouse_wsl::remove_guard(&sink);
    }
    let defaults = distro::DeployConfig::default();
    clickhouse_wsl::stop_account_wsl(&sink, &[defaults.ch_http_port, defaults.ch_native_port]);
    for task in [clickhouse_wsl::KEEPALIVE_TASK, "SENTIENT ClickHouse job"] {
        let _ = std::process::Command::new("schtasks.exe").args(["/delete", "/tn", task, "/f"]).output();
    }
    let disk = clickhouse_wsl::work_dir();
    if disk.exists() {
        sink(Progress::Step { name: t!("Deleting {folder}", folder = disk.display()) });
        let mut gone = false;
        for attempt in 0..10u64 {
            if std::fs::remove_dir_all(&disk).is_ok() || !disk.exists() {
                gone = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500 * (attempt + 1)));
        }
        if !gone {
            return Err(t!("Could not delete {folder} (still in use). Restart Windows and press Remove again.", folder = disk.display()));
        }
    }
    if distro::is_registered() {
        sink(Progress::Step { name: t!("Removing the WSL distribution “{name}”", name = distro::DISTRO) });
        let _ = std::process::Command::new("wsl.exe").args(["--terminate", distro::DISTRO]).output();
        let _ = std::process::Command::new("wsl.exe").args(["--unregister", distro::DISTRO]).output();
    }
    crate::secrets::forget_all();
    sink(Progress::Done { message: t!("The earlier install is removed.").into() });
    Ok(())
}

#[cfg(not(windows))]
pub fn remove(_: std::path::PathBuf, _: ProgressFn) -> Result<(), String> {
    Err(t!("Removing an earlier install from Setup is for Windows.").into())
}
