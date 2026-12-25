// Copyright © 2016-2026 The SENTIENT Authors

//! What is newer, on the update channel the operator chose.
//!
//! Two products are released on GitHub: SENTIENT on
//! github.com/QuakeString/sentient-release (beside the gateway's
//! `gateway-*` releases, which are not SENTIENT and are skipped), and the
//! Platform Manager on its own repository. Both are read from the public
//! releases API, without a token.
//!
//! A channel decides which releases count:
//! - Stable: full releases only.
//! - Release candidate: pre-releases too (the `-rc` builds).
//! - Nightly: the release tagged `nightly`, rebuilt from master.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

pub const SENTIENT_REPO: &str = "QuakeString/sentient-release";
/// The Platform Manager's own releases are published beside SENTIENT's, as
/// `spm-v<version>` ([`is_manager`]): its source repository is private, so
/// a manager asking it for releases was told there are none.
pub const MANAGER_REPO: &str = SENTIENT_REPO;
pub const MANAGER_TAG_PREFIX: &str = "spm-v";
/// The tag a nightly build is published under (one release, replaced).
pub const NIGHTLY_TAG: &str = "nightly";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Stable,
    Candidate,
    Nightly,
}

impl Channel {
    pub const ALL: [Channel; 3] = [Channel::Stable, Channel::Candidate, Channel::Nightly];

    pub fn label(self) -> &'static str {
        match self {
            Channel::Stable => "Stable",
            Channel::Candidate => "Release candidate",
            Channel::Nightly => "Nightly",
        }
    }

    pub fn about(self) -> &'static str {
        match self {
            Channel::Stable => "Full releases only.",
            Channel::Candidate => "Also release candidates: new features before they are final.",
            Channel::Nightly => "The newest build of the development branch, every night. For testing.",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
    /// `sha256:<hex>`, as GitHub records it for every uploaded file.
    #[serde(default)]
    pub digest: Option<String>,
}

/// One GitHub release, as the API returns it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

impl Release {
    /// The version the tag names: `v0.8.0-rc6` → `0.8.0-rc6`, `4.3.0.50` as is.
    /// A nightly's tag is always `nightly`: its title carries the build's
    /// version (`0.8.0-nightly.20261025`).
    pub fn version(&self) -> String {
        if self.is_nightly() {
            if let Some(name) = self.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
                return name.trim_start_matches('v').to_string();
            }
        }
        self.tag_name.trim_start_matches('v').to_string()
    }

    pub fn is_nightly(&self) -> bool {
        self.tag_name == NIGHTLY_TAG
    }

    /// The release notes, without GitHub's trailing whitespace.
    pub fn notes(&self) -> String {
        self.body.clone().unwrap_or_default().trim().to_string()
    }

    /// The notes' one-line summary, as plain text, for beside an update.
    ///
    /// Release bodies are made from each repository's CHANGELOG.md
    /// (`scripts/release-notes.py`): a summary paragraph, then `###`
    /// sections of entries and the downloads. This is that first paragraph;
    /// an older body that is one paragraph is all of it. A body that starts
    /// with a heading or a list gives its first entry. The full notes are on
    /// the release page.
    pub fn summary(&self) -> String {
        summary_of(&self.notes())
    }

    /// The published date, `2026-10-24`.
    pub fn date(&self) -> String {
        self.published_at.clone().unwrap_or_default().chars().take(10).collect()
    }
}

/// What GitHub says when it refuses an anonymous request (the UI looks for
/// "limiting").
pub const LIMITED: &str = "GitHub is limiting requests from this network; try again in an hour.";

/// Every repository's release list, shared by the whole process
/// (crate::fetch_cache: once per 30 minutes, last good list when refused).
static LISTS: crate::fetch_cache::Cache<Vec<Release>> = crate::fetch_cache::Cache::new("GitHub", "Release list", "github");

/// The repository's releases, newest first (the API's order). Cached; an
/// old list when GitHub refuses ([`list`] says whether it is).
pub fn fetch(repo: &str) -> Result<Vec<Release>, String> {
    list(repo, false).map(|l| l.value)
}

/// The repository's releases, and whether they are an old list GitHub's
/// refusal left. `force`: an explicit "Check for updates" (at most one
/// request a minute).
pub fn list(repo: &str, force: bool) -> Result<crate::fetch_cache::Listed<Vec<Release>>, String> {
    LISTS.get(repo, force, || request(repo))
}

fn request(repo: &str) -> Result<Vec<Release>, crate::fetch_cache::Failure> {
    use crate::fetch_cache::Failure;
    // A test of an update path against releases that are not published:
    // `SPM_RELEASE_FEED` names a file in the API's format. What it offers is
    // still checked against the release key's signatures before it is used.
    if let Some(feed) = std::env::var_os("SPM_RELEASE_FEED") {
        let body = std::fs::read_to_string(&feed).map_err(|e| Failure::Other(format!("the test release list {} could not be read: {e}", feed.to_string_lossy())))?;
        return serde_json::from_str(&body).map_err(|e| Failure::Other(format!("the test release list is not valid JSON: {e}")));
    }
    let url = format!("https://api.github.com/repos/{repo}/releases?per_page=100");
    let body = crate::net::agent()
        .get(&url)
        .set("Accept", "application/vnd.github+json")
        .set("User-Agent", "SENTIENT-Platform-Manager")
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(403, _) | ureq::Error::Status(429, _) => Failure::Limited(LIMITED.to_string()),
            e => Failure::Other(format!("the release site could not be reached: {e}")),
        })?
        .into_string()
        .map_err(|e| Failure::Other(format!("could not read the release list: {e}")))?;
    serde_json::from_str(&body).map_err(|e| Failure::Other(format!("the release list is not valid JSON: {e}")))
}

/// The releases a channel offers, best first. `belongs` filters out another
/// product's releases sharing the repository.
pub fn on_channel<'a>(releases: &'a [Release], channel: Channel, belongs: impl Fn(&Release) -> bool) -> Vec<&'a Release> {
    let mut out: Vec<&Release> = releases
        .iter()
        .filter(|r| !r.draft && belongs(r))
        .filter(|r| match channel {
            Channel::Nightly => r.is_nightly(),
            Channel::Candidate => !r.is_nightly(),
            Channel::Stable => is_stable(r),
        })
        .collect();
    out.sort_by(|a, b| compare(&b.version(), &a.version()));
    out
}

/// SENTIENT's releases in its repository: a version tag (`4.4.0.1`,
/// `4.4.0.2-rc1`) or the nightly; not the gateway's (`gateway-…`), the
/// mobile app's (`SENTIENT-mobile-app-…`) or the Platform Manager's
/// (`spm-v…`), which share it.
pub fn is_sentient(r: &Release) -> bool {
    r.is_nightly() || r.tag_name.starts_with(|c: char| c.is_ascii_digit())
}

/// The Platform Manager's releases in the shared repository: `spm-v0.8.0-rc11`.
pub fn is_manager(r: &Release) -> bool {
    r.tag_name.starts_with(MANAGER_TAG_PREFIX)
}

/// `spm-v0.8.0-rc11` → `0.8.0-rc11`.
pub fn manager_version_of(r: &Release) -> String {
    r.tag_name.trim_start_matches(MANAGER_TAG_PREFIX).to_string()
}

/// Whether the Stable channel offers `r`. A Platform Manager release is
/// stable by its version: a final version (`spm-v0.9.3`) is, a suffixed one
/// (`spm-v0.9.4-rc1`) is a candidate, whatever GitHub's pre-release flag
/// says (the shared repository's releases were all marked pre-release up to
/// 0.9.3, so SENTIENT keeps "Latest"). Every other release goes by the flag.
pub fn is_stable(r: &Release) -> bool {
    if r.is_nightly() {
        return false;
    }
    if is_manager(r) {
        return !manager_version_of(r).contains('-');
    }
    !r.prerelease
}

/// A plain release number such as `4.4.0.1`: digits in at least three
/// dot-separated parts. Not `nightly`, `gateway-4.16.1`,
/// `SENTIENT-mobile-app-1.2.0` or `4.4.0.1-rc1`.
pub fn is_numbered(tag: &str) -> bool {
    let parts: Vec<&str> = tag.split('.').collect();
    parts.len() >= 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The SENTIENT versions an operator can pick from, newest first: published
/// full releases with a plain number. Pre-releases, nightlies, drafts and the
/// other products sharing the repository are left out.
pub fn numbered(releases: &[Release]) -> Vec<&Release> {
    let mut out: Vec<&Release> =
        releases.iter().filter(|r| !r.draft && !r.prerelease && is_numbered(&r.tag_name)).collect();
    out.sort_by(|a, b| compare(&b.tag_name, &a.tag_name));
    out
}

/// Where a chosen version is from the installed one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    Newer,
    Same,
    /// Going back. Allowed only when that version runs on the database as
    /// it is now: its own schema check (the update's dry run) refuses a
    /// database a newer version already changed, before anything changes.
    Older,
}

pub fn movement(target: &str, installed: &str) -> Move {
    match compare(target, installed) {
        Ordering::Greater => Move::Newer,
        Ordering::Equal => Move::Same,
        Ordering::Less => Move::Older,
    }
}

impl Release {
    /// Whether the release carries a file of this name.
    pub fn has_asset(&self, name: &str) -> bool {
        self.assets.iter().any(|a| a.name == name)
    }
}

/// Whether `candidate` is newer than `installed`. A nightly is newer when it
/// differs at all: its version names the build, not an order.
pub fn is_newer(candidate: &str, installed: &str, nightly: bool) -> bool {
    if nightly {
        return candidate != installed;
    }
    compare(candidate, installed) == Ordering::Greater
}

/// Versions such as `4.3.0.50`, `0.8.0`, `0.8.0-rc6`: numbers compared part
/// by part, and a pre-release (`-rc6`) before the release it leads to.
pub fn compare(a: &str, b: &str) -> Ordering {
    let (an, ap) = split(a);
    let (bn, bp) = split(b);
    let len = an.len().max(bn.len());
    for i in 0..len {
        let x = an.get(i).copied().unwrap_or(0);
        let y = bn.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    match (ap, bp) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => {
            let num = |s: &str| s.trim_start_matches(|c: char| !c.is_ascii_digit()).parse::<u64>().ok();
            match (num(x), num(y)) {
                (Some(p), Some(q)) if x.trim_end_matches(|c: char| c.is_ascii_digit()) == y.trim_end_matches(|c: char| c.is_ascii_digit()) => p.cmp(&q),
                _ => x.cmp(y),
            }
        }
    }
}

fn split(v: &str) -> (Vec<u64>, Option<&str>) {
    let v = v.trim().trim_start_matches('v');
    let (numbers, pre) = match v.split_once('-') {
        Some((n, p)) => (n, Some(p)),
        None => (v, None),
    };
    (numbers.split('.').map(|p| p.parse().unwrap_or(0)).collect(), pre)
}

fn summary_of(body: &str) -> String {
    let paragraphs: Vec<&str> = body.split("\n\n").map(str::trim).filter(|p| !p.is_empty()).collect();
    let text = paragraphs
        .iter()
        .find(|p| !p.starts_with('#') && !p.starts_with("- ") && !p.starts_with("* "))
        .map(|p| p.to_string())
        .or_else(|| {
            body.lines()
                .map(str::trim)
                .find_map(|l| l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")))
                .map(str::to_string)
        })
        .unwrap_or_default();
    plain(&text.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Markdown emphasis, code and links as plain text.
fn plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('[') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find("](").and_then(|j| after[j + 2..].find(')').map(|k| (j, j + 2 + k))) {
            Some((j, end)) => {
                out.push_str(&after[..j]);
                rest = &after[end + 1..];
            }
            None => {
                out.push('[');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out.replace("**", "").replace('`', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nine_is_newer_than_every_eight_candidate() {
        for old in ["0.8.0", "0.8.0-rc11", "0.8.0-rc12", "0.8.0-nightly.20261116"] {
            assert!(is_newer("0.9.0", old, false), "0.9.0 over {old}");
            assert!(!is_newer(old, "0.9.0", false), "{old} under 0.9.0");
        }
        // A 0.9.0 candidate build (spm/rcNN PRs) leads to 0.9.0.
        assert!(is_newer("0.9.0", "0.9.0-rc12", false));
    }

    fn rel(tag: &str, pre: bool) -> Release {
        Release {
            tag_name: tag.into(),
            name: None,
            body: None,
            html_url: String::new(),
            prerelease: pre,
            draft: false,
            published_at: None,
            assets: vec![],
        }
    }

    #[test]
    fn a_final_platform_manager_release_is_stable_even_when_marked_pre_release() {
        let all = vec![rel("spm-v0.9.1", true), rel("spm-v0.9.3", true), rel("spm-v0.9.4-rc1", true), rel("4.4.1.0", false), rel("4.4.1.1-rc1", true)];
        let stable: Vec<&str> = on_channel(&all, Channel::Stable, is_manager).iter().map(|r| r.tag_name.as_str()).collect();
        assert_eq!(stable, ["spm-v0.9.3", "spm-v0.9.1"]);
        let candidate: Vec<&str> = on_channel(&all, Channel::Candidate, is_manager).iter().map(|r| r.tag_name.as_str()).collect();
        assert_eq!(candidate[0], "spm-v0.9.4-rc1");
        // A normal (not pre-release) rc is still a candidate.
        assert!(!is_stable(&rel("spm-v0.9.4-rc2", false)));
        // SENTIENT's own releases still go by the flag.
        let sentient: Vec<&str> = on_channel(&all, Channel::Stable, is_sentient).iter().map(|r| r.tag_name.as_str()).collect();
        assert_eq!(sentient, ["4.4.1.0"]);
    }

    #[test]
    fn summary_is_the_first_paragraph_as_plain_text() {
        let mut r = rel("4.3.0.58", false);
        r.body = Some("Faster **dashboards** and [docs](https://x/y).\n\nBuilt from master `abc`.\n\n### Added\n- A thing.\n".into());
        assert_eq!(r.summary(), "Faster dashboards and docs.");
        r.body = Some("SENTIENT 4.3.0.57 (master e299c114): one\nparagraph.".into());
        assert_eq!(r.summary(), "SENTIENT 4.3.0.57 (master e299c114): one paragraph.");
        r.body = Some("### Added\n- Modbus: `modbus_detectOrder` reads [a value](u).\n".into());
        assert_eq!(r.summary(), "Modbus: modbus_detectOrder reads a value.");
        r.body = None;
        assert_eq!(r.summary(), "");
    }

    #[test]
    fn versions_order() {
        assert_eq!(compare("4.3.0.50", "4.3.0.49"), Ordering::Greater);
        assert_eq!(compare("4.3.0.100", "4.3.0.99"), Ordering::Greater);
        assert_eq!(compare("0.8.0-rc6", "0.8.0-rc5"), Ordering::Greater);
        assert_eq!(compare("0.8.0-rc10", "0.8.0-rc9"), Ordering::Greater);
        assert_eq!(compare("0.8.0", "0.8.0-rc6"), Ordering::Greater);
        assert_eq!(compare("0.9.0-rc1", "0.8.0"), Ordering::Greater);
        assert_eq!(compare("v0.8.0", "0.8.0"), Ordering::Equal);
        assert_eq!(compare("4.3.0", "4.3.0.0"), Ordering::Equal);
    }

    #[test]
    fn channels_pick_their_releases() {
        let all = vec![
            rel("gateway-4.12.3", false),
            rel("spm-v0.8.0-rc10", true),
            rel("spm-v0.9.0", false),
            rel("SENTIENT-mobile-app-2.0.1-17", true),
            rel("4.3.0.49", false),
            rel("4.3.0.51", true),
            rel("4.3.0.50", false),
            rel("nightly", true),
        ];
        let stable = on_channel(&all, Channel::Stable, is_sentient);
        assert_eq!(stable.iter().map(|r| r.tag_name.as_str()).collect::<Vec<_>>(), ["4.3.0.50", "4.3.0.49"]);
        let rc = on_channel(&all, Channel::Candidate, is_sentient);
        assert_eq!(rc[0].tag_name, "4.3.0.51");
        let nightly = on_channel(&all, Channel::Nightly, is_sentient);
        assert_eq!(nightly.len(), 1);
        assert!(nightly[0].is_nightly());
    }

    #[test]
    fn only_plain_numbered_full_releases_are_offered_newest_first() {
        let mut draft = rel("4.4.0.2", false);
        draft.draft = true;
        let all = vec![
            rel("4.3.0.58", false),
            rel("gateway-4.16.1", false),
            rel("SENTIENT-mobile-app-1.2.0", false),
            rel("nightly", true),
            rel("4.4.0.1", false),
            rel("4.4.0.2-rc1", true),
            rel("4.3.0.100", false),
            rel("4.3.0.9", false),
            draft,
        ];
        let tags: Vec<&str> = numbered(&all).iter().map(|r| r.tag_name.as_str()).collect();
        assert_eq!(tags, ["4.4.0.1", "4.3.0.100", "4.3.0.58", "4.3.0.9"]);
    }

    #[test]
    fn numbered_tags() {
        assert!(is_numbered("4.4.0.1"));
        assert!(is_numbered("4.3.0"));
        assert!(!is_numbered("4.3"));
        assert!(!is_numbered("v4.4.0.1"));
        assert!(!is_numbered("4.4.0.1-rc1"));
        assert!(!is_numbered("gateway-4.16.1"));
        assert!(!is_numbered("4..0.1"));
        assert!(!is_numbered("nightly"));
    }

    #[test]
    fn choosing_older_is_a_move_back() {
        assert_eq!(movement("4.4.0.1", "4.3.0.58"), Move::Newer);
        assert_eq!(movement("4.4.0.1", "4.4.0.1"), Move::Same);
        assert_eq!(movement("4.3.0.58", "4.4.0.1"), Move::Older);
        assert_eq!(movement("4.3.0.9", "4.3.0.10"), Move::Older);
    }

    #[test]
    fn newer() {
        assert!(is_newer("4.3.0.50", "4.3.0.49", false));
        assert!(!is_newer("4.3.0.49", "4.3.0.49", false));
        assert!(!is_newer("4.3.0.48", "4.3.0.49", false));
        assert!(is_newer("4.3.0.51-nightly.20261025", "4.3.0.50", true));
        assert!(!is_newer("4.3.0.51-nightly.20261025", "4.3.0.51-nightly.20261025", true));
    }
}
