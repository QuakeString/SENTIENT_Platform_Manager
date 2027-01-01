// Copyright © 2016-2026 The SENTIENT Authors

//! Checking for updates: SENTIENT and the Platform Manager itself, on the
//! channel the operator chose (sentient_installer_core::releases), by hand
//! from the Update screen and once a day while the manager is open.
//!
//! What was found is shared by the Update screen and the notice bar above
//! every screen ([`UpdateState`]). A notice the operator dismisses stays
//! away for that version only: the next one shows again.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(feature = "gui")]
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use sentient_installer_core::manifest;
use sentient_installer_core::progress::{Progress, ProgressFn};
use sentient_installer_core::gateway;
use sentient_installer_core::releases::{self, Channel, Release};
use sentient_installer_core::signing::{self, Product};

/// How often the daily check runs, and how often the manager looks whether
/// it is due.
const DAILY: Duration = Duration::from_secs(24 * 3600);
const TICK: Duration = Duration::from_secs(15 * 60);
/// What a check found is used this long; a page opened later, and the
/// ticker, look again (the release lists' own cache has the same window,
/// so this asks GitHub at most as often as before).
const FRESH: Duration = Duration::from_secs(30 * 60);

/// This program's version: the release tag CI builds it from
/// (`SPM_VERSION`, e.g. `0.8.0-rc6`), else the crate's.
/// The commit this build is from, short (build.rs).
pub fn build_commit() -> &'static str {
    env!("SPM_BUILD_COMMIT")
}

/// The day this build was made, UTC, YYYY-MM-DD, or "unknown" (build.rs).
pub fn build_date() -> &'static str {
    env!("SPM_BUILD_DATE")
}

/// "release" or "debug": how this program was compiled.
pub fn build_profile() -> &'static str {
    if cfg!(debug_assertions) { "debug" } else { "release" }
}

/// The version lines About copies for a support request: version, build,
/// and the system it runs on.
pub fn version_info() -> String {
    format!(
        "SENTIENT Platform Manager {}\nCommit: {}\nBuilt: {} ({})\nSystem: {} {}",
        manager_version(),
        build_commit(),
        build_date(),
        build_profile(),
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
}

pub fn manager_version() -> &'static str {
    // Development aid: act as another version (screens that compare them).
    #[cfg(debug_assertions)]
    {
        static DEBUG: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        if let Some(v) = DEBUG.get_or_init(|| std::env::var("SPM_DEBUG_VERSION").ok().filter(|v| !v.is_empty())) {
            return v.as_str();
        }
    }
    option_env!("SPM_VERSION").filter(|v| !v.is_empty()).unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// The operator's choices and what they dismissed, kept per computer
/// (Windows) or per user (Linux, where the manager runs as the user).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Prefs {
    #[serde(default)]
    pub channel: Channel,
    /// Check once a day while the manager is open.
    #[serde(default = "yes")]
    pub daily: bool,
    #[serde(default)]
    pub dismissed_sentient: Option<String>,
    #[serde(default)]
    pub dismissed_manager: Option<String>,
    #[serde(default)]
    pub dismissed_gateway: Option<String>,
    /// Unix seconds of the last check that reached the release site.
    #[serde(default)]
    pub last_check: u64,
    /// Updates download only what changed (sentient_installer_core::delta);
    /// off: always the complete files.
    #[serde(default = "yes")]
    pub delta: bool,
    /// "light", "dark" or "system" (the default).
    #[serde(default)]
    pub theme: Option<String>,
}

fn yes() -> bool {
    true
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { channel: Channel::Stable, daily: true, dismissed_sentient: None, dismissed_manager: None, dismissed_gateway: None, last_check: 0, delta: true, theme: None }
    }
}

/// Where the manager keeps its own small files (this one, the last backup).
pub fn prefs_dir() -> PathBuf {
    prefs_path().parent().map(|p| p.to_path_buf()).unwrap_or_default()
}

fn prefs_path() -> PathBuf {
    #[cfg(windows)]
    {
        crate::mode::installation_record().with_file_name("updates.json")
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("sentient-platform-manager")
            .join("updates.json")
    }
}

impl Prefs {
    pub fn load() -> Prefs {
        std::fs::read_to_string(prefs_path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let path = prefs_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }

    fn due(&self) -> bool {
        self.daily && now().saturating_sub(self.last_check) >= DAILY.as_secs()
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A newer version on the channel.
#[derive(Debug, Clone)]
pub struct Offer {
    pub version: String,
    /// The release tag (`nightly` for a nightly), what downloads name.
    pub tag: String,
    pub date: String,
    pub notes: String,
    pub page: String,
    /// The Platform Manager's installer for this computer.
    pub installer: Option<releases::Asset>,
    /// The installer's published SHA-256 (lower-case hex).
    pub sha256: Option<String>,
    /// The installer's signature file (`<installer>.minisig`).
    pub signature: Option<releases::Asset>,
    /// The delta update of `installer` from the running version, and its
    /// signature ([`delta_name`]), when the release has one.
    pub delta: Option<(releases::Asset, releases::Asset)>,
    /// The release carries no signature: it is from before releases were
    /// signed (crate::signing's rule decides whether it may be used).
    pub unsigned: bool,
    /// The feed holds a signed release of this product: an unsigned one is
    /// then refused.
    pub signing_started: bool,
    /// The notes of every version from the installed one (left out) to this
    /// one, newest first: what updating brings ("What's new").
    pub between: Vec<crate::notes::Notes>,
    /// A Docker install: the image of this version is not on Docker Hub
    /// yet, so it cannot be pulled (the screen says so instead of updating).
    pub image_missing: bool,
    /// SENTIENT's build version, when its manifest names it (read for
    /// native installs and nightlies): what the licence is compared with
    /// (sentient_installer_core::licence_version::build_version).
    pub build_version: Option<String>,
    /// The manifest's `min_glibc` (read for native installs): the oldest
    /// glibc its Linux server runs on (sentient_installer_core::glibc).
    pub min_glibc: Option<String>,
}

impl Offer {
    /// The build version a licence must cover to run this offer.
    pub fn licence_build(&self) -> String {
        sentient_installer_core::licence_version::build_version(self.build_version.as_deref(), &self.version)
    }
}

impl Offer {
    fn from(r: &Release, version: String) -> Offer {
        Offer {
            version,
            tag: r.tag_name.clone(),
            date: r.date(),
            notes: r.summary(),
            page: r.html_url.clone(),
            installer: None,
            sha256: None,
            signature: None,
            delta: None,
            unsigned: false,
            signing_started: false,
            between: Vec::new(),
            image_missing: false,
            build_version: None,
            min_glibc: None,
        }
    }

    /// Why this offer cannot be taken here (None: it can).
    pub fn blocker(&self) -> Option<String> {
        self.image_missing.then(|| sentient_installer_core::dockerhub::not_published(&self.version))
    }
}

/// The published SHA-256 of `asset`: GitHub's digest, else the checksum
/// table of the release notes (`| \`name\` | size | \`hex\` |`).
pub(crate) fn published_sha256(r: &Release, asset: &releases::Asset) -> Option<String> {
    if let Some(d) = asset.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")) {
        return Some(d.to_lowercase());
    }
    let body = r.notes();
    body.lines().find(|l| l.contains(&format!("`{}`", asset.name))).and_then(|l| {
        l.split('`').map(str::trim).find(|p| p.len() == 64 && p.bytes().all(|b| b.is_ascii_hexdigit())).map(str::to_lowercase)
    })
}

/// A marker that this computer has seen a signed release of `product`: from
/// then on an unsigned one is refused even if the feed stops showing
/// signatures (crate::signing).
fn signed_seen_flag(product: Product) -> PathBuf {
    prefs_dir().join(match product {
        Product::Sentient => "signed-releases-seen-sentient",
        Product::Manager => "signed-releases-seen-manager",
    })
}

/// Whether signing has begun for `product`: the feed holds a signed release
/// of it, or this computer saw one before. Remembers a first sighting.
pub fn signing_started(all: Option<&[Release]>, product: Product) -> bool {
    let flag = signed_seen_flag(product);
    if flag.exists() {
        return true;
    }
    let in_feed = all.is_some_and(|all| signing::signing_started(all, product));
    if in_feed {
        if let Some(dir) = flag.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&flag, b"");
    }
    in_feed
}

/// One check's answer for each product: `Ok(None)` is "up to date".
#[derive(Debug, Clone)]
pub struct Found {
    pub sentient: Result<Option<Offer>, String>,
    pub manager: Result<Option<Offer>, String>,
    /// On Stable: a newer release candidate that the channel leaves out, so
    /// the screen can say one exists.
    pub sentient_candidate: Option<String>,
    pub manager_candidate: Option<String>,
    /// The newest gateway release on the channel (crate's Gateway screen
    /// installs or updates to it), and the gateway installed here.
    pub gateway: Result<Option<gateway::Offer>, String>,
    /// Every gateway version on the channel, newest first, for a new
    /// install's choice (empty: the list could not be had).
    pub gateway_versions: Vec<gateway::Offer>,
    /// Which gateway each SENTIENT needs.
    pub compatibility: sentient_installer_core::compatibility::Compatibility,
    pub gateway_installed: Option<String>,
    /// Only the older Python gateway is here: any release is its update.
    pub gateway_older: bool,
    /// The release list is an old one: GitHub refused or could not be
    /// reached (its note says how old). The offers are from that list.
    pub stale: Option<sentient_installer_core::fetch_cache::Stale>,
    pub at: u64,
}

/// The version the gateway notice compares with: the only gateway's, or of
/// several the oldest of those updated from here. None: no gateway;
/// empty: its version is not known.
fn oldest(all: Vec<gateway::Status>) -> Option<String> {
    let several = all.len() > 1;
    let ours = all.into_iter().filter(|s| !several || s.managed || gateway::packaged_service(s));
    ours.map(|s| s.version.unwrap_or_default()).min_by(|a, b| a.is_empty().cmp(&b.is_empty()).then_with(|| releases::compare(a, b)))
}

/// Look on the channel. Blocking: run it in the background.
/// `installed` is SENTIENT's version here (None when it is not installed);
/// `native` says whether this computer needs a package for its system.
/// `force`: "Check for updates" or a page's refresh was pressed, so the
/// release list is asked for again even inside its 30 minutes (at most once
/// a minute).
pub fn check_with(channel: Channel, installed: Option<String>, native: bool, force: bool) -> Found {
    // Renders: offers without a signature, before signing began
    // ("unsigned") or after ("refused").
    #[cfg(debug_assertions)]
    if let Ok(kind) = std::env::var("SPM_DEBUG_UNSIGNED_OFFER") {
        let offer = |version: &str| Offer {
            version: version.into(),
            tag: version.into(),
            date: "2026-11-14".into(),
            notes: String::new(),
            page: String::new(),
            installer: Some(releases::Asset { name: "SENTIENT-Setup-manager".into(), browser_download_url: String::new(), size: 1, digest: None }),
            sha256: None,
            signature: None,
            delta: None,
            unsigned: true,
            signing_started: kind == "refused",
            between: Vec::new(),
            image_missing: false,
            build_version: None,
            min_glibc: None,
        };
        return Found {
            sentient: Ok(installed.is_some().then(|| offer("4.4.0.2"))),
            manager: Ok(Some(offer("0.9.0"))),
            sentient_candidate: None,
            manager_candidate: None,
            gateway: Ok(None),
            gateway_versions: Vec::new(),
            compatibility: Default::default(),
            gateway_installed: None,
            gateway_older: false,
            stale: None,
            at: now(),
        };
    }
    // One list serves both products: they share the repository.
    let listed = releases::list(releases::SENTIENT_REPO, force);
    let stale = listed.as_ref().ok().and_then(|l| l.stale.clone());
    let all = listed.map(|l| l.value);
    let (sentient, sentient_candidate) = match (&installed, &all) {
        (None, _) => (Ok(None), None),
        // Docker without GitHub's list: the newest image tag.
        (Some(v), Err(e)) if !native => (docker_offer(channel, v, force).map_err(|_| e.clone()), None),
        (Some(_), Err(e)) => (Err(e.clone()), None),
        (Some(v), Ok(all)) => {
            let offer = sentient_offer(all, channel, v, native, force);
            let candidate = (channel == Channel::Stable)
                .then(|| sentient_offer(all, Channel::Candidate, v, native, false).ok().flatten())
                .flatten()
                .filter(|c| offer.as_ref().ok().and_then(|o| o.as_ref()).is_none_or(|o| releases::compare(&c.version, &o.version).is_gt()))
                .map(|c| c.version);
            (offer, candidate)
        }
    };
    let (manager, manager_candidate) = match &all {
        // The Microsoft Store updates the Store build: nothing to offer.
        _ if crate::store::is_store() => (Ok(None), None),
        Err(e) => (Err(e.clone()), None),
        Ok(all) => {
            let offer = newest_manager(all, channel, manager_version());
            let candidate = (channel == Channel::Stable)
                .then(|| newest_manager(all, Channel::Candidate, manager_version()))
                .flatten()
                .filter(|c| offer.as_ref().is_none_or(|o| releases::compare(&c.version, &o.version).is_gt()))
                .map(|c| c.version);
            (Ok(offer), candidate)
        }
    };
    let here = gateway::status();
    // Docker (any gateway off Windows, or a container): Docker Hub's tags
    // stand in when GitHub's list cannot be had.
    let gateway_docker = !cfg!(windows) || here.kind() == "docker";
    // Screens: a canned newest gateway (SPM_DEBUG_GATEWAY_OFFER=<version>).
    #[cfg(debug_assertions)]
    let gateway_offer = match std::env::var("SPM_DEBUG_GATEWAY_OFFER") {
        Ok(v) => Ok(Some(gateway::Offer { date: "2026-11-17".into(), image_missing: std::env::var_os("SPM_DEBUG_GATEWAY_NO_IMAGE").is_some(), ..gateway::Offer::of_tag(v) })),
        Err(_) => gateway::newest_with(channel, gateway_docker, force),
    };
    #[cfg(not(debug_assertions))]
    let gateway_offer = gateway::newest_with(channel, gateway_docker, force);
    // Only a new install chooses.
    let gateway_versions = match &gateway_offer {
        #[cfg(debug_assertions)]
        Ok(Some(o)) if std::env::var_os("SPM_DEBUG_GATEWAY_OFFER").is_some() => {
            std::iter::once(o.clone()).chain(["4.16.2", "4.16.1", "4.14.0"].map(|v| gateway::Offer { date: "2026-11-10".into(), ..gateway::Offer::of_tag(v.into()) })).collect()
        }
        _ => gateway::versions(channel, force).unwrap_or_default(),
    };
    Found {
        sentient,
        manager,
        sentient_candidate,
        manager_candidate,
        gateway: gateway_offer,
        gateway_versions,
        compatibility: sentient_installer_core::compatibility::Compatibility::current(force),
        gateway_older: !here.installed && here.legacy.is_some() && !cfg!(windows),
        gateway_installed: oldest(sentient_installer_core::gateway_many::all()),
        stale,
        at: now(),
    }
}

/// A Docker install's update when GitHub's list cannot be had: the newest
/// image tag on the channel (no notes). Not for Nightly: its one tag names
/// no version to compare.
fn docker_offer(channel: Channel, installed: &str, force: bool) -> Result<Option<Offer>, String> {
    if channel == Channel::Nightly {
        return Err("no nightly from Docker Hub alone".into());
    }
    let tags = sentient_installer_core::dockerhub::tags(sentient_installer_core::dockerhub::SENTIENT_IMAGE, force)?;
    Ok(docker_offer_in(&tags.value, channel, installed))
}

fn docker_offer_in(tags: &[String], channel: Channel, installed: &str) -> Option<Offer> {
    let version = sentient_installer_core::dockerhub::newest(tags, channel)?;
    releases::is_newer(&version, installed, false).then(|| Offer {
        tag: version.clone(),
        version,
        date: String::new(),
        notes: String::new(),
        page: String::new(),
        installer: None,
        sha256: None,
        signature: None,
        delta: None,
        unsigned: false,
        signing_started: false,
        between: Vec::new(),
        image_missing: false,
        build_version: None,
        min_glibc: None,
    })
}

/// The newest SENTIENT on `channel`, for a fresh install on a server
/// (crate::manager::remote_install), from the release list's cache; Docker
/// Hub's tags when GitHub's list cannot be had. Its files are checked on
/// the server, which downloads them (crate::online::download there).
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub fn newest_sentient(channel: Channel) -> Result<Option<String>, String> {
    newest_sentient_with(channel, false)
}

/// [`newest_sentient`]; `force`: a refresh the person asked for (the
/// release list read again inside its 30 minutes, at most once a minute).
pub fn newest_sentient_with(channel: Channel, force: bool) -> Result<Option<String>, String> {
    #[cfg(debug_assertions)]
    if let Ok(v) = std::env::var("SPM_DEBUG_INSTALL_VERSION") {
        return Ok(Some(v));
    }
    match releases::list(releases::SENTIENT_REPO, force) {
        Ok(l) => sentient_offer(&l.value, channel, "0", false, false).map(|o| o.map(|o| o.version)),
        Err(e) => docker_offer(channel, "0", false).map(|o| o.map(|o| o.version)).map_err(|_| e),
    }
}

fn sentient_offer(all: &[Release], channel: Channel, installed: &str, native: bool, force: bool) -> Result<Option<Offer>, String> {
    let candidates = releases::on_channel(all, channel, releases::is_sentient);
    if candidates.is_empty() {
        return match channel {
            Channel::Nightly => Err(t!("No nightly SENTIENT build is published.").into()),
            _ => Ok(None),
        };
    }
    // A release may carry only some systems' files: the newest that has
    // this computer's (its manifest says, and names the version a nightly is).
    for r in candidates.into_iter().take(5) {
        let (version, build_version, min_glibc) = if native || r.is_nightly() {
            let m = manifest::fetch(&manifest::release_url(&r.tag_name))?;
            if native && m.wanted().is_err() {
                continue;
            }
            (m.version, m.build_version, m.min_glibc)
        } else {
            (r.version(), None, None)
        };
        if !releases::is_newer(&version, installed, r.is_nightly()) {
            return Ok(None);
        }
        let mut offer = Offer::from(r, version.clone());
        offer.build_version = build_version;
        offer.min_glibc = min_glibc;
        offer.unsigned = !r.has_asset(&signing::signature_name("manifest.json"));
        offer.signing_started = signing_started(Some(all), Product::Sentient);
        offer.between = if r.is_nightly() {
            vec![crate::notes::Notes::from_release(r, &version)]
        } else {
            crate::notes::between(all, installed, &version, |x| releases::is_sentient(x) && (channel != Channel::Stable || !x.prerelease), Release::version)
        };
        // A Docker install pulls the image: only once it is published
        // (unknown, with Docker Hub out of reach, is not held against it).
        if !native {
            let tag = if r.is_nightly() { releases::NIGHTLY_TAG } else { version.as_str() };
            offer.image_missing = sentient_installer_core::dockerhub::tag_exists(sentient_installer_core::dockerhub::SENTIENT_IMAGE, tag, force) == Ok(false);
        }
        return Ok(Some(offer));
    }
    Ok(None)
}

/// The newest Platform Manager release on `channel` that is newer than
/// `installed`. No nightly manager is published: that channel gets the
/// release candidates.
fn newest_manager(all: &[Release], channel: Channel, installed: &str) -> Option<Offer> {
    let channel = if channel == Channel::Nightly { Channel::Candidate } else { channel };
    let mut candidates = releases::on_channel(all, channel, releases::is_manager);
    // on_channel sorts by the tag; rc10 against rc9 needs the version.
    candidates.sort_by(|a, b| releases::compare(&releases::manager_version_of(b), &releases::manager_version_of(a)));
    let r = candidates.first()?;
    let version = releases::manager_version_of(r);
    if !releases::is_newer(&version, installed, false) {
        return None;
    }
    let mut offer = Offer::from(r, version.clone());
    offer.installer = r.assets.iter().find(|a| installer_for_this_system(&a.name)).cloned();
    // Installed from a package: the release's package of that kind.
    #[cfg(target_os = "linux")]
    if let Some(owner) = crate::self_install::owner_cached().filter(|o| !matches!(o, crate::self_install::PackageOwner::Flatpak(_))) {
        offer.installer = r.assets.iter().find(|a| owner.takes(&a.name)).cloned();
    }
    offer.sha256 = offer.installer.as_ref().and_then(|a| published_sha256(r, a));
    offer.signature = offer.installer.as_ref().and_then(|a| r.assets.iter().find(|s| s.name == signing::signature_name(&a.name)).cloned());
    offer.delta = offer.installer.as_ref().and_then(|a| {
        let name = delta_name(&a.name, installed);
        let find = |n: &str| r.assets.iter().find(|x| x.name == n).cloned();
        find(&name).zip(find(&signing::signature_name(&name))).filter(|(d, _)| d.size < a.size)
    });
    offer.unsigned = offer.signature.is_none();
    offer.signing_started = signing_started(Some(all), Product::Manager);
    offer.between = crate::notes::between(all, installed, &version, |x| releases::is_manager(x) && (channel != Channel::Stable || releases::is_stable(x)), releases::manager_version_of);
    Some(offer)
}

/// The delta update that makes the release's file `name` from version `from`
/// (sentient_installer_core::delta, scripts/make-deltas.py).
pub fn delta_name(name: &str, from: &str) -> String {
    format!("{name}.from-{from}.delta")
}

fn installer_for_this_system(name: &str) -> bool {
    if !name.starts_with("SENTIENT-Setup-manager") {
        return false;
    }
    if cfg!(windows) {
        name.ends_with(".exe")
    } else {
        name.ends_with("-linux-x86_64") && cfg!(target_arch = "x86_64")
    }
}

/// The steps "Update and restart" shows.
pub const SELF_UPDATE_STEPS: [&str; 4] =
    [en!("Checking the download address"), en!("Downloading"), en!("Checking the file"), en!("Replacing the program and reopening")];

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
}

/// What the Store build says about its own updates.
pub const STORE_UPDATES: &str = en!("Updates come from the Microsoft Store.");

/// [`STORE_UPDATES`] in the current language, to show.
pub fn store_updates() -> &'static str {
    t!("Updates come from the Microsoft Store.")
}

/// Download `asset` of the Platform Manager `offer` to `file`.
fn fetch(offer: &Offer, asset: &releases::Asset, file: &std::path::Path, sink: &ProgressFn) -> Result<(), String> {
    let url = asset.browser_download_url.clone();
    let response = sentient_installer_core::cancel::wait(move || sentient_installer_core::net::agent().get(&url).set("User-Agent", "SENTIENT-Platform-Manager").call().map_err(|e| e.to_string()))
        .map_err(|e| t!("The download of Platform Manager {version} could not start ({error}). Nothing was changed.", version = offer.version, error = e))?;
    let mut reader = sentient_installer_core::cancel::Reader::new(response.into_reader());
    let mut out = std::fs::File::create(file).map_err(|e| format!("create {}: {e}", file.display()))?;
    let mut copied: u64 = 0;
    let mut buf = vec![0u8; 256 * 1024];
    let incomplete = |copied: u64| {
        t!(
            "The download of Platform Manager {version} is incomplete ({done} of {size}). Nothing was changed.",
            version = offer.version,
            done = mb(copied),
            size = mb(asset.size)
        )
    };
    loop {
        use std::io::{Read as _, Write as _};
        sentient_installer_core::cancel::check()?;
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(_) => return Err(incomplete(copied)),
        };
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|e| format!("write {}: {e}", file.display()))?;
        copied += n as u64;
        if asset.size > 0 {
            sink(Progress::Percent { value: copied as f32 / asset.size as f32 });
            // A log line every 10 MB (and at the end), not one per read:
            // a 170 MB download wrote some 18,000 lines.
            let step = 10_000_000;
            if copied / step != (copied - n as u64) / step || copied == asset.size {
                sink(Progress::Log { line: format!("Downloading {} of {}", mb(copied), mb(asset.size)) });
            }
        }
    }
    drop(out);
    if asset.size > 0 && copied != asset.size {
        return Err(incomplete(copied));
    }
    Ok(())
}

/// The new version made from the installed program and the release's delta
/// `delta` (its file and its signature), checked with the release key before
/// it is read. `whole` is where the full download would go; gives the file
/// made: the published program itself, or the package the delta is for,
/// uncompressed (scripts/plain-package.py).
fn from_delta(offer: &Offer, (delta, signature): &(releases::Asset, releases::Asset), whole: &std::path::Path, sink: &ProgressFn) -> Result<PathBuf, String> {
    let package = [".deb", ".rpm", ".pkg.tar.zst"].iter().any(|e| whole.to_string_lossy().ends_with(e));
    // An uncompressed Arch package is named so.
    let made = if package { whole.with_file_name(whole.file_name().unwrap_or_default().to_string_lossy().trim_end_matches(".zst")) } else { whole.to_path_buf() };
    let file = whole.with_file_name(&delta.name);
    sink(Progress::Step { name: SELF_UPDATE_STEPS[1].into() });
    sink(Progress::Log { line: format!("Delta update from {}: {} instead of {}.", manager_version(), mb(delta.size), mb(offer.installer.as_ref().map_or(0, |a| a.size))) });
    fetch(offer, delta, &file, sink)?;
    let done = (|| {
        let data = std::fs::read(&file).map_err(|e| format!("read {}: {e}", file.display()))?;
        let signature = signing::fetch_signature(&signature.browser_download_url)?;
        // A delta always has a signature: there were none before signing began.
        signing::check(&delta.name, &data, signature.as_deref(), true)?;
        drop(data);
        let sha256 = if package { None } else { offer.sha256.as_deref() };
        sentient_installer_core::delta::apply(&file, &|_| crate::self_install::manager_exe(), &made, sha256)
    })();
    let _ = std::fs::remove_file(&file);
    done.map(|()| made)
}

/// Download the Platform Manager `offer` and hand over to it: it replaces
/// this program and starts the manager again (`--self-update`). Returns
/// once the new program runs; the caller then quits. The file is checked
/// against its published SHA-256 before anything is replaced; without one
/// it is not used.
pub fn install_manager(offer: &Offer, sink: &ProgressFn) -> Result<(), String> {
    if crate::store::is_store() {
        return Err(store_updates().into());
    }
    // Installed from a package: updated with that package manager (below);
    // a Flatpak through Flatpak.
    #[cfg(target_os = "linux")]
    let owner = crate::self_install::owner_cached();
    #[cfg(target_os = "linux")]
    if let Some(crate::self_install::PackageOwner::Flatpak(_)) = &owner {
        return Err(t!("This Platform Manager is a Flatpak: Flatpak updates it (Software, or flatpak update).").into());
    }
    let [address, downloading, checking, replacing] = SELF_UPDATE_STEPS;
    sink(Progress::Step { name: address.into() });
    let asset = offer
        .installer
        .clone()
        .ok_or_else(|| t!("Platform Manager {version} has no installer for this computer. Nothing was changed.", version = offer.version))?;
    let expected = offer
        .sha256
        .clone()
        .ok_or_else(|| t!("Platform Manager {version} has no published checksum, so its download cannot be checked. Nothing was changed.", version = offer.version))?;
    let dir = std::env::temp_dir().join(format!("sentient-manager-{}", offer.version));
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let whole = dir.join(&asset.name);
    // The delta first; whatever is wrong with it, the whole file is downloaded.
    let file = match offer.delta.as_ref().filter(|_| sentient_installer_core::delta::enabled()).map(|d| from_delta(offer, d, &whole, sink)) {
        // A package comes uncompressed: another file than the published one,
        // checked by its signed delta.
        #[cfg(target_os = "linux")]
        Some(Ok(package)) if owner.is_some() => {
            if let Some(script) = owner.as_ref().and_then(|o| o.install_script(&package)) {
                sink(Progress::Step { name: checking.into() });
                sentient_installer_core::cancel::close()?;
                sink(Progress::Step { name: replacing.into() });
                return install_package(offer, &package, &script, sink);
            }
            package
        }
        Some(Ok(file)) => file,
        other => {
            if let Some(Err(e)) = other {
                if sentient_installer_core::cancel::is_cancelled() {
                    return Err(e);
                }
                sink(Progress::Log { line: format!("No delta update ({e}): downloading the whole program.") });
            }
            sink(Progress::Step { name: downloading.into() });
            fetch(offer, &asset, &whole, sink)?;
            whole
        }
    };
    sink(Progress::Step { name: checking.into() });
    let actual = manifest::sha256_file(&file)?;
    if actual != expected {
        let _ = std::fs::remove_file(&file);
        return Err(t!("The downloaded Platform Manager {version} is damaged (its checksum does not match the published one). Nothing was changed.", version = offer.version));
    }
    // Its signature, by crate::signing's rule; refused before it is run.
    let refuse = |e: String| {
        let _ = std::fs::remove_file(&file);
        e
    };
    let signature = match &offer.signature {
        Some(a) => signing::fetch_signature(&a.browser_download_url).map_err(|e| refuse(t!("The signature of Platform Manager {version}: {error}. Nothing was changed.", version = offer.version, error = e)))?,
        None => None,
    };
    let data = std::fs::read(&file).map_err(|e| refuse(format!("read {}: {e}", file.display())))?;
    let what = format!("Platform Manager {}", offer.version);
    let trust = signing::check(&what, &data, signature.as_deref(), offer.signing_started || signing_started(None, Product::Manager)).map_err(refuse)?;
    drop(data);
    if let Some(w) = trust.warning(&what) {
        sink(Progress::Log { line: w });
    }
    // Windows: the installer's Authenticode signature too, before it runs.
    #[cfg(windows)]
    if let Some(w) = crate::authenticode::check(&file).map_err(|e| refuse(t!("{what} is not used: {error}. Nothing was changed.", what = what, error = e)))? {
        sink(Progress::Log { line: format!("{what}: {w} (allowed until releases are code-signed).") });
    }
    // Nothing has been changed until here: a Cancel is obeyed up to this line.
    sentient_installer_core::cancel::close()?;
    #[cfg(target_os = "linux")]
    if let Some(script) = owner.as_ref().and_then(|o| o.install_script(&file)) {
        sink(Progress::Step { name: replacing.into() });
        return install_package(offer, &file, &script, sink);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755));
    }
    sink(Progress::Step { name: replacing.into() });
    std::process::Command::new(&file)
        .args(["--self-update", "--from", manager_version()])
        .spawn()
        .map_err(|e| format!("start {}: {e}", file.display()))?;
    Ok(())
}

/// A Platform Manager installed from a package: install the downloaded,
/// checked package `file` with the package manager as root (`script`, one
/// password prompt: pkexec), note the new version in the installation
/// record and start the new program; the caller then quits.
#[cfg(target_os = "linux")]
fn install_package(offer: &Offer, file: &std::path::Path, script: &str, sink: &ProgressFn) -> Result<(), String> {
    sink(Progress::Log { line: "Waiting for the administrator password: the package manager installs the update.".into() });
    sentient_installer_core::privileged::run(sink, script).map_err(|e| {
        t!("Platform Manager {version} was downloaded and checked, but installing its package did not finish ({error}). The installed version is unchanged.", version = offer.version, error = e)
    })?;
    let _ = std::fs::remove_file(file);
    crate::self_install::refresh_operator_screen(sink);
    if let Some(mut record) = crate::installation::InstallationRecord::load() {
        record.manager_version = offer.version.clone();
        if let Ok(json) = serde_json::to_string_pretty(&record) {
            let _ = crate::self_install::write_record(&crate::installation::record_path(), &json);
        }
    }
    // The new program starts once this one has quit (the caller quits on
    // Ok): started now, it would hand its start to this copy (the tray's
    // lock, crate::background::forward) and end with it.
    let exe = crate::self_install::manager_exe();
    let dir = exe.parent().filter(|d| d.is_dir()).map(|d| d.to_path_buf()).unwrap_or_else(|| "/".into());
    std::process::Command::new("sh")
        .args(["-c", "sleep 3; exec \"$0\" \"$@\""])
        .arg(&exe)
        .args(["--manager", "--updated-from", manager_version()])
        .current_dir(dir)
        .spawn()
        .map_err(|e| t!("Platform Manager {version} is installed; start it again from the menu ({error}).", version = offer.version, error = e))?;
    Ok(())
}

/// `--self-update`, run by the downloaded program: put itself where the
/// manager lives and start it there, telling it which version it replaced
/// (`--updated-from`), so it can say so and list what it changes.
pub fn finish_self_update() -> i32 {
    if crate::store::is_store() {
        eprintln!("{STORE_UPDATES}");
        return 1;
    }
    let args: Vec<String> = std::env::args().collect();
    let from = args.windows(2).find(|w| w[0] == "--from").map(|w| w[1].clone());
    // The previous manager quits once this has started.
    std::thread::sleep(Duration::from_secs(2));
    match crate::self_install::install_manager() {
        Ok(path) => {
            #[cfg(windows)]
            {
                crate::self_install::register_manager_entry(&path);
                // The Start menu entry under its searchable name (SPM).
                crate::self_install::restore_menu_entry(&path);
            }
            crate::self_install::refresh_operator_screen(&sentient_installer_core::progress::noop());
            if let Some(mut record) = crate::installation::InstallationRecord::load() {
                record.manager_version = manager_version().into();
                if let Ok(json) = serde_json::to_string_pretty(&record) {
                    let _ = crate::self_install::write_record(&crate::installation::record_path(), &json);
                }
            }
            let mut cmd = crate::self_install::manager_command(std::path::Path::new(&path));
            cmd.arg("--manager");
            if let Some(from) = from {
                cmd.args(["--updated-from", &from]);
            }
            let _ = cmd.spawn();
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn found_flag() -> PathBuf {
    prefs_dir().join("found-installation")
}

/// Setup installed this Platform Manager beside a SENTIENT it found: the
/// manager says so once when it opens.
pub fn mark_found_installation() {
    let path = found_flag();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, "1");
}

/// Whether to say "Found SENTIENT…" now; the notice shows once.
pub fn take_found_installation() -> bool {
    std::fs::remove_file(found_flag()).is_ok()
}

/// What the manager knows about updates, shared by its screens.
#[cfg(feature = "gui")]
pub struct UpdateState {
    pub prefs: Prefs,
    pub found: Option<Found>,
    pub checking: bool,
    /// The next check was asked for by hand ("Check for updates").
    force_next: bool,
    installed: Option<String>,
    native: bool,
    _tasks: Vec<Task<()>>,
}

#[cfg(feature = "gui")]
impl UpdateState {
    pub fn new(installed: Option<String>, native: bool, cx: &mut Context<Self>) -> Self {
        let mut state = Self { prefs: Prefs::load(), found: None, checking: false, force_next: false, installed, native, _tasks: Vec::new() };
        // Due now (start-up), and every quarter of an hour whether a day passed.
        let ticker = cx.spawn(async move |this, cx| loop {
            // A window left open: what was found goes stale too, so a
            // release published since shows without a restart.
            let due = this.update(cx, |s, _| (s.prefs.due() || (s.prefs.daily && s.found.is_some() && s.stale())) && !s.checking).unwrap_or(false);
            if due {
                this.update(cx, |s, cx| s.check(cx)).ok();
            }
            cx.background_executor().timer(TICK).await;
        });
        state._tasks.push(ticker);
        state
    }

    /// Nothing found yet, or found more than [`FRESH`] ago: a page that
    /// shows an offer checks again when it opens.
    pub fn stale(&self) -> bool {
        self.found.as_ref().is_none_or(|f| now().saturating_sub(f.at) >= FRESH.as_secs())
    }

    /// "Check for updates" pressed: the lists are asked for again, even
    /// inside their 30 minutes (at most once a minute).
    pub fn check_now(&mut self, cx: &mut Context<Self>) {
        self.force_next = true;
        self.check(cx);
    }

    pub fn check(&mut self, cx: &mut Context<Self>) {
        if self.checking {
            return;
        }
        self.checking = true;
        cx.notify();
        let force = std::mem::take(&mut self.force_next);
        let (channel, installed, native) = (self.prefs.channel, self.installed.clone(), self.native);
        let task = cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    // Docker: what the container runs, not its tag ("latest").
                    let installed = installed.map(|v| {
                        crate::installation::InstallationRecord::load()
                            .filter(|r| r.engine == crate::installation::Engine::Docker)
                            .map(|r| crate::installation::comparable_version(&r))
                            .unwrap_or(v)
                    });
                    check_with(channel, installed, native, force)
                })
                .await;
            this.update(cx, |s, cx| {
                s.checking = false;
                if found.sentient.is_ok() || found.manager.is_ok() || found.gateway.is_ok() {
                    s.prefs.last_check = found.at;
                    s.prefs.save();
                }
                s.found = Some(found);
                cx.notify();
            })
            .ok();
        });
        self._tasks.push(task);
    }

    pub fn set_channel(&mut self, channel: Channel, cx: &mut Context<Self>) {
        if self.prefs.channel != channel {
            self.prefs.channel = channel;
            self.prefs.save();
            self.found = None;
            self.check(cx);
        }
    }

    pub fn set_daily(&mut self, daily: bool, cx: &mut Context<Self>) {
        self.prefs.daily = daily;
        self.prefs.save();
        cx.notify();
    }

    /// Delta updates on or off, for the next update already.
    pub fn set_delta(&mut self, on: bool, cx: &mut Context<Self>) {
        self.prefs.delta = on;
        self.prefs.save();
        sentient_installer_core::delta::set_enabled(on);
        cx.notify();
    }

    /// The SENTIENT the channel offers, if any.
    pub fn sentient(&self) -> Option<&Offer> {
        self.found.as_ref().and_then(|f| f.sentient.as_ref().ok()).and_then(Option::as_ref)
    }

    pub fn manager(&self) -> Option<&Offer> {
        self.found.as_ref().and_then(|f| f.manager.as_ref().ok()).and_then(Option::as_ref)
    }

    /// The notices to show above the screens: not dismissed for that version.
    pub fn notices(&self) -> (Option<Offer>, Option<Offer>) {
        let s = self.sentient().filter(|o| self.prefs.dismissed_sentient.as_deref() != Some(&o.version)).cloned();
        let m = self.manager().filter(|o| self.prefs.dismissed_manager.as_deref() != Some(&o.version)).cloned();
        (s, m)
    }

    /// A newer gateway than the one installed here, not dismissed.
    pub fn gateway_notice(&self) -> Option<gateway::Offer> {
        let f = self.found.as_ref()?;
        if f.gateway_older {
            let offer = f.gateway.as_ref().ok()?.as_ref()?;
            return (self.prefs.dismissed_gateway.as_deref() != Some(&offer.version)).then(|| offer.clone());
        }
        // An unknown version is never compared (nor called up to date).
        let installed = f.gateway_installed.as_deref().filter(|v| !v.is_empty())?;
        let offer = f.gateway.as_ref().ok()?.as_ref()?;
        (releases::is_newer(&offer.version, installed, false) && self.prefs.dismissed_gateway.as_deref() != Some(&offer.version))
            .then(|| offer.clone())
    }

    pub fn dismiss_gateway(&mut self, version: String, cx: &mut Context<Self>) {
        self.prefs.dismissed_gateway = Some(version);
        self.prefs.save();
        cx.notify();
    }

    pub fn dismiss_sentient(&mut self, version: String, cx: &mut Context<Self>) {
        self.prefs.dismissed_sentient = Some(version);
        self.prefs.save();
        cx.notify();
    }

    pub fn dismiss_manager(&mut self, version: String, cx: &mut Context<Self>) {
        self.prefs.dismissed_manager = Some(version);
        self.prefs.save();
        cx.notify();
    }

    /// "Release list from 12 min ago: GitHub is limiting requests from this
    /// network." when the offers come from an old list.
    pub fn stale_note(&self) -> Option<String> {
        self.found.as_ref()?.stale.as_ref().map(|s| s.note())
    }

    pub fn last_checked(&self) -> String {
        if self.prefs.last_check == 0 {
            return t!("never").into();
        }
        chrono::DateTime::from_timestamp(self.prefs.last_check as i64, 0)
            .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod manager_offer_tests {
    // Not `super::*`: gpui's own `test` attribute would shadow the standard one.
    use super::{delta_name, docker_offer_in, installer_for_this_system, newest_manager, releases, signing, Channel, Release};

    fn rel(tag: &str, pre: bool) -> Release {
        Release {
            tag_name: tag.into(),
            name: None,
            body: Some("Summary.\n\n### Fixed\n- x".into()),
            html_url: String::new(),
            prerelease: pre,
            draft: false,
            published_at: Some("2026-11-14T10:00:00Z".into()),
            assets: vec![releases::Asset {
                name: if cfg!(windows) { "SENTIENT-Setup-manager-0.8.0.exe".into() } else { "SENTIENT-Setup-manager-0.8.0-linux-x86_64".into() },
                browser_download_url: String::new(),
                size: 1,
                digest: Some("sha256:ab".into()),
            }],
        }
    }

    fn shared_repository() -> Vec<Release> {
        vec![
            rel("4.4.0.2", false),
            rel("spm-v0.8.0-rc9", true),
            rel("spm-v0.8.0-rc11", true),
            rel("gateway-4.16.2", false),
            rel("spm-v0.8.0-rc10", true),
            rel("nightly", true),
        ]
    }

    #[test]
    fn the_newest_manager_release_is_found_among_the_other_products() {
        let offer = newest_manager(&shared_repository(), Channel::Candidate, "0.8.0-rc10").expect("rc11 is newer");
        assert_eq!(offer.version, "0.8.0-rc11");
        assert_eq!(offer.tag, "spm-v0.8.0-rc11");
        assert!(offer.installer.is_some() || !cfg!(any(windows, target_arch = "x86_64")));
    }

    #[test]
    fn without_github_a_docker_install_takes_the_newest_image_tag() {
        let tags: Vec<String> = ["latest", "nightly", "4.4.0.2-rc1", "4.4.0.1", "4.3.0.58"].iter().map(|s| s.to_string()).collect();
        let o = docker_offer_in(&tags, Channel::Stable, "4.3.0.58").expect("4.4.0.1 is newer");
        assert_eq!((o.version.as_str(), o.tag.as_str(), o.notes.as_str()), ("4.4.0.1", "4.4.0.1", ""));
        assert!(o.blocker().is_none());
        assert_eq!(docker_offer_in(&tags, Channel::Candidate, "4.4.0.1").map(|o| o.version).as_deref(), Some("4.4.0.2-rc1"));
        assert!(docker_offer_in(&tags, Channel::Stable, "4.4.0.1").is_none());
        let mut o = o;
        o.image_missing = true;
        assert_eq!(o.blocker().as_deref(), Some("4.4.0.1 is released; its Docker image is not published yet."));
    }

    #[test]
    fn nothing_is_offered_when_up_to_date() {
        assert!(newest_manager(&shared_repository(), Channel::Candidate, "0.8.0-rc11").is_none());
    }

    /// The delta from the running version, only with its signature, and
    /// never taken for an installer.
    #[test]
    #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
    fn an_offer_has_the_delta_from_the_running_version() {
        let installer = if cfg!(windows) { "SENTIENT-Setup-manager-0.9.36.exe" } else { "SENTIENT-Setup-manager-0.9.36-linux-x86_64" };
        let delta = delta_name(installer, "0.9.35");
        assert!(!installer_for_this_system(&delta));
        let with = |names: &[String]| Release {
            tag_name: "spm-v0.9.36".into(),
            name: None,
            body: None,
            html_url: String::new(),
            prerelease: false,
            draft: false,
            published_at: None,
            assets: names.iter().map(|n| releases::Asset { name: n.clone(), browser_download_url: String::new(), size: if n == installer { 100 } else { 10 }, digest: None }).collect(),
        };
        let signature = signing::signature_name(&delta);
        let all = [with(&[delta.clone(), signature.clone(), installer.into()])];
        let offer = newest_manager(&all, Channel::Stable, "0.9.35").unwrap();
        assert_eq!(offer.installer.unwrap().name, installer);
        assert_eq!(offer.delta.map(|(d, s)| (d.name, s.name)), Some((delta.clone(), signature)));
        assert!(newest_manager(&all, Channel::Stable, "0.9.34").unwrap().delta.is_none());
        assert!(newest_manager(&[with(&[delta, installer.into()])], Channel::Stable, "0.9.35").unwrap().delta.is_none());
    }

    #[test]
    fn stable_skips_release_candidates_and_nightly_gets_them() {
        assert!(newest_manager(&shared_repository(), Channel::Stable, "0.8.0-rc9").is_none());
        let mut all = shared_repository();
        all.push(rel("spm-v0.8.0", false));
        assert_eq!(newest_manager(&all, Channel::Stable, "0.8.0-rc11").map(|o| o.version).as_deref(), Some("0.8.0"));
        assert_eq!(newest_manager(&shared_repository(), Channel::Nightly, "0.8.0-rc9").map(|o| o.version).as_deref(), Some("0.8.0-rc11"));
    }
}

#[cfg(test)]
mod gateway_tests {
    use super::oldest;
    use sentient_installer_core::gateway::Status;

    /// Several gateways: the notice follows the oldest one updated here.
    #[test]
    fn the_notice_follows_the_oldest_gateway() {
        let g = |v: &str, managed: bool| Status { installed: true, managed, container: Some("gw".into()), version: Some(v.into()).filter(|v: &String| !v.is_empty()), ..Status::default() };
        assert_eq!(oldest(vec![]), None);
        assert_eq!(oldest(vec![g("4.16.0", false)]).as_deref(), Some("4.16.0"));
        assert_eq!(oldest(vec![g("4.19.1", true), g("4.18.7", true), g("4.10.0", false), g("", true)]).as_deref(), Some("4.18.7"));
    }
}
