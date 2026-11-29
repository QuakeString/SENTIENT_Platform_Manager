// Copyright © 2016-2026 The SENTIENT Authors

//! Texts the core crates show through the window (their `label()` and
//! `about()` words), listed here so scripts/i18n.py extracts them. The core
//! crates stay English; the window translates them where it shows them, with
//! crate::i18n::tr_dyn.

#[allow(dead_code)]
fn listed() {
    // sentient_installer_core::releases::Channel
    t!("Stable");
    t!("Release candidate");
    t!("Nightly");
    t!("Full releases only.");
    t!("Also release candidates: new features before they are final.");
    t!("The newest build of the development branch, every night. For testing.");
    // sentient_installer_core::distro::move_data::Store
    t!("SENTIENT files");
    t!("Backups");
    // sentient_installer_core::stack::Flavor
    t!("PostgreSQL only");
    // sentient_installer_core::licence_version::Coverage
    t!("Covered by your licence");
    t!("Needs a new licence");
    t!("No licence installed");
    t!("Licence not checked");
}
