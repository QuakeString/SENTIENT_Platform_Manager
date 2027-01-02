//! Release manifest: where the SENTIENT payload lives and what it should hash to.
//!
//! The native engine downloads PostgreSQL and TimescaleDB from their vendors,
//! but SENTIENT itself is ours to distribute. Rather than hard-coding a host,
//! the Platform Manager fetches a small JSON manifest and works from that — so
//! moving from a stop-gap host to real infrastructure is a URL change, not a
//! code change.
//!
//! Releases live at github.com/QuakeString/sentient-release: each one is
//! tagged with the SENTIENT version and carries `manifest.json` beside the
//! files it lists, so `LATEST` always names the newest.
//!
//! Every artifact carries a SHA-256, and that is load-bearing rather than
//! belt-and-braces. Consumer file hosts fail in ways that look like success:
//! Google Drive returns an HTML share page for a `/file/d/…/view` link, a
//! virus-scan interstitial for anything over ~100 MB, and a rate-limit page
//! when a file gets popular — all of them HTTP 200 with a plausible body. The
//! hash is what turns "you installed an HTML page" into a clear error.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::progress::{Progress, ProgressFn};

/// One downloadable file.
#[derive(Debug, Clone, Deserialize)]
pub struct Artifact {
    /// Name to save it as, and the key the engine looks it up by.
    pub file: String,
    pub url: String,
    /// Lower-case hex SHA-256. Required — see the module note.
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
    /// "exe" lands in bin/, "targz" is unpacked into the named directory.
    #[serde(default)]
    pub kind: String,
    /// For "targz": where its contents go, relative to the install directory.
    #[serde(default)]
    pub into: String,
    /// The same file zstd-compressed: what is downloaded and unpacked to
    /// `file`, when the release has it (`file` itself stays published for
    /// Platform Managers from before it).
    #[serde(default)]
    pub packed: Option<Download>,
    /// Delta updates that make this file from an installed release
    /// (crate::delta).
    #[serde(default)]
    pub deltas: Vec<Delta>,
}

/// Another way to get an [`Artifact`]: a file to download, with its hash.
#[derive(Debug, Clone, Deserialize)]
pub struct Download {
    pub file: String,
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
}

impl Download {
    fn artifact(&self) -> Artifact {
        Artifact {
            file: self.file.clone(),
            url: self.url.clone(),
            sha256: self.sha256.clone(),
            size: self.size,
            kind: String::new(),
            into: String::new(),
            packed: None,
            deltas: Vec::new(),
        }
    }
}

/// A delta update of an [`Artifact`].
#[derive(Debug, Clone, Deserialize)]
pub struct Delta {
    /// The installed release it is for.
    pub from: String,
    #[serde(flatten)]
    pub file: Download,
}

/// What an update starts from: the installed release and its folder.
#[derive(Debug, Clone, Copy)]
pub struct Installed<'a> {
    pub version: &'a str,
    pub root: &'a Path,
    /// A delta from it may be used (crate::delta::enabled).
    pub delta: bool,
}

/// The newest release's manifest.
pub const LATEST: &str = "https://github.com/QuakeString/sentient-release/releases/latest/download/manifest.json";

/// One release's manifest.
pub fn release_url(version: &str) -> String {
    format!("https://github.com/QuakeString/sentient-release/releases/download/{version}/manifest.json")
}

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub product: String,
    pub version: String,
    #[serde(default)]
    pub released: String,
    #[serde(default)]
    pub notes: String,
    /// SENTIENT's build version (its `CARGO_PKG_VERSION`, e.g. "4.4.0" for
    /// release 4.4.0.3): what a licence's allowed versions are compared
    /// with. The release pipeline should fill it; without it the first three
    /// components of `version` are used
    /// (crate::licence_version::build_version).
    #[serde(default)]
    pub build_version: Option<String>,
    /// The oldest glibc the Linux server binary runs on ("2.38"): the
    /// newest non-weak `GLIBC_x.y` in its `objdump -T`. The release
    /// pipeline should fill it; without it SENTIENT's major.minor picks it
    /// from crate::glibc::MIN_GLIBC_BY_RELEASE.
    #[serde(default)]
    pub min_glibc: Option<String>,
    pub artifacts: Vec<Artifact>,
}

/// Rewrite a Google Drive share link into something that actually returns bytes.
///
/// A `/file/d/<id>/view` URL serves an HTML page. The `usercontent` download
/// endpoint with `confirm=t` also skips the large-file scan interstitial, which
/// is otherwise hit by anything over roughly 100 MB — i.e. by the server binary
/// every single time.
pub fn direct_url(url: &str) -> String {
    let id = if let Some(rest) = url.split("/file/d/").nth(1) {
        rest.split('/').next().unwrap_or("").to_string()
    } else if let Some(rest) = url.split("id=").nth(1) {
        rest.split('&').next().unwrap_or("").to_string()
    } else {
        return url.to_string();
    };
    if id.is_empty() || !url.contains("drive.google.com") {
        return url.to_string();
    }
    format!("https://drive.usercontent.google.com/download?id={id}&export=download&confirm=t")
}

/// The manifest at `url`, unchecked: for showing what a release holds.
/// Downloads go through [`fetch_signed`].
pub fn fetch(url: &str) -> Result<Manifest, String> {
    parse(&fetch_body(url)?)
}

fn fetch_body(url: &str) -> Result<String, String> {
    crate::net::agent().get(url)
        .call()
        .map_err(|e| format!("Could not fetch the release manifest: {e}"))?
        .into_string()
        .map_err(|e| format!("Could not read the release manifest: {e}"))
}

fn parse(body: &str) -> Result<Manifest, String> {
    serde_json::from_str(body)
        .map_err(|e| format!("The release manifest is not valid JSON: {e}"))
}

/// The manifest at `url`, its signature (`<url>.minisig`) checked by the
/// rule of [`crate::signing`]: the files it lists are then checked by
/// their SHA-256. `signing_started`: the feed (or this computer) has seen
/// a signed SENTIENT release.
pub fn fetch_signed(url: &str, signing_started: bool) -> Result<(Manifest, crate::signing::Trust), String> {
    let body = fetch_body(url)?;
    let signature = crate::signing::fetch_signature(&format!("{url}.minisig"))?;
    let m = parse(&body)?;
    let trust = crate::signing::check(&format!("SENTIENT {}", m.version), body.as_bytes(), signature.as_deref(), signing_started)?;
    Ok((m, trust))
}

/// Lower-case hex SHA-256 of a file.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    hash_file(path)
}

fn hash_file(path: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Download one artifact, verifying the hash. A cached file that already
/// matches is reused, so a retry after a failure part-way does not re-pull
/// hundreds of megabytes.
pub fn download(sink: &ProgressFn, art: &Artifact, dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let dest = dir.join(&art.file);

    if dest.exists() {
        if let Ok(h) = hash_file(&dest) {
            if h.eq_ignore_ascii_case(&art.sha256) {
                sink(Progress::Log { line: format!("{} already downloaded", art.file) });
                return Ok(dest);
            }
        }
        let _ = std::fs::remove_file(&dest);
    }

    let url = direct_url(&art.url);
    sink(Progress::Log { line: format!("downloading {}", art.file) });
    let what = art.file.clone();
    let resp = crate::cancel::wait(move || crate::net::agent().get(&url).call().map_err(|e| format!("download {what}: {e}")))?;

    // A file host handing back a web page is the common failure. Catch it here
    // so the error names the real problem instead of "hash mismatch".
    if let Some(ct) = resp.header("content-type") {
        if ct.starts_with("text/html") {
            return Err(format!(
                "{} came back as a web page rather than a file.\n\
                 The link is probably a share page rather than a direct download, \
                 or the host is showing an interstitial.",
                art.file
            ));
        }
    }

    let total = resp
        .header("content-length")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(art.size);
    let mut reader = crate::cancel::Reader::new(resp.into_reader());
    let mut file = std::fs::File::create(&dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
    let mut buf = vec![0u8; 1 << 20];
    let mut done: u64 = 0;
    loop {
        // What is there is not kept: the next try checks a file's SHA-256.
        crate::cancel::check()?;
        let n = reader.read(&mut buf).map_err(|e| format!("download {}: {e}", art.file))?;
        if n == 0 {
            break;
        }
        std::io::Write::write_all(&mut file, &buf[..n])
            .map_err(|e| format!("write {}: {e}", dest.display()))?;
        done += n as u64;
        if total > 0 {
            sink(Progress::Percent { value: (done as f32 / total as f32).clamp(0.0, 1.0) });
        }
    }
    drop(file);

    let got = hash_file(&dest)?;
    if !got.eq_ignore_ascii_case(&art.sha256) {
        let _ = std::fs::remove_file(&dest);
        return Err(format!(
            "{} failed verification.\nexpected {}\ngot      {}\n\n\
             The download was incomplete or the file has been altered.",
            art.file, art.sha256, got
        ));
    }
    Ok(dest)
}

/// The installed release's delta for `art`, if it has one that saves anything.
fn delta_for<'a>(art: &'a Artifact, installed: Option<Installed>) -> Option<&'a Delta> {
    let whole = art.packed.as_ref().map_or(art.size, |p| p.size);
    art.deltas.iter().find(|d| installed.is_some_and(|i| i.delta && d.from == i.version) && d.file.size < whole)
}

/// Bytes [`obtain`] downloads for `art`.
fn size_of(art: &Artifact, installed: Option<Installed>) -> u64 {
    delta_for(art, installed).map(|d| d.file.size).or(art.packed.as_ref().map(|p| p.size)).unwrap_or(art.size)
}

/// How a file is fetched and checked: [`download`].
type Get<'a> = &'a dyn Fn(&ProgressFn, &Artifact, &Path) -> Result<PathBuf, String>;

/// `art` in `dir`, the smallest way there is: made from the installed
/// release and its delta, else the compressed file, else the file itself.
/// Whichever it was, the file has the manifest's SHA-256.
fn obtain(sink: &ProgressFn, art: &Artifact, dir: &Path, installed: Option<Installed>, get: Get) -> Result<PathBuf, String> {
    let dest = dir.join(&art.file);
    let here = || dest.exists() && hash_file(&dest).is_ok_and(|h| h.eq_ignore_ascii_case(&art.sha256));
    if (art.packed.is_some() || delta_for(art, installed).is_some()) && !here() {
        if let (Some(d), Some(i)) = (delta_for(art, installed), installed) {
            match from_delta(sink, art, d, i, dir, get) {
                Ok(()) => return Ok(dest),
                Err(e) if crate::cancel::is_cancelled() => return Err(e),
                Err(e) => sink(Progress::Log { line: format!("No delta update ({e}): downloading the whole package.") }),
            }
        }
        if let Some(p) = &art.packed {
            match from_packed(sink, art, p, dir, get) {
                Ok(()) => return Ok(dest),
                Err(e) if crate::cancel::is_cancelled() => return Err(e),
                Err(e) => sink(Progress::Log { line: format!("The compressed package could not be used ({e}): downloading it uncompressed.") }),
            }
        }
    }
    get(sink, art, dir)
}

/// Whether `d` fits what is installed, from the start of the file on the
/// server. One that cannot be read now counts as fitting: its download says
/// what is wrong.
fn delta_fits(d: &Delta, installed: Installed) -> Result<(), String> {
    let url = direct_url(&d.file.url);
    let Ok(resp) = crate::cancel::wait(move || crate::net::agent().get(&url).call().map_err(|e| e.to_string())) else { return Ok(()) };
    crate::delta::fits(&mut resp.into_reader(), &|name| installed.root.join(name))
}

fn from_delta(sink: &ProgressFn, art: &Artifact, d: &Delta, installed: Installed, dir: &Path, get: Get) -> Result<(), String> {
    sink(Progress::Log { line: format!("Delta update from {}: {} instead of {}.", d.from, crate::size::label(d.file.size), crate::size::label(size_of(art, None))) });
    let delta = get(sink, &d.file.artifact(), dir)?;
    let made = crate::delta::apply(&delta, &|name| installed.root.join(name), &dir.join(&art.file), Some(&art.sha256));
    let _ = std::fs::remove_file(&delta);
    made
}

fn from_packed(sink: &ProgressFn, art: &Artifact, p: &Download, dir: &Path, get: Get) -> Result<(), String> {
    let packed = get(sink, &p.artifact(), dir)?;
    let part = dir.join(format!("{}.part", art.file));
    let unpacked = unpack_checked(&packed, &part, art).and_then(|()| {
        let dest = dir.join(&art.file);
        std::fs::rename(&part, &dest).map_err(|e| format!("rename {}: {e}", part.display()))
    });
    let _ = std::fs::remove_file(&packed);
    let _ = std::fs::remove_file(&part);
    unpacked
}

fn unpack_checked(packed: &Path, part: &Path, art: &Artifact) -> Result<(), String> {
    let file = std::fs::File::open(packed).map_err(|e| format!("open {}: {e}", packed.display()))?;
    let mut from = zstd::stream::read::Decoder::new(file).map_err(|e| e.to_string())?;
    let mut to = std::fs::File::create(part).map_err(|e| format!("create {}: {e}", part.display()))?;
    crate::cancel::copy(&mut from, &mut to).map_err(|e| format!("unpack {}: {e}", packed.display()))?;
    drop(to);
    let got = hash_file(part)?;
    if got.eq_ignore_ascii_case(&art.sha256) { Ok(()) } else { Err(format!("{} is not the file the release lists", art.file)) }
}

impl Manifest {
    /// The glibc this release's Linux server needs (None: not known).
    pub fn min_glibc(&self) -> Option<crate::glibc::GlibcVersion> {
        crate::glibc::min_glibc(self.min_glibc.as_deref(), &self.version)
    }

    /// The files a native install on this computer needs: what an offline
    /// package holds (crate::native::required_bundle_files), plus the Visual
    /// C++ runtime on Windows when the release carries it.
    pub fn wanted(&self) -> Result<Vec<&Artifact>, String> {
        let required = crate::native::required_bundle_files();
        let mut out = Vec::new();
        for name in &required {
            // The current name first; a release from before the Windows
            // payload's rename has only the old one (crate::native::names_of).
            let found = crate::native::names_of(name).into_iter().find_map(|n| self.artifacts.iter().find(|a| a.file == n));
            match found {
                Some(a) => out.push(a),
                None => return Err(format!("SENTIENT {} has no {name} for this computer.", self.version)),
            }
        }
        if cfg!(windows) {
            out.extend(self.artifacts.iter().filter(|a| a.file == crate::native::VC_REDIST_EXE));
        }
        Ok(out)
    }

    /// The one file an update uses, SENTIENT's own: PostgreSQL, TimescaleDB
    /// and the Visual C++ runtime are for an install, and an update leaves
    /// them as they are.
    fn wanted_for_update(&self) -> Result<Vec<&Artifact>, String> {
        let payload = if cfg!(windows) { crate::native::WINDOWS_PAYLOAD.to_string() } else { crate::native::linux_payload_name() };
        let names = crate::native::names_of(&payload);
        Ok(self.wanted()?.into_iter().filter(|a| names.contains(&a.file.as_str())).collect())
    }

    /// Bytes an install downloads.
    pub fn download_size(&self) -> u64 {
        self.wanted().map(|w| w.iter().map(|a| size_of(a, None)).sum()).unwrap_or(0)
    }

    /// Download what this computer needs into `dir`, each file checked
    /// against its SHA-256, and write its VERSION. For an install
    /// (`installed` None) `dir` is then an offline package like the one
    /// SENTIENT Setup ships in; for an update of `installed` it holds
    /// SENTIENT's own file only.
    pub fn download_package(&self, sink: &ProgressFn, dir: &Path, installed: Option<Installed>) -> Result<PathBuf, String> {
        let wanted = if installed.is_some() { self.wanted_for_update()? } else { self.wanted()? };
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        for (i, art) in wanted.iter().enumerate() {
            // Asked before the download: one that cannot be used is not
            // downloaded first.
            let installed = match delta_for(art, installed).zip(installed).map(|(d, i)| delta_fits(d, i)) {
                Some(Err(e)) => {
                    sink(Progress::Log { line: format!("No delta update ({e}): downloading the whole package.") });
                    None
                }
                _ => installed,
            };
            sink(Progress::Step {
                name: format!("Downloading SENTIENT {} ({} of {}: {}, {} MB)", self.version, i + 1, wanted.len(), art.file, size_of(art, installed) >> 20),
            });
            obtain(sink, art, dir, installed, &download)?;
        }
        std::fs::write(dir.join("VERSION"), format!("{}\n", self.version)).map_err(|e| format!("write VERSION: {e}"))?;
        Ok(dir.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glibc::GlibcVersion;

    #[test]
    fn min_glibc_is_the_manifests_else_the_releases_table() {
        let with = parse(r#"{"product":"SENTIENT","version":"4.4.0.9","min_glibc":"2.39","artifacts":[]}"#).unwrap();
        assert_eq!(with.min_glibc(), Some(GlibcVersion { major: 2, minor: 39 }));
        let without = parse(r#"{"product":"SENTIENT","version":"4.4.0.3","artifacts":[]}"#).unwrap();
        assert_eq!(without.min_glibc, None);
        assert_eq!(without.min_glibc(), Some(GlibcVersion { major: 2, minor: 43 }));
    }

    /// Windows: the payload under its name from 4.4.1.3 on, else the old one.
    #[cfg(windows)]
    #[test]
    fn a_windows_install_takes_the_payload_under_either_name() {
        let a = |f: &str| format!(r#"{{"file":"{f}","url":"https://example.test/{f}","sha256":"00","size":1}}"#);
        let pg = [a(crate::native::PG_ZIP), a(crate::native::TSDB_ZIP)].join(",");
        let both = parse(&format!(r#"{{"product":"SENTIENT","version":"4.4.1.3","artifacts":[{pg},{},{}]}}"#, a("sentient-payload.tar"), a("sentient-payload-windows-x86_64.tar"))).unwrap();
        assert!(both.wanted().unwrap().iter().any(|x| x.file == "sentient-payload-windows-x86_64.tar"));
        assert!(!both.wanted().unwrap().iter().any(|x| x.file == "sentient-payload.tar"));
        let old = parse(&format!(r#"{{"product":"SENTIENT","version":"4.4.1.2","artifacts":[{pg},{}]}}"#, a("sentient-payload.tar"))).unwrap();
        assert!(old.wanted().unwrap().iter().any(|x| x.file == "sentient-payload.tar"));
        let none = parse(&format!(r#"{{"product":"SENTIENT","version":"4.4.1.1","artifacts":[{pg}]}}"#)).unwrap();
        assert!(none.wanted().is_err());
    }

    /// A release served from a folder: an update takes the delta, one from
    /// another version the compressed file, and a damaged delta or packed
    /// file falls back to the next way. The result is always the same file.
    #[test]
    fn an_update_downloads_the_smallest_way_that_works() {
        let dir = std::env::temp_dir().join(format!("spm-obtain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("installed");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        let old: Vec<u8> = (0..400_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
        std::fs::write(root.join("bin/server"), &old).unwrap();
        let mut new = b"start".to_vec();
        new.extend_from_slice(&old);
        new.extend_from_slice(b"end");
        let part = crate::delta::Part { name: "bin/server".into(), offset: 5, len: old.len() };
        let delta = crate::delta::make("1.0", &[("bin/server".into(), &old[..])], &new, &[part]).unwrap();
        let packed = zstd::bulk::compress(&new, 3).unwrap();
        let sha = |b: &[u8]| {
            let f = dir.join("sha");
            std::fs::write(&f, b).unwrap();
            hash_file(&f).unwrap()
        };
        let served = std::cell::RefCell::new(Vec::<String>::new());
        let files = [("/tar", new.clone()), ("/packed", packed.clone()), ("/delta", delta.clone())];
        // [`download`] without the network: the file, if its hash is right.
        let get = |_: &ProgressFn, a: &Artifact, to: &Path| {
            served.borrow_mut().push(a.url.clone());
            let file = to.join(&a.file);
            std::fs::write(&file, &files.iter().find(|(p, _)| *p == a.url).unwrap().1).unwrap();
            if hash_file(&file)? == a.sha256 {
                return Ok(file);
            }
            std::fs::remove_file(&file).unwrap();
            Err("wrong hash".to_string())
        };
        let art = |delta_sha: &str, packed_sha: &str| -> Artifact {
            serde_json::from_str(&format!(
                r#"{{"file":"p.tar","url":"/tar","sha256":"{}","size":{},
                    "packed":{{"file":"p.tar.zst","url":"/packed","sha256":"{packed_sha}","size":{}}},
                    "deltas":[{{"from":"1.0","file":"p.delta","url":"/delta","sha256":"{delta_sha}","size":{}}}]}}"#,
                sha(&new), new.len(), packed.len(), delta.len()
            ))
            .unwrap()
        };
        let (d, p, wrong) = (sha(&delta), sha(&packed), "0".repeat(64));
        let one = Installed { version: "1.0", root: &root, delta: true };
        let other = Installed { version: "0.9", root: &root, delta: true };
        let off = Installed { delta: false, ..one };
        let run = |art: &Artifact, from: Option<Installed>| {
            let to = dir.join("out");
            let _ = std::fs::remove_dir_all(&to);
            std::fs::create_dir_all(&to).unwrap();
            served.borrow_mut().clear();
            let file = obtain(&crate::progress::noop(), art, &to, from, &get).unwrap();
            assert!(std::fs::read(&file).unwrap() == new);
            assert_eq!(std::fs::read_dir(&to).unwrap().count(), 1, "only the file itself stays");
            served.borrow().join(" ")
        };
        assert_eq!(run(&art(&d, &p), Some(one)), "/delta");
        assert_eq!(run(&art(&d, &p), Some(other)), "/packed");
        assert_eq!(run(&art(&d, &p), None), "/packed");
        assert_eq!(run(&art(&wrong, &p), Some(one)), "/delta /packed");
        assert_eq!(run(&art(&wrong, &wrong), Some(one)), "/delta /packed /tar");
        // Delta updates off: the compressed file, and what is installed still
        // counts as installed.
        assert_eq!(run(&art(&d, &p), Some(off)), "/packed");
        assert_eq!(size_of(&art(&d, &p), Some(off)), packed.len() as u64);
        // A changed program: the delta does not fit.
        std::fs::write(root.join("bin/server"), vec![1; old.len()]).unwrap();
        assert_eq!(run(&art(&d, &p), Some(one)), "/delta /packed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A published release (SPM_MANIFEST: its manifest.json's address) over
    /// an installed one (SPM_FROM, SPM_ROOT): whether its delta fits, asked
    /// from the server. SPM_FITS=no: it must not.
    #[test]
    #[ignore]
    fn a_published_delta_says_whether_it_fits() {
        let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("{n}"));
        let (from, root) = (var("SPM_FROM"), PathBuf::from(var("SPM_ROOT")));
        let m = fetch(&var("SPM_MANIFEST")).unwrap();
        let installed = Installed { version: &from, root: &root, delta: true };
        let art = m.artifacts.iter().find(|a| a.file == crate::native::WINDOWS_PAYLOAD).unwrap();
        let started = std::time::Instant::now();
        let got = delta_fits(delta_for(art, Some(installed)).unwrap(), installed);
        println!("{got:?} after {:?}", started.elapsed());
        assert_eq!(got.is_ok(), std::env::var("SPM_FITS").as_deref() != Ok("no"));
    }

    /// Real files: what scripts/make-deltas.py wrote (SPM_WAYS: its folder,
    /// with ways.json and the payload) over an installed release (SPM_FROM:
    /// its version, SPM_ROOT: its folder).
    #[test]
    #[ignore]
    fn a_releases_own_files_work() {
        let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("{n}"));
        let (folder, from, root) = (PathBuf::from(var("SPM_WAYS")), var("SPM_FROM"), PathBuf::from(var("SPM_ROOT")));
        let ways: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(folder.join("ways.json")).unwrap()).unwrap();
        for (file, way) in ways.as_object().unwrap() {
            let mut a = way.clone();
            a["file"] = file.clone().into();
            a["url"] = "".into();
            a["sha256"] = hash_file(&folder.join(file)).unwrap().into();
            a["size"] = std::fs::metadata(folder.join(file)).unwrap().len().into();
            let art: Artifact = serde_json::from_value(a).unwrap();
            let out = folder.join("out");
            let _ = std::fs::remove_dir_all(&out);
            std::fs::create_dir_all(&out).unwrap();
            let asked = std::cell::RefCell::new(Vec::new());
            let get = |_: &ProgressFn, a: &Artifact, to: &Path| {
                asked.borrow_mut().push(a.file.clone());
                std::fs::copy(folder.join(&a.file), to.join(&a.file)).unwrap();
                assert_eq!(hash_file(&to.join(&a.file)).unwrap(), a.sha256);
                Ok(to.join(&a.file))
            };
            for installed in [Some(Installed { version: &from, root: &root, delta: true }), None] {
                asked.borrow_mut().clear();
                let made = obtain(&crate::progress::noop(), &art, &out, installed, &get).unwrap();
                assert_eq!(hash_file(&made).unwrap(), art.sha256);
                assert!(asked.borrow().len() == 1 && asked.borrow()[0] != art.file, "{:?}", asked.borrow());
                println!("{file}: {:?}", asked.borrow());
                std::fs::remove_file(made).unwrap();
            }
        }
    }

    #[test]
    fn an_update_takes_sentients_own_file_only() {
        let a = |f: &str| format!(r#"{{"file":"{f}","url":"u","sha256":"x","size":10}}"#);
        let names: Vec<String> = crate::native::required_bundle_files().iter().map(|f| a(f)).chain([a(crate::native::VC_REDIST_EXE)]).collect();
        let m = parse(&format!(r#"{{"product":"SENTIENT","version":"4.4.4.0","artifacts":[{}]}}"#, names.join(","))).unwrap();
        let update: Vec<&str> = m.wanted_for_update().unwrap().into_iter().map(|a| a.file.as_str()).collect();
        assert_eq!(update.len(), 1);
        assert!(update[0].starts_with("sentient-payload"));
    }
}
