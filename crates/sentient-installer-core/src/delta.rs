// Copyright © 2016-2026 The SENTIENT Authors

//! Delta updates: a new release's file made from the program files already
//! on this computer plus a small download.
//!
//! A delta describes one target file (a SENTIENT payload, a Platform Manager
//! program, a Linux package) as a list of pieces:
//! - a file of the installed release, byte for byte;
//! - a patch (bsdiff) over a file of the installed release: programs;
//! - the rest, zstd-compressed with the installed release's changed and
//!   dropped files as its reference.
//!
//! What comes out is the very file the release publishes, checked by its
//! SHA-256, so everything after the download (signatures, unpacking, the
//! safe update) is the same as for a full download. Whatever does not fit
//! (another version installed, a changed file) is an error here, and the
//! caller downloads the whole file.
//!
//! The format: [`MAGIC`], the header's packed length (u32, little endian),
//! the header (JSON, zstd), the patches in order, the zstd stream.
//!
//! Made by `sidelta` (src/bin/sidelta.rs) in the publish scripts.

use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAGIC: &[u8; 8] = b"STDELTA1";

/// The argument that turns delta updates off for one job: the operator's
/// setting, handed to a job that runs as another user or on a server.
pub const OFF_ARG: &str = "--no-delta";

/// On unless this process was told otherwise ([`set_enabled`]).
static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Whether an update may use a delta. Off: every update downloads the
/// complete files.
pub fn enabled() -> bool {
    ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// The zstd window: the reference and the rest together fit in it.
const WINDOW_LOG: u32 = 28;

/// Files from this size on are patched on their own; smaller ones share the
/// zstd stream.
const PATCH_FROM: usize = 1 << 20;

/// No header is near this size (a SENTIENT payload's, some 13,000 files, is
/// about 1 MB).
const HEADER_LIMIT: u64 = 64 << 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Header {
    /// The target file's SHA-256 (lower-case hex) and size.
    pub sha256: String,
    pub size: u64,
    /// The release it is made from.
    #[serde(default)]
    pub from: String,
    /// Files of that release, with their sizes, named as the caller finds them.
    base: Vec<(String, u64)>,
    /// Which of them are the zstd stream's reference, in order.
    reference: Vec<u32>,
    /// Packed size of each patch.
    patches: Vec<u64>,
    ops: Vec<Op>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Op {
    /// The next bytes of the zstd stream.
    #[serde(rename = "l")]
    Literal(u64),
    /// This base file as it is.
    #[serde(rename = "c")]
    Copy(u32),
    /// Patch `.0` over base file `.1`, giving `.2` bytes.
    #[serde(rename = "p")]
    Patch(u32, u32, u64),
}

/// A piece of the target that is one whole file.
#[derive(Debug, Clone)]
pub struct Part {
    pub name: String,
    pub offset: usize,
    pub len: usize,
}

/// A name that stays inside the folder it is looked up in.
fn is_plain(name: &str) -> bool {
    !name.is_empty() && !name.contains('\\') && !name.contains(':') && Path::new(name).components().all(|c| matches!(c, Component::Normal(_)))
}

/// Make the delta that turns the files `base` (name, content) into `target`,
/// whose files are at `parts` (in order, not overlapping).
pub fn make(from: &str, base: &[(String, &[u8])], target: &[u8], parts: &[Part]) -> Result<Vec<u8>, String> {
    let index: std::collections::HashMap<&str, usize> = base.iter().enumerate().map(|(i, (n, _))| (n.as_str(), i)).collect();
    let mut used: Vec<usize> = Vec::new();
    let mut unchanged = vec![false; base.len()];
    let mut patched = vec![false; base.len()];
    // (op, base file) with base indices of `base`, renumbered below.
    let mut ops: Vec<Op> = Vec::new();
    let mut rest: Vec<u8> = Vec::new();
    let mut patches: Vec<Vec<u8>> = Vec::new();
    let mut at = 0;
    let literal = |ops: &mut Vec<Op>, rest: &mut Vec<u8>, bytes: &[u8]| {
        if bytes.is_empty() {
            return;
        }
        rest.extend_from_slice(bytes);
        match ops.last_mut() {
            Some(Op::Literal(n)) => *n += bytes.len() as u64,
            _ => ops.push(Op::Literal(bytes.len() as u64)),
        }
    };
    for p in parts {
        if p.offset < at || p.offset + p.len > target.len() {
            return Err(format!("{}: its place in the file overlaps another's", p.name));
        }
        let new = &target[p.offset..p.offset + p.len];
        let Some(&i) = index.get(p.name.as_str()).filter(|_| p.len > 0 && is_plain(&p.name)) else { continue };
        let old = base[i].1;
        if old == new {
            literal(&mut ops, &mut rest, &target[at..p.offset]);
            ops.push(Op::Copy(i as u32));
            unchanged[i] = true;
            at = p.offset + p.len;
        } else if p.len >= PATCH_FROM && !old.is_empty() {
            let mut patch = Vec::new();
            qbsdiff::Bsdiff::new(old, new).compare(std::io::Cursor::new(&mut patch)).map_err(|e| format!("{}: {e}", p.name))?;
            literal(&mut ops, &mut rest, &target[at..p.offset]);
            ops.push(Op::Patch(patches.len() as u32, i as u32, p.len as u64));
            patches.push(patch);
            patched[i] = true;
            at = p.offset + p.len;
        }
    }
    literal(&mut ops, &mut rest, &target[at..]);

    // The reference: every file that is gone or changed (a renamed script of
    // the web page is close to the one it replaces).
    let reference: Vec<usize> = (0..base.len()).filter(|&i| !unchanged[i] && !patched[i] && !base[i].1.is_empty() && is_plain(&base[i].0)).collect();
    let mut number = vec![u32::MAX; base.len()];
    for i in 0..base.len() {
        if unchanged[i] || patched[i] || reference.contains(&i) {
            number[i] = used.len() as u32;
            used.push(i);
        }
    }
    for op in &mut ops {
        match op {
            Op::Copy(i) | Op::Patch(_, i, _) => *i = number[*i as usize],
            Op::Literal(_) => {}
        }
    }
    let prefix: Vec<u8> = reference.iter().flat_map(|&i| base[i].1.iter().copied()).collect();
    let packed_rest = {
        let mut enc = zstd::stream::write::Encoder::with_ref_prefix(Vec::new(), 19, &prefix).map_err(|e| e.to_string())?;
        enc.window_log(WINDOW_LOG).map_err(|e| e.to_string())?;
        enc.long_distance_matching(true).map_err(|e| e.to_string())?;
        enc.write_all(&rest).map_err(|e| e.to_string())?;
        enc.finish().map_err(|e| e.to_string())?
    };
    let header = Header {
        sha256: hex(&Sha256::digest(target)),
        size: target.len() as u64,
        from: from.into(),
        base: used.iter().map(|&i| (base[i].0.clone(), base[i].1.len() as u64)).collect(),
        reference: reference.iter().map(|&i| number[i]).collect(),
        patches: patches.iter().map(|p| p.len() as u64).collect(),
        ops,
    };
    let json = zstd::bulk::compress(&serde_json::to_vec(&header).map_err(|e| e.to_string())?, 19).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(packed_rest.len() + json.len() + 12 + patches.iter().map(Vec::len).sum::<usize>());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(&json);
    for p in &patches {
        out.extend_from_slice(p);
    }
    out.extend_from_slice(&packed_rest);
    Ok(out)
}

/// The header of the delta read from `r`, which is then at its first patch.
fn header_of(r: &mut impl Read) -> Result<Header, String> {
    let short = |e: std::io::Error| format!("the delta is damaged ({e})");
    let mut magic = [0u8; 8];
    r.read_exact(&mut magic).map_err(short)?;
    if &magic != MAGIC {
        return Err("the delta has a format this version does not know".into());
    }
    let mut len = [0u8; 4];
    r.read_exact(&mut len).map_err(short)?;
    let mut json = Vec::new();
    zstd::stream::read::Decoder::new(r.by_ref().take(u32::from_le_bytes(len) as u64))
        .map_err(short)?
        .take(HEADER_LIMIT)
        .read_to_end(&mut json)
        .map_err(short)?;
    serde_json::from_slice(&json).map_err(|e| format!("the delta is damaged ({e})"))
}

/// Whether the files a delta is made from are here, by its header alone
/// (the first bytes of `r`, a download not checked yet): an error says which
/// one is missing or has another size. [`apply`] checks their content.
pub fn fits(r: &mut impl Read, find: &dyn Fn(&str) -> PathBuf) -> Result<(), String> {
    header_of(r)?.base.iter().try_for_each(|(name, size)| base_file(name, *size, find).map(|_| ()))
}

/// The installed file a delta names, when it is there in the right size.
fn base_file(name: &str, size: u64, find: &dyn Fn(&str) -> PathBuf) -> Result<PathBuf, String> {
    if !is_plain(name) {
        return Err(format!("the delta names {name}, which is not a file of the installed version"));
    }
    let path = find(name);
    let have = std::fs::metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?.len();
    if have != size {
        return Err(format!("{} is not the installed version's own file ({have} bytes instead of {size})", path.display()));
    }
    Ok(path)
}

/// What the delta `file` makes (its header, unchecked).
pub fn header(file: &Path) -> Result<Header, String> {
    header_of(&mut open(file)?)
}

fn open(file: &Path) -> Result<std::io::BufReader<std::fs::File>, String> {
    std::fs::File::open(file).map(std::io::BufReader::new).map_err(|e| format!("open {}: {e}", file.display()))
}

/// Writes the target: counts, hashes, and refuses more than was announced.
struct Out {
    file: std::io::BufWriter<std::fs::File>,
    hash: Sha256,
    written: u64,
    limit: u64,
}

impl Write for Out {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.written + buf.len() as u64 > self.limit {
            return Err(std::io::Error::other("it makes a larger file than it says"));
        }
        self.file.write_all(buf)?;
        self.hash.update(buf);
        self.written += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// Write `out`, the file `delta` makes from the installed files, which
/// `find` gives by name. `sha256`: the SHA-256 the release publishes for that
/// file; None takes the delta's own word (only for a delta that was itself
/// checked). `out` exists afterwards only when its SHA-256 is right.
pub fn apply(delta: &Path, find: &dyn Fn(&str) -> PathBuf, out: &Path, sha256: Option<&str>) -> Result<(), String> {
    let part = out.with_file_name(format!("{}.part", out.file_name().unwrap_or_default().to_string_lossy()));
    let done = apply_to(delta, find, &part, sha256).and_then(|()| std::fs::rename(&part, out).map_err(|e| format!("rename {}: {e}", part.display())));
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

fn apply_to(delta: &Path, find: &dyn Fn(&str) -> PathBuf, part: &Path, sha256: Option<&str>) -> Result<(), String> {
    let mut r = open(delta)?;
    let h = header_of(&mut r)?;
    let want = sha256.unwrap_or(&h.sha256);
    if !h.sha256.eq_ignore_ascii_case(want) {
        return Err("the delta makes another file".into());
    }
    let read = |i: u32| -> Result<Vec<u8>, String> {
        let (name, size) = h.base.get(i as usize).ok_or("the delta is damaged")?;
        // Its size first: a wrong one is not read at all.
        let path = base_file(name, *size, find)?;
        std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))
    };
    let mut patches = Vec::new();
    let have = std::fs::metadata(delta).map_err(|e| format!("{}: {e}", delta.display()))?.len();
    for len in &h.patches {
        if *len > have {
            return Err("the delta is damaged".into());
        }
        let mut p = vec![0; *len as usize];
        r.read_exact(&mut p).map_err(|e| format!("the delta is damaged ({e})"))?;
        patches.push(p);
    }
    let mut prefix = Vec::new();
    for &i in &h.reference {
        prefix.append(&mut read(i)?);
    }
    let mut rest = zstd::stream::read::Decoder::with_ref_prefix(r, &prefix).map_err(|e| e.to_string())?;
    rest.window_log_max(WINDOW_LOG + 1).map_err(|e| e.to_string())?;

    let file = std::fs::File::create(part).map_err(|e| format!("create {}: {e}", part.display()))?;
    let mut o = Out { file: std::io::BufWriter::with_capacity(1 << 20, file), hash: Sha256::new(), written: 0, limit: h.size };
    let failed = |e: std::io::Error| format!("write {}: {e}", part.display());
    for op in &h.ops {
        if crate::cancel::is_cancelled() {
            return Err("Cancelled.".into());
        }
        match *op {
            Op::Literal(n) => {
                if std::io::copy(&mut rest.by_ref().take(n), &mut o).map_err(failed)? != n {
                    return Err("the delta is damaged (it ends early)".into());
                }
            }
            Op::Copy(i) => o.write_all(&read(i)?).map_err(failed)?,
            Op::Patch(p, i, n) => {
                let patch = patches.get(p as usize).ok_or("the delta is damaged")?;
                let old = read(i)?;
                let got = qbsdiff::Bspatch::new(patch).and_then(|b| b.apply(&old, &mut o)).map_err(failed)?;
                if got != n {
                    return Err("the delta is damaged (a patch gives another size)".into());
                }
            }
        }
    }
    o.flush().map_err(failed)?;
    let got = hex(&o.hash.finalize());
    if o.written != h.size || !got.eq_ignore_ascii_case(want) {
        return Err("a file of the installed version was changed, so the delta does not fit it".into());
    }
    Ok(())
}

/// The files in the tar `data` (starting `at` bytes into the target), for
/// [`make`]. Plain entries only; names longer than the header's field come
/// from GNU or PAX entries.
pub fn tar_parts(data: &[u8], at: usize) -> Result<Vec<Part>, String> {
    let bad = || "not a tar this reads".to_string();
    let text = |b: &[u8]| String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or_default()).into_owned();
    let mut parts = Vec::new();
    let mut long: Option<String> = None;
    let mut pos = 0;
    while pos + 512 <= data.len() {
        let h = &data[pos..pos + 512];
        if h.iter().all(|b| *b == 0) {
            break;
        }
        let size = if h[124] & 0x80 != 0 {
            h[128..136].iter().fold(0u64, |n, b| n << 8 | *b as u64) as usize
        } else {
            usize::from_str_radix(text(&h[124..136]).trim(), 8).map_err(|_| bad())?
        };
        let start = pos + 512;
        let body = data.get(start..start.checked_add(size).ok_or_else(bad)?).ok_or_else(bad)?;
        match h[156] {
            b'L' => long = Some(text(body)),
            b'x' => {
                let s = String::from_utf8_lossy(body);
                if let Some(p) = s.lines().find_map(|l| l.split_once(' ').and_then(|(_, kv)| kv.strip_prefix("path="))) {
                    long = Some(p.to_string());
                }
            }
            kind => {
                let name = long.take().unwrap_or_else(|| {
                    let prefix = if &h[257..263] == b"ustar\0" { text(&h[345..500]) } else { String::new() };
                    if prefix.is_empty() { text(&h[..100]) } else { format!("{prefix}/{}", text(&h[..100])) }
                });
                if matches!(kind, b'0' | 0) && size > 0 {
                    parts.push(Part { name: name.trim_start_matches("./").to_string(), offset: at + start, len: size });
                }
            }
        }
        pos = start + size.div_ceil(512) * 512;
    }
    Ok(parts)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(seed: u64, n: usize) -> Vec<u8> {
        let mut x = seed | 1;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }

    struct Dir(PathBuf);
    impl Dir {
        fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("spm-delta-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(d.join("bin")).unwrap();
            Dir(d)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// An "installed" release in a folder, and the next one as a target of
    /// three files with gaps between them.
    fn case(name: &str) -> (Dir, Vec<u8>, Vec<u8>) {
        let dir = Dir::new(name);
        let program = noise(1, 2_000_000);
        let same = noise(2, 300_000);
        let script = noise(3, 200_000);
        for (n, b) in [("bin/server", &program), ("same.bin", &same), ("chunk-A.js", &script)] {
            std::fs::write(dir.0.join(n), b).unwrap();
        }
        let mut new_program = program.clone();
        new_program.splice(1_000_000..1_000_000, noise(4, 5_000));
        new_program[1_500_000] ^= 1;
        let mut new_script = script.clone();
        new_script[100_000] ^= 1;
        let mut target = b"head".to_vec();
        let mut parts = Vec::new();
        for (n, b) in [("bin/server", &new_program), ("same.bin", &same), ("chunk-B.js", &new_script)] {
            parts.push(Part { name: n.into(), offset: target.len(), len: b.len() });
            target.extend_from_slice(b);
            target.extend_from_slice(b"gap");
        }
        let base = [("bin/server".to_string(), &program[..]), ("same.bin".into(), &same), ("chunk-A.js".into(), &script)];
        let delta = make("1.0", &base, &target, &parts).unwrap();
        (dir, target, delta)
    }

    #[test]
    fn a_delta_makes_the_new_file_and_is_small() {
        let (dir, target, delta) = case("ok");
        assert!(delta.len() < 20_000, "{} bytes", delta.len());
        let (d, out) = (dir.0.join("d"), dir.0.join("out"));
        std::fs::write(&d, &delta).unwrap();
        let sha = hex(&Sha256::digest(&target));
        assert_eq!(header(&d).unwrap().sha256, sha);
        apply(&d, &|n| dir.0.join(n), &out, Some(&sha)).unwrap();
        assert!(std::fs::read(&out).unwrap() == target);
        // For another file than the release's: refused.
        assert!(apply(&d, &|n| dir.0.join(n), &dir.0.join("no"), Some(&"0".repeat(64))).is_err());
        assert!(!dir.0.join("no").exists());
    }

    #[test]
    fn a_changed_missing_or_resized_file_gives_no_output() {
        let (dir, _, delta) = case("changed");
        let (d, out) = (dir.0.join("d"), dir.0.join("out"));
        std::fs::write(&d, &delta).unwrap();
        let mut same = std::fs::read(dir.0.join("same.bin")).unwrap();
        same[7] ^= 1;
        for content in [Some(same.clone()), Some(same[1..].to_vec()), None] {
            match content {
                Some(c) => std::fs::write(dir.0.join("same.bin"), c).unwrap(),
                None => std::fs::remove_file(dir.0.join("same.bin")).unwrap(),
            }
            assert!(apply(&d, &|n| dir.0.join(n), &out, None).is_err());
            assert!(!out.exists() && !dir.0.join("out.part").exists());
        }
    }

    #[test]
    fn a_delta_says_from_its_start_whether_it_fits() {
        let (dir, _, delta) = case("fits");
        // Its first bytes are enough: nothing after the header is read.
        let len = u32::from_le_bytes(delta[8..12].try_into().unwrap()) as usize;
        let start = &delta[..12 + len];
        fits(&mut &start[..], &|n| dir.0.join(n)).unwrap();
        std::fs::remove_file(dir.0.join("same.bin")).unwrap();
        let why = fits(&mut &start[..], &|n| dir.0.join(n)).unwrap_err();
        assert!(why.contains("same.bin"), "{why}");
        assert!(fits(&mut &start[..40], &|n| dir.0.join(n)).is_err());
    }

    #[test]
    fn a_cut_delta_is_an_error_not_a_panic() {
        let (dir, _, delta) = case("cut");
        let (d, out) = (dir.0.join("d"), dir.0.join("out"));
        for n in [0, 5, 11, 40, delta.len() / 2, delta.len() - 1] {
            std::fs::write(&d, &delta[..n]).unwrap();
            assert!(apply(&d, &|n| dir.0.join(n), &out, None).is_err(), "{n}");
            assert!(!out.exists());
        }
    }

    #[test]
    fn a_delta_reads_nothing_outside_the_installed_files() {
        for bad in ["../etc/passwd", "/etc/passwd", "a/../../b", r"..\b", r"C:\b", "", "./x"] {
            assert!(!is_plain(bad), "{bad}");
        }
        assert!(is_plain("bin/sentient-server") && is_plain("ui/a..b.js"));
    }
}
