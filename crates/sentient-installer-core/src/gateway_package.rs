// Copyright © 2016-2026 The SENTIENT Authors

//! The gateway's own Linux packages (deb, rpm and Arch, in the gateway-<v>
//! releases): which one a computer takes, or why it takes none. Used by the
//! install and update of a native gateway (crate::distro::gateway_native)
//! and by the window's "Runs as", also for a server from Windows.

use crate::releases::Asset;

/// How an install runs the gateway on Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunsAs {
    /// The service sentient-gateway.service, from the gateway's package.
    Native,
    /// The container sentient-gateway.
    Docker,
}

/// A package format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Deb,
    Rpm,
    Arch,
}

/// The package a computer takes: its format and the architecture as that
/// format names it (amd64, x86_64, armv7hl…).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub format: Format,
    pub arch: &'static str,
}

/// Why a computer takes no package. Travels as a word in `gateway-status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoPackage {
    /// No systemd running.
    Systemd,
    /// Not a deb, rpm or Arch system.
    Distro,
    /// Not x86_64, arm64 or armv7.
    Arch,
    /// An image-based system (rpm-ostree): packages are not installed on it.
    Image,
}

impl NoPackage {
    pub fn word(self) -> &'static str {
        match self {
            NoPackage::Systemd => "systemd",
            NoPackage::Distro => "distro",
            NoPackage::Arch => "arch",
            NoPackage::Image => "image",
        }
    }
}

impl std::fmt::Display for NoPackage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            NoPackage::Systemd => "This computer does not run systemd, which the gateway's service needs.",
            NoPackage::Distro => "The gateway has packages for Debian, Ubuntu, Fedora, RHEL, openSUSE and Arch, and this Linux is none of them.",
            NoPackage::Arch => "The gateway has no package for this processor (x86_64, arm64 and armv7 have one).",
            NoPackage::Image => "This Linux is installed as an image, so packages are not installed on it.",
        })
    }
}

impl Package {
    /// The architecture `machine` (uname -m, or dpkg's name) in `format`.
    pub(crate) fn new(format: Format, machine: &str) -> Option<Package> {
        let n = match machine {
            "x86_64" | "amd64" => 0,
            "aarch64" | "arm64" => 1,
            "armv7l" | "armv7hl" | "armv7h" | "armhf" => 2,
            _ => return None,
        };
        let arch = match format {
            Format::Deb => ["amd64", "arm64", "armhf"][n],
            Format::Rpm => ["x86_64", "aarch64", "armv7hl"][n],
            Format::Arch => ["x86_64", "aarch64", "armv7h"][n],
        };
        Some(Package { format, arch })
    }

    /// `deb/amd64`: how `gateway-status` says it.
    pub fn word(&self) -> String {
        let f = match self.format {
            Format::Deb => "deb",
            Format::Rpm => "rpm",
            Format::Arch => "arch",
        };
        format!("{f}/{}", self.arch)
    }

    /// The release's file for it (packaging/linux/build.sh in the gateway
    /// repository names them; the number after the version is the package's).
    pub fn is_file(&self, name: &str, version: &str) -> bool {
        let (head, tail) = match self.format {
            Format::Deb => (format!("sentient-gateway_{version}-"), format!("_{}.deb", self.arch)),
            Format::Rpm => (format!("sentient-gateway-{version}-"), format!(".{}.rpm", self.arch)),
            Format::Arch => (format!("sentient-gateway-{version}-"), format!("-{}.pkg.tar.zst", self.arch)),
        };
        name.strip_prefix(&head).and_then(|r| r.strip_suffix(&tail)).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    }

    pub fn find<'a>(&self, packages: &'a [Asset], version: &str) -> Option<&'a Asset> {
        packages.iter().find(|a| self.is_file(&a.name, version))
    }
}

/// A release's file that is one of the gateway's Linux packages.
pub fn is_package_file(name: &str) -> bool {
    name.starts_with("sentient-gateway") && (name.ends_with(".deb") || name.ends_with(".rpm") || name.ends_with(".pkg.tar.zst"))
}

/// The delta update of the package file `name` from version `from`
/// (crate::delta, scripts/make-deltas.py).
pub fn delta_name(name: &str, from: &str) -> String {
    format!("{name}.from-{from}.delta")
}

/// [`Package::word`] / [`NoPackage::word`] (after `no/`) read back. None:
/// an agent that does not say.
pub fn of_word(word: &str) -> Option<Result<Package, NoPackage>> {
    let (a, b) = word.split_once('/')?;
    let format = match a {
        "deb" => Format::Deb,
        "rpm" => Format::Rpm,
        "arch" => Format::Arch,
        "no" => {
            return [NoPackage::Systemd, NoPackage::Distro, NoPackage::Arch, NoPackage::Image].into_iter().find(|n| n.word() == b).map(Err);
        }
        _ => return None,
    };
    Package::new(format, b).map(Ok)
}

pub fn to_word(p: &Result<Package, NoPackage>) -> String {
    match p {
        Ok(p) => p.word(),
        Err(n) => format!("no/{}", n.word()),
    }
}

/// The package format of a Linux by its os-release ID and ID_LIKE.
fn format_of_ids(ids: &str) -> Option<Format> {
    ids.split_whitespace().find_map(|id| match id {
        "debian" | "ubuntu" | "raspbian" => Some(Format::Deb),
        "fedora" | "rhel" | "centos" | "suse" | "sles" => Some(Format::Rpm),
        "arch" | "archarm" => Some(Format::Arch),
        _ if id.starts_with("opensuse") => Some(Format::Rpm),
        _ => None,
    })
}

/// What a server takes, from what its first connection said (os-release's
/// ID and `uname -m`), for an agent too old to say itself. None: the ID
/// alone does not tell.
pub fn of_distro(id: &str, machine: &str) -> Option<Result<Package, NoPackage>> {
    let id = match id {
        "linuxmint" | "pop" => "ubuntu",
        "rocky" | "almalinux" | "ol" => "rhel",
        "manjaro" | "endeavouros" | "cachyos" => "arch",
        id => id,
    };
    format_of_ids(id).map(|f| Package::new(f, machine).ok_or(NoPackage::Arch))
}

/// Reads what [`of_probe`] needs, on the computer itself.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) const PROBE: &str = r#". /etc/os-release 2>/dev/null
echo "ids=$ID $ID_LIKE"
echo "machine=$(uname -m)"
echo "dpkg=$(dpkg --print-architecture 2>/dev/null)"
for p in apt-get dnf zypper pacman; do command -v "$p" >/dev/null 2>&1 && echo "pm=$p"; done
[ -d /run/systemd/system ] && echo "systemd=1"
[ -e /run/ostree-booted ] && echo "image=1"
exit 0"#;

/// The package for the computer [`PROBE`] ran on.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn of_probe(out: &str) -> Result<Package, NoPackage> {
    let all = |k: &str| out.lines().filter_map(|l| l.split_once('=')).filter(|(n, v)| *n == k && !v.trim().is_empty()).map(|(_, v)| v.trim()).collect::<Vec<_>>();
    let one = |k: &str| all(k).first().copied().unwrap_or_default();
    if all("systemd").is_empty() {
        return Err(NoPackage::Systemd);
    }
    if !all("image").is_empty() {
        return Err(NoPackage::Image);
    }
    let pm = all("pm");
    let runs = |f: Format| match f {
        Format::Deb => pm.contains(&"apt-get"),
        Format::Rpm => pm.contains(&"dnf") || pm.contains(&"zypper"),
        Format::Arch => pm.contains(&"pacman"),
    };
    // The system's own family; a manager alone says little (Fedora and
    // Debian both package other systems' managers), so it decides only for
    // a system that names no family.
    let format = match format_of_ids(one("ids")) {
        Some(f) => Some(f).filter(|f| runs(*f)),
        None => [Format::Deb, Format::Rpm, Format::Arch].into_iter().find(|f| runs(*f)),
    }
    .ok_or(NoPackage::Distro)?;
    // dpkg's own architecture: a 32-bit system may run a 64-bit kernel.
    let machine = if format == Format::Deb && !one("dpkg").is_empty() { one("dpkg") } else { one("machine") };
    Package::new(format, machine).ok_or(NoPackage::Arch)
}

/// `name`'s SHA-256 in a SHA256SUMS file.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn sum_of(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hash, file) = l.split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name && hash.len() == 64).then(|| hash.to_ascii_lowercase())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The files of the release gateway-4.19.1.
    const FILES: [&str; 13] = [
        "sentient-gateway-4.19.1-1-aarch64.pkg.tar.zst",
        "sentient-gateway-4.19.1-1-armv7h.pkg.tar.zst",
        "sentient-gateway-4.19.1-1-x86_64.pkg.tar.zst",
        "sentient-gateway-4.19.1-1.aarch64.rpm",
        "sentient-gateway-4.19.1-1.armv7hl.rpm",
        "sentient-gateway-4.19.1-1.x86_64.rpm",
        "sentient-gateway-4.19.1-linux-aarch64.tar.gz",
        "sentient-gateway-4.19.1-linux-x86_64.tar.gz",
        "sentient-gateway_4.19.1-1_amd64.deb",
        "sentient-gateway_4.19.1-1_arm64.deb",
        "sentient-gateway_4.19.1-1_armhf.deb",
        "SentientGatewaySetup-4.19.1.exe",
        "SHA256SUMS",
    ];

    fn probe(ids: &str, machine: &str, dpkg: &str, pm: &str, more: &str) -> String {
        let pms: String = pm.split_whitespace().map(|p| format!("pm={p}\n")).collect();
        format!("ids={ids}\nmachine={machine}\ndpkg={dpkg}\n{pms}{more}")
    }

    fn file(p: &Package) -> &'static str {
        let found: Vec<&&str> = FILES.iter().filter(|f| p.is_file(f, "4.19.1")).collect();
        assert_eq!(found.len(), 1, "{p:?}: {found:?}");
        assert!(is_package_file(found[0]));
        found[0]
    }

    #[test]
    fn each_system_takes_its_own_package() {
        let on = "systemd=1\n";
        for (p, want) in [
            (probe("ubuntu debian", "x86_64", "amd64", "apt-get", on), "sentient-gateway_4.19.1-1_amd64.deb"),
            (probe("debian ", "aarch64", "arm64", "apt-get", on), "sentient-gateway_4.19.1-1_arm64.deb"),
            // A 32-bit Raspberry Pi OS on a 64-bit kernel.
            (probe("raspbian debian", "aarch64", "armhf", "apt-get", on), "sentient-gateway_4.19.1-1_armhf.deb"),
            // Fedora with Debian's and Arch's managers installed.
            (probe("fedora ", "x86_64", "amd64", "apt-get dnf pacman", on), "sentient-gateway-4.19.1-1.x86_64.rpm"),
            (probe("rocky rhel centos fedora", "aarch64", "", "dnf", on), "sentient-gateway-4.19.1-1.aarch64.rpm"),
            (probe("opensuse-leap suse opensuse", "x86_64", "", "zypper", on), "sentient-gateway-4.19.1-1.x86_64.rpm"),
            (probe("arch ", "x86_64", "", "pacman", on), "sentient-gateway-4.19.1-1-x86_64.pkg.tar.zst"),
            (probe("archarm arch", "armv7l", "", "pacman", on), "sentient-gateway-4.19.1-1-armv7h.pkg.tar.zst"),
            (probe("mylinux ", "x86_64", "", "pacman", on), "sentient-gateway-4.19.1-1-x86_64.pkg.tar.zst"),
        ] {
            assert_eq!(file(&of_probe(&p).unwrap()), want);
        }
    }

    #[test]
    fn why_a_system_takes_none() {
        let on = "systemd=1\n";
        assert_eq!(of_probe(&probe("ubuntu debian", "x86_64", "amd64", "apt-get", "")), Err(NoPackage::Systemd));
        assert_eq!(of_probe(&probe("alpine ", "x86_64", "", "", on)), Err(NoPackage::Distro));
        assert_eq!(of_probe(&probe("debian ", "riscv64", "riscv64", "apt-get", on)), Err(NoPackage::Arch));
        assert_eq!(of_probe(&probe("fedora ", "x86_64", "", "dnf", "systemd=1\nimage=1\n")), Err(NoPackage::Image));
        assert_eq!(of_probe(""), Err(NoPackage::Systemd));
    }

    #[test]
    fn the_word_in_the_status_line_reads_back() {
        for w in ["deb/amd64", "deb/armhf", "rpm/armv7hl", "arch/aarch64", "no/systemd", "no/distro", "no/arch", "no/image"] {
            assert_eq!(to_word(&of_word(w).unwrap()), w);
        }
        assert_eq!(of_word(""), None);
        assert_eq!(of_word("deb/sparc"), None);
        // An older agent: from the first connection.
        assert_eq!(to_word(&of_distro("ubuntu", "x86_64").unwrap()), "deb/amd64");
        assert_eq!(to_word(&of_distro("rocky", "aarch64").unwrap()), "rpm/aarch64");
        assert_eq!(to_word(&of_distro("debian", "riscv64").unwrap()), "no/arch");
        assert_eq!(of_distro("alpine", "x86_64"), None);
    }

    #[test]
    fn a_files_checksum_in_sha256sums() {
        let (a, b) = ("a".repeat(64), "B".repeat(64));
        let sums = format!("{a}  sentient-gateway_4.19.1-1_amd64.deb\n{b} *sentient-gateway-4.19.1-1.x86_64.rpm\n");
        assert_eq!(sum_of(&sums, "sentient-gateway_4.19.1-1_amd64.deb"), Some(a));
        assert_eq!(sum_of(&sums, "sentient-gateway-4.19.1-1.x86_64.rpm"), Some("b".repeat(64)));
        assert_eq!(sum_of(&sums, "sentient-gateway_4.19.1-1_arm64.deb"), None);
        assert_eq!(sum_of("<html>  x\n", "x"), None);
    }
}
