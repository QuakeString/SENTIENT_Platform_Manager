// Copyright © 2016-2026 The SENTIENT Authors

//! The Platform Manager installed without SENTIENT: install SENTIENT
//! (downloaded, or from a package), or remove the Platform Manager again.

use std::path::{Path, PathBuf};

use gpui_kit::component::WindowExt as _;
use gpui_kit::*;

/// SENTIENT Setup in `dir`, an unpacked SENTIENT package.
fn setup_in(dir: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) { "SENTIENT-Setup.exe" } else { "SENTIENT-Setup" };
    Some(dir.join(name)).filter(|p| p.is_file())
}

/// Open the install wizard of this program: with no package next to it, it
/// downloads the SENTIENT version the operator picks from the releases
/// repository. The manager closes so the wizard owns the program files.
pub fn install_sentient(window: &mut Window, cx: &mut App) {
    let started = std::env::current_exe()
        .map_err(|e| e.to_string())
        .and_then(|me| std::process::Command::new(me).args(["--install", "--add-sentient"]).spawn().map_err(|e| e.to_string()));
    match started {
        Ok(_) => cx.quit(),
        Err(e) => window.push_notification(t!("Could not open SENTIENT Setup: {error}", error = e), cx),
    }
}

/// Continue the install that stopped for the WSL restart: Setup opens on
/// its install step with the saved plan (`--resume`, as the entry that runs
/// after sign-in does). The manager closes, as for a new install.
pub fn resume_install(window: &mut Window, cx: &mut App) {
    let started = std::env::current_exe()
        .map_err(|e| e.to_string())
        .and_then(|me| std::process::Command::new(me).arg("--resume").spawn().map_err(|e| e.to_string()));
    match started {
        Ok(_) => cx.quit(),
        Err(e) => window.push_notification(t!("Could not open SENTIENT Setup: {error}", error = e), cx),
    }
}

/// Ask for an unpacked SENTIENT package and start its Setup (no internet).
pub fn install_sentient_from_package(window: &mut Window, cx: &mut App) {
    let handle = window.window_handle();
    let start = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(std::path::PathBuf::from);
    let rx = crate::chooser::open(
        cx,
        crate::chooser::Ask { title: t!("Choose the SENTIENT package folder"), start: start.as_deref(), directory: true },
        PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(t!("Choose the SENTIENT package folder").into()) },
    );
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(paths))) = rx.await else { return };
        let Some(dir) = paths.into_iter().next() else { return };
        let message = match setup_in(&dir) {
            Some(setup) => match std::process::Command::new(&setup).args(["--install", "--add-sentient"]).current_dir(&dir).spawn() {
                Ok(_) => return,
                Err(e) => t!("Could not start {program}: {error}", program = setup.display(), error = e),
            },
            None => t!(
                "{folder} is not a SENTIENT package: choose the unpacked folder that holds SENTIENT-Setup and payload.",
                folder = dir.display()
            ),
        };
        let _ = cx.update_window(handle, |_, window, cx| window.push_notification(message, cx));
    })
    .detach();
}

/// Confirm, then remove the Platform Manager and close it.
pub fn remove_manager(window: &mut Window, cx: &mut App) {
    crate::modal::alert(window, cx, |dialog, _, _| {
        let (title, text) = if crate::store::is_store() {
            (t!("Remove the Platform Manager's helper?"), t!("Its administrator copy and its sign-in task are removed, and it closes. The app stays in Start until you uninstall it there."))
        } else {
            (t!("Remove the Platform Manager?"), t!("Its shortcuts and the program are removed from this computer. SENTIENT is not installed, so nothing else changes."))
        };
        dialog
            .title(title)
            .description(text)
            .confirm()
            .ok_text(t!("Remove"))
            .on_ok(|_, _, cx| {
                cx.spawn(async move |cx| {
                    let sink = sentient_installer_core::progress::noop();
                    let _ = cx.background_spawn(async move { crate::maintenance_ops::run_remove_manager(sink) }).await;
                    let _ = cx.update(|cx| cx.quit());
                })
                .detach();
                true
            })
    });
}
