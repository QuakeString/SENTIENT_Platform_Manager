// Copyright © 2016-2026 The SENTIENT Authors

//! A gateway release file someone has at hand (no internet needed): its
//! Debian, rpm or Arch package, its Windows installer, or its image saved
//! with `docker save`. What it is, its version and its processor are read
//! from the file itself, never from its name, and it is checked against a
//! checksum file beside it when there is one.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::gateway_package::{Format, Package, RunsAs};

/// What a file is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Package(Package),
    /// A saved image: its name as it was saved, its processor (Docker's
    /// name for it).
    Image { reference: String, arch: String },
    Windows,
}

/// A gateway release file, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFile {
    pub path: PathBuf,
    pub kind: Kind,
    pub version: String,
    /// It matches a checksum file beside it (false: there is none).
    pub checked: bool,
}

/// What the computer that installs it is.
#[derive(Debug, Clone, Default)]
pub struct Target {
    pub windows: bool,
    /// Its processor, as any system names it (empty: not known).
    pub machine: String,
    /// The package it takes (None: not known).
    pub native: Option<Result<Package, crate::gateway_package::NoPackage>>,
    /// Docker is there (None: not known).
    pub docker: Option<bool>,
}

/// One name for a processor, whatever system names it.
fn processor(name: &str) -> &str {
    match name {
        "x86_64" | "amd64" | "AMD64" => "x86_64",
        "aarch64" | "arm64" | "ARM64" => "arm64",
        "armv7l" | "armv7hl" | "armv7h" | "armhf" | "arm" => "armv7",
        n => n,
    }
}

impl LocalFile {
    pub fn file_name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// How it runs the gateway (None: the Windows service).
    pub fn runs_as(&self) -> Option<RunsAs> {
        match self.kind {
            Kind::Package(_) => Some(RunsAs::Native),
            Kind::Image { .. } => Some(RunsAs::Docker),
            Kind::Windows => None,
        }
    }

    /// Copy it to `to` (a folder only this process writes) and read the copy
    /// again: what is installed is what was read.
    pub fn copy_to(&self, to: &Path) -> Result<(), String> {
        std::fs::copy(&self.path, to).map_err(|e| format!("{} could not be read: {e}", self.path.display()))?;
        let again = read(to)?;
        if again.version != self.version || again.kind != self.kind {
            return Err(format!("{} changed while it was read; nothing was installed.", self.path.display()));
        }
        Ok(())
    }

    /// Why it cannot be installed on that computer (None: it can).
    pub fn unfit(&self, to: &Target) -> Option<String> {
        match &self.kind {
            Kind::Windows if !to.windows => Some("This is the gateway's Windows installer, and that computer runs Linux. Choose a .deb, .rpm or Arch package, or a saved Docker image.".into()),
            Kind::Windows => None,
            _ if to.windows => Some("This is a gateway for Linux. On Windows, choose its installer (SentientGatewaySetup-….exe).".into()),
            Kind::Package(p) => match &to.native {
                Some(Ok(want)) if want.format != p.format => Some(format!("This is {}, and that computer takes {}.", format_words(p.format), format_words(want.format))),
                Some(Ok(want)) if want.arch != p.arch => Some(format!("This package is for the processor {}, and that computer's is {}.", p.arch, want.arch)),
                Some(Err(why)) => Some(why.to_string()),
                _ => None,
            },
            Kind::Image { arch, .. } => {
                if to.docker == Some(false) {
                    return Some("This is a Docker image, and Docker is not on that computer.".into());
                }
                (!to.machine.is_empty() && !arch.is_empty() && processor(arch) != processor(&to.machine)).then(|| format!("This image is for the processor {}, and that computer's is {}.", processor(arch), processor(&to.machine)))
            }
        }
    }
}

fn format_words(f: Format) -> &'static str {
    match f {
        Format::Deb => "a Debian package (.deb)",
        Format::Rpm => "an rpm package (.rpm)",
        Format::Arch => "an Arch package (.pkg.tar.zst)",
    }
}

const OTHER: &str = "This is not a Sentient Gateway file. Choose the gateway's .deb, .rpm or Arch package, its Windows installer, or its Docker image saved with docker save.";

/// Read `path`: what it is, its version, and whether a checksum beside it
/// matches. An error is a plain sentence: another product or kind of file, a
/// damaged one, or a checksum that does not match.
pub fn read(path: &Path) -> Result<LocalFile, String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("{} could not be opened: {e}", path.display()))?;
    let mut head = [0u8; 8];
    let n = f.read(&mut head).map_err(|e| format!("{} could not be read: {e}", path.display()))?;
    f.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let f = std::io::BufReader::new(f);
    let (kind, version) = match &head[..n] {
        h if h.starts_with(b"!<arch>\n") => deb(f)?,
        h if h.starts_with(&[0xed, 0xab, 0xee, 0xdb]) => rpm(f)?,
        h if h.starts_with(b"MZ") => windows(f)?,
        h if h.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) => arch(zstd::stream::read::Decoder::new(f).map_err(|_| OTHER.to_string())?)?,
        h if h.starts_with(&[0x1f, 0x8b]) => image(&|| Ok(Box::new(flate2::read::GzDecoder::new(open(path)?))))?,
        // An uncompressed Arch package (made from a delta) or a saved image.
        _ => arch(f).or_else(|_| image(&|| Ok(Box::new(open(path)?))))?,
    };
    if version.is_empty() {
        return Err("The file does not say which gateway version it is.".into());
    }
    let checked = check_sum(path)?;
    Ok(LocalFile { path: path.to_path_buf(), kind, version, checked })
}

fn open(path: &Path) -> Result<std::io::BufReader<std::fs::File>, String> {
    std::fs::File::open(path).map(std::io::BufReader::new).map_err(|e| format!("{} could not be opened: {e}", path.display()))
}

/// The SHA-256 a SHA256SUMS or `<file>.sha256` beside the file gives it:
/// true when it matches, an error when it does not, false when there is none.
fn check_sum(path: &Path) -> Result<bool, String> {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else { return Ok(false) };
    let beside = |n: &str| std::fs::read_to_string(path.with_file_name(n)).ok();
    let want = beside("SHA256SUMS")
        .and_then(|t| crate::gateway_package::sum_of(&t, &name))
        .or_else(|| crate::gateway::installer_sha256(beside(&format!("{name}.sha256")).as_deref(), None).filter(|h| h.len() == 64));
    let Some(want) = want else { return Ok(false) };
    let is = crate::manifest::sha256_file(path)?;
    if is != want {
        return Err(format!("{name} does not match the checksum beside it ({is} instead of {want}): it is damaged or was changed."));
    }
    Ok(true)
}

/// `Key: value` or `key = value` lines.
fn field<'a>(text: &'a str, key: &str, sep: char) -> Option<&'a str> {
    text.lines().filter_map(|l| l.split_once(sep)).find(|(k, _)| k.trim() == key).map(|(_, v)| v.trim())
}

/// `4.24.0-1` (and an epoch before it) as the gateway's version.
fn upstream(v: &str) -> String {
    v.rsplit(':').next().unwrap_or(v).split('-').next().unwrap_or_default().to_string()
}

fn package(name: &str, version: &str, format: Format, arch: &str) -> Result<(Kind, String), String> {
    if name != "sentient-gateway" {
        return Err(if name.is_empty() { OTHER.into() } else { format!("This is the package {name}, not the Sentient Gateway's.") });
    }
    let p = Package::new(format, arch).ok_or_else(|| format!("This package is for a processor the gateway has no package for ({arch})."))?;
    Ok((Kind::Package(p), upstream(version)))
}

const DAMAGED: &str = "The file is damaged: it could not be read to its end.";

/// A file's text in a tar.
fn in_tar(r: impl Read, want: &dyn Fn(&str) -> bool) -> Result<Option<String>, String> {
    let mut t = tar::Archive::new(r);
    for e in t.entries().map_err(|_| OTHER.to_string())? {
        let mut e = e.map_err(|_| OTHER.to_string())?;
        let name = e.path().map(|p| p.to_string_lossy().trim_start_matches("./").to_string()).unwrap_or_default();
        if want(&name) {
            let mut s = String::new();
            e.by_ref().take(4 << 20).read_to_string(&mut s).map_err(|_| DAMAGED.to_string())?;
            return Ok(Some(s));
        }
    }
    Ok(None)
}

/// A Debian package: an ar archive whose control member (a tar, packed or
/// not) has the control file.
fn deb(mut f: impl Read) -> Result<(Kind, String), String> {
    let mut magic = [0u8; 8];
    f.read_exact(&mut magic).map_err(|_| DAMAGED.to_string())?;
    loop {
        let mut h = [0u8; 60];
        f.read_exact(&mut h).map_err(|_| OTHER.to_string())?;
        let name = String::from_utf8_lossy(&h[..16]).trim().trim_end_matches('/').to_string();
        let size: u64 = String::from_utf8_lossy(&h[48..58]).trim().parse().map_err(|_| OTHER.to_string())?;
        if name.starts_with("control.tar") && size < 16 << 20 {
            let mut data = vec![0u8; size as usize];
            f.read_exact(&mut data).map_err(|_| DAMAGED.to_string())?;
            let plain = match name.rsplit('.').next().unwrap_or_default() {
                "xz" => {
                    let mut out = Vec::new();
                    lzma_rs::xz_decompress(&mut std::io::Cursor::new(data), &mut out).map_err(|_| DAMAGED.to_string())?;
                    out
                }
                "zst" => zstd::stream::decode_all(&data[..]).map_err(|_| DAMAGED.to_string())?,
                "gz" => {
                    let mut out = Vec::new();
                    flate2::read::GzDecoder::new(&data[..]).read_to_end(&mut out).map_err(|_| DAMAGED.to_string())?;
                    out
                }
                _ => data,
            };
            let c = in_tar(&plain[..], &|n| n == "control")?.ok_or(OTHER)?;
            let get = |k: &str| field(&c, k, ':').unwrap_or_default();
            return package(get("Package"), get("Version"), Format::Deb, get("Architecture"));
        }
        // The next member starts on an even byte.
        std::io::copy(&mut f.by_ref().take(size + size % 2), &mut std::io::sink()).map_err(|_| DAMAGED.to_string())?;
    }
}

/// An rpm: a 96-byte lead, the signature header, then the main header with
/// its name, version and architecture.
fn rpm(mut f: impl Read) -> Result<(Kind, String), String> {
    let mut lead = [0u8; 96];
    f.read_exact(&mut lead).map_err(|_| DAMAGED.to_string())?;
    let mut header = |pad: bool| -> Result<(Vec<u8>, Vec<u8>), String> {
        let mut h = [0u8; 16];
        f.read_exact(&mut h).map_err(|_| DAMAGED.to_string())?;
        if h[..3] != [0x8e, 0xad, 0xe8] {
            return Err(OTHER.into());
        }
        let n = |i: usize| u32::from_be_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]) as usize;
        let (entries, size) = (n(8), n(12));
        if entries > 1 << 16 || size > 64 << 20 {
            return Err(OTHER.into());
        }
        let (mut index, mut store) = (vec![0u8; entries * 16], vec![0u8; size]);
        f.read_exact(&mut index).and_then(|()| f.read_exact(&mut store)).map_err(|_| DAMAGED.to_string())?;
        if pad && size % 8 != 0 {
            let mut skip = vec![0u8; 8 - size % 8];
            f.read_exact(&mut skip).map_err(|_| DAMAGED.to_string())?;
        }
        Ok((index, store))
    };
    header(true)?;
    let (index, store) = header(false)?;
    let text = |tag: u32| -> String {
        index
            .chunks_exact(16)
            .find(|e| u32::from_be_bytes([e[0], e[1], e[2], e[3]]) == tag)
            .and_then(|e| store.get(u32::from_be_bytes([e[8], e[9], e[10], e[11]]) as usize..))
            .map(|s| String::from_utf8_lossy(s.split(|b| *b == 0).next().unwrap_or_default()).into_owned())
            .unwrap_or_default()
    };
    package(&text(1000), &text(1001), Format::Rpm, &text(1022))
}

/// An Arch package: its .PKGINFO.
fn arch(f: impl Read) -> Result<(Kind, String), String> {
    let info = in_tar(f, &|n| n == ".PKGINFO")?.ok_or(OTHER)?;
    let get = |k: &str| field(&info, k, '=').unwrap_or_default();
    package(get("pkgname"), get("pkgver"), Format::Arch, get("arch"))
}

/// An image saved with `docker save`: manifest.json names it and its
/// configuration, which names its processor.
fn image(open: &dyn Fn() -> Result<Box<dyn Read>, String>) -> Result<(Kind, String), String> {
    let manifest = in_tar(open()?, &|n| n == "manifest.json")?.ok_or(OTHER)?;
    let v: serde_json::Value = serde_json::from_str(&manifest).map_err(|_| OTHER.to_string())?;
    let mut seen = Vec::new();
    for m in v.as_array().into_iter().flatten() {
        for t in m["RepoTags"].as_array().into_iter().flatten().filter_map(|t| t.as_str()) {
            if !crate::gateway::is_gateway_image(t) {
                seen.push(t.to_string());
                continue;
            }
            let config = m["Config"].as_str().unwrap_or_default().to_string();
            let c: serde_json::Value = in_tar(open()?, &|n| n == config)?.and_then(|c| serde_json::from_str(&c).ok()).ok_or(DAMAGED)?;
            let arch = c["architecture"].as_str().unwrap_or_default().to_string();
            let tag = t.rsplit_once(':').map(|(_, t)| t).unwrap_or_default();
            // "4.24.0", or "4.24.0-arm64" for one processor.
            let version = tag.split('-').next().unwrap_or_default();
            let version = Some(version).filter(|v| v.starts_with(|c: char| c.is_ascii_digit())).or_else(|| c["config"]["Labels"]["org.opencontainers.image.version"].as_str()).unwrap_or_default();
            if version.is_empty() {
                return Err(format!("The image {t} does not say which version it is. Save it by its version: docker save quakestring/sentient-gateway-rs:<version>."));
            }
            return Ok((Kind::Image { reference: t.to_string(), arch }, version.to_string()));
        }
    }
    Err(match seen.first() {
        Some(s) => format!("This is the image {s}, not the Sentient Gateway's."),
        None => OTHER.into(),
    })
}

/// A Windows program's version resource: its product and version, UTF-16
/// strings that follow their names.
fn windows(mut f: impl Read) -> Result<(Kind, String), String> {
    let mut b = Vec::new();
    // The resources are at the front (the packed files follow them).
    f.by_ref().take(16 << 20).read_to_end(&mut b).map_err(|_| DAMAGED.to_string())?;
    let value = |key: &str| -> String {
        let k: Vec<u8> = key.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        let Some(i) = b.windows(k.len()).position(|w| w == k) else { return String::new() };
        let units: Vec<u16> = b[i + k.len()..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take(130).skip_while(|u| *u == 0).take_while(|u| *u != 0).collect();
        String::from_utf16_lossy(&units).trim().to_string()
    };
    let (product, what) = (value("ProductName"), value("FileDescription"));
    if product != "Sentient Gateway" {
        return Err(if product.is_empty() { OTHER.into() } else { format!("This is a program of {product}, not the Sentient Gateway's installer.") });
    }
    if !what.to_lowercase().contains("setup") {
        return Err("This is the gateway's program, not its installer. Choose SentientGatewaySetup-….exe.".into());
    }
    Ok((Kind::Windows, value("ProductVersion")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar_of(files: &[(&str, &str)]) -> Vec<u8> {
        let mut t = tar::Builder::new(Vec::new());
        for (n, c) in files {
            let mut h = tar::Header::new_gnu();
            h.set_size(c.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            t.append_data(&mut h, n, c.as_bytes()).unwrap();
        }
        t.into_inner().unwrap()
    }

    fn at(name: &str, data: &[u8]) -> PathBuf {
        let d = std::env::temp_dir().join(format!("spm-gwfile-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join(name);
        std::fs::write(&p, data).unwrap();
        p
    }

    fn deb_of(control: &str) -> Vec<u8> {
        let c = zstd::stream::encode_all(&tar_of(&[("./control", control)])[..], 1).unwrap();
        let mut out = b"!<arch>\n".to_vec();
        for (n, d) in [("debian-binary", &b"2.0\n"[..]), ("control.tar.zst", &c[..])] {
            out.extend(format!("{n:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n", 0, 0, 0, 100644, d.len()).bytes());
            out.extend(d);
            if d.len() % 2 == 1 {
                out.push(b'\n');
            }
        }
        out
    }

    const IMAGE: &str = r#"[{"Config":"c.json","RepoTags":["quakestring/sentient-gateway-rs:4.24.0"],"Layers":[]}]"#;

    #[test]
    fn each_kind_is_read_from_the_file_itself() {
        // The name says nothing true.
        let p = at("holiday.bin", &deb_of("Package: sentient-gateway\nVersion: 4.24.0-1\nArchitecture: arm64\n"));
        let f = read(&p).unwrap();
        assert_eq!((f.version.as_str(), f.kind.clone(), f.checked), ("4.24.0", Kind::Package(Package::new(Format::Deb, "arm64").unwrap()), false));
        assert!(read(&at("o.deb", &deb_of("Package: nginx\nVersion: 1\nArchitecture: amd64\n"))).unwrap_err().contains("nginx"));
        let arch = zstd::stream::encode_all(&tar_of(&[(".PKGINFO", "pkgname = sentient-gateway\npkgver = 4.24.0-1\narch = x86_64\n")])[..], 1).unwrap();
        assert_eq!(read(&at("a.pkg.tar.zst", &arch)).unwrap().kind, Kind::Package(Package::new(Format::Arch, "x86_64").unwrap()));
        let img = tar_of(&[("c.json", r#"{"architecture":"amd64"}"#), ("manifest.json", IMAGE)]);
        let f = read(&at("i.tar", &img)).unwrap();
        assert_eq!((f.version.as_str(), f.runs_as()), ("4.24.0", Some(RunsAs::Docker)));
        let other = tar_of(&[("c.json", "{}"), ("manifest.json", &IMAGE.replace("quakestring/sentient-gateway-rs", "nginx"))]);
        assert!(read(&at("n.tar", &other)).unwrap_err().contains("nginx:4.24.0"));
        for junk in [&b"hello"[..], &b""[..], &b"!<arch>\nxx"[..], &b"\x1f\x8bzz"[..], &b"MZ"[..]] {
            assert!(read(&at("junk", junk)).is_err(), "{junk:?}");
        }
    }

    #[test]
    fn a_checksum_beside_it_is_checked() {
        let p = at("s.deb", &deb_of("Package: sentient-gateway\nVersion: 4.24.0-1\nArchitecture: amd64\n"));
        let is = crate::manifest::sha256_file(&p).unwrap();
        std::fs::write(p.with_file_name("SHA256SUMS"), format!("{is}  s.deb\n")).unwrap();
        assert!(read(&p).unwrap().checked);
        std::fs::write(p.with_file_name("SHA256SUMS"), format!("{}  s.deb\n", "0".repeat(64))).unwrap();
        assert!(read(&p).unwrap_err().contains("does not match"));
    }

    #[test]
    fn what_does_not_fit_is_said() {
        let f = |kind| LocalFile { path: "x".into(), kind, version: "4.24.0".into(), checked: false };
        let deb = f(Kind::Package(Package::new(Format::Deb, "amd64").unwrap()));
        let here = |p: Package| Target { windows: false, machine: "x86_64".into(), native: Some(Ok(p)), docker: Some(false) };
        assert_eq!(deb.unfit(&here(Package::new(Format::Deb, "amd64").unwrap())), None);
        assert!(deb.unfit(&here(Package::new(Format::Rpm, "x86_64").unwrap())).unwrap().contains("rpm"));
        assert!(deb.unfit(&here(Package::new(Format::Deb, "arm64").unwrap())).unwrap().contains("arm64"));
        assert!(deb.unfit(&Target { windows: true, ..Default::default() }).is_some());
        assert!(f(Kind::Windows).unfit(&Target::default()).is_some() && f(Kind::Windows).unfit(&Target { windows: true, ..Default::default() }).is_none());
        let img = |a: &str| f(Kind::Image { reference: "r".into(), arch: a.into() });
        let docker = Target { machine: "aarch64".into(), docker: Some(true), ..Default::default() };
        assert!(img("arm64").unfit(&docker).is_none() && img("amd64").unfit(&docker).is_some());
        assert!(img("amd64").unfit(&here(Package::new(Format::Deb, "amd64").unwrap())).unwrap().contains("Docker is not"));
    }

    /// Real release files (SPM_GATEWAY_FILES=<folder>): every one is read.
    #[test]
    #[ignore]
    fn the_release_files() {
        for e in std::fs::read_dir(std::env::var("SPM_GATEWAY_FILES").unwrap()).unwrap().flatten() {
            println!("{} -> {:?}", e.file_name().to_string_lossy(), read(&e.path()).map(|f| (f.version, f.kind, f.checked)));
        }
    }
}
