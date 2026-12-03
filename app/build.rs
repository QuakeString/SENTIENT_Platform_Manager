// Copyright © 2016-2026 The SENTIENT Authors

//! Windows resources: the icon and version information (Explorer's Details
//! tab shows it, and comparing FileVersion with Cargo.toml is how a stale
//! build is caught). No manifest: GPUI always embeds its own (asInvoker,
//! per-monitor DPI), so elevation is done at startup instead (src/elevate.rs).

fn main() {
    embed_agents();
    pack_locales();
    build_commit();
    build_date();
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/spm-app.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    // Icon 1 is the Setup icon: Explorer shows it for the downloaded file,
    // and the window takes it at first. Icon 2 is the Platform Manager's:
    // its window switches to it (crate::win_icon) and its shortcuts use it.
    res.set_icon("assets/icon.ico")
        .set_icon_with_id("assets/spm-app.ico", "2")
        .set("ProductName", "SENTIENT Platform Manager")
        .set("FileDescription", "SENTIENT Setup and Platform Manager")
        .set("CompanyName", "INVENIA SYSTEMS")
        .set("LegalCopyright", "Copyright © 2016-2026 The SENTIENT Authors");
    res.compile().expect("compile the Windows resources");
}

/// The server agents this build carries (crate::remote): SPM_LINUX_AGENT
/// (x86_64), SPM_LINUX_AARCH64_AGENT and SPM_WINDOWS_AGENT name the built
/// agent files (`--no-default-features`; the Linux ones static, musl). A
/// build without one downloads the agent published with its version
/// instead, which only a published release has.
fn embed_agents() {
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("agents.rs");
    let mut code = String::new();
    for (var, name) in [("SPM_LINUX_AGENT", "LINUX"), ("SPM_LINUX_AARCH64_AGENT", "LINUX_AARCH64"), ("SPM_WINDOWS_AGENT", "WINDOWS")] {
        println!("cargo:rerun-if-env-changed={var}");
        match std::env::var(var).ok().filter(|p| std::path::Path::new(p).is_file()) {
            Some(path) => {
                println!("cargo:rerun-if-changed={path}");
                let path = std::fs::canonicalize(&path).unwrap();
                // A `static`, never a `const`: a const is copied into every
                // codegen unit that uses it, and the shipped rc6 build 3
                // carried each agent twice (91 of its 163 MB).
                code.push_str(&format!("pub static {name}: Option<&[u8]> = Some(include_bytes!({:?}));\n", path.display().to_string()));
            }
            None => code.push_str(&format!("pub static {name}: Option<&[u8]> = None;\n")),
        }
    }
    std::fs::write(out, code).unwrap();
}

/// The commit this build is from (SPM_BUILD_COMMIT): shown beside the
/// version so two builds of one version are never confused. SPM_COMMIT
/// overrides it (package builds from an exported tree have no .git).
fn build_commit() {
    println!("cargo:rerun-if-env-changed=SPM_COMMIT");
    println!("cargo:rerun-if-changed=../.git/HEAD");
    // Every commit appends to the HEAD log: a new commit rebuilds the text.
    println!("cargo:rerun-if-changed=../.git/logs/HEAD");
    let commit = std::env::var("SPM_COMMIT").ok().filter(|c| !c.is_empty()).or_else(|| {
        std::process::Command::new("git")
            .args(["rev-parse", "--short=7", "HEAD"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    });
    println!("cargo:rustc-env=SPM_BUILD_COMMIT={}", commit.unwrap_or_else(|| "unknown".into()));
}

/// The day this build was made (SPM_BUILD_DATE, UTC, YYYY-MM-DD), for
/// About and the support file. SPM_BUILD_DATE overrides it, else
/// SOURCE_DATE_EPOCH (reproducible builds), else today. "unknown" when the
/// clock cannot be read. It is set when this script runs, which is on a new
/// commit (see build_commit) or a clean build.
fn build_date() {
    println!("cargo:rerun-if-env-changed=SPM_BUILD_DATE");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    let date = std::env::var("SPM_BUILD_DATE").ok().filter(|d| !d.is_empty()).or_else(|| {
        let secs = match std::env::var("SOURCE_DATE_EPOCH").ok().and_then(|s| s.trim().parse::<u64>().ok()) {
            Some(s) => s,
            None => std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs(),
        };
        Some(civil_date(secs / 86_400))
    });
    println!("cargo:rustc-env=SPM_BUILD_DATE={}", date.unwrap_or_else(|| "unknown".into()));
}

/// Days since 1970-01-01 as YYYY-MM-DD (Howard Hinnant's civil_from_days).
fn civil_date(days: u64) -> String {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The translations (locales/locale.constant-<code>.json, crate::i18n),
/// each compressed into the program; English is the code's own text.
fn pack_locales() {
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed=locales");
    let mut found: Vec<(String, std::path::PathBuf)> = std::fs::read_dir("locales")
        .map(|d| d.flatten().map(|e| e.path()).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?.to_string();
            let code = name.strip_prefix("locale.constant-")?.strip_suffix(".json")?.to_string();
            Some((code, p))
        })
        .collect();
    found.sort();
    let mut code = String::from("/// The translations in this build: locale code and zstd-compressed JSON.\npub static PACKED: &[(&str, &[u8])] = &[\n");
    // The server agent (built without the window, `--no-default-features`)
    // shows no text of its own: it carries no translations (5.5 MB less to
    // copy to every server).
    let gui = std::env::var_os("CARGO_FEATURE_GUI").is_some();
    for (lang, path) in found.into_iter().filter(|_| gui) {
        println!("cargo:rerun-if-changed={}", path.display());
        let json = std::fs::read(&path).unwrap();
        // Only the texts: the file's layout is for people.
        let texts: std::collections::BTreeMap<String, String> = serde_json::from_slice(&json).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let compact = serde_json::to_vec(&texts).unwrap();
        let packed = zstd::stream::encode_all(&compact[..], 19).unwrap();
        let dest = out_dir.join(format!("locale-{lang}.json.zst"));
        std::fs::write(&dest, packed).unwrap();
        code.push_str(&format!("    ({lang:?}, include_bytes!({:?})),\n", dest.display().to_string()));
    }
    code.push_str("];\n");
    std::fs::write(out_dir.join("locales.rs"), code).unwrap();
}
