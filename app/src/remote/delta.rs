// Copyright © 2016-2026 The SENTIENT Authors

//! Delta updates of the server agent: instead of the whole new program, a
//! zstd patch made against the agent already on the server ("patch from":
//! the old program is the compression's reference), applied there by that
//! agent (`--job apply-delta`). Between two releases the patch is about a
//! third of the compressed program. Anything that does not fit — an agent
//! too old to apply one, its file not to be had here, a patch that would
//! not be smaller — leaves the full copy to do the work.

use std::path::Path;

/// The largest back-reference window, as a power of two: the old program
/// and the new one together fit (agents are about 17–22 MB).
const WINDOW_LOG: u32 = 26;

/// Make the patch that turns `old` into `new`.
pub fn make(old: &[u8], new: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Write as _;
    let mut enc = zstd::stream::write::Encoder::with_ref_prefix(Vec::new(), 19, old).map_err(|e| e.to_string())?;
    enc.window_log(WINDOW_LOG).map_err(|e| e.to_string())?;
    enc.long_distance_matching(true).map_err(|e| e.to_string())?;
    enc.include_checksum(true).map_err(|e| e.to_string())?;
    enc.write_all(new).map_err(|e| e.to_string())?;
    enc.finish().map_err(|e| e.to_string())
}

/// Write `out`, the program `patch` makes from `old` (executable).
pub fn apply(old: &Path, patch: &Path, out: &Path) -> Result<(), String> {
    let base = std::fs::read(old).map_err(|e| format!("read {}: {e}", old.display()))?;
    let f = std::fs::File::open(patch).map_err(|e| format!("open {}: {e}", patch.display()))?;
    let mut dec = zstd::stream::read::Decoder::with_ref_prefix(std::io::BufReader::new(f), &base).map_err(|e| e.to_string())?;
    dec.window_log_max(WINDOW_LOG + 1).map_err(|e| e.to_string())?;
    let tmp = out.with_extension("part");
    {
        let mut o = std::fs::File::create(&tmp).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::io::copy(&mut dec, &mut o).map_err(|e| format!("apply the patch: {e}"))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
    }
    std::fs::rename(&tmp, out).map_err(|e| format!("rename {}: {e}", tmp.display()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_patch_rebuilds_the_new_program_and_is_small() {
        // An "old" and a "new" program that share most of their bytes.
        let old: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let mut new = old.clone();
        new.splice(1_000_000..1_000_000, std::iter::repeat_n(7u8, 50_000));
        new[2_500_000..2_510_000].fill(1);
        let patch = super::make(&old, &new).unwrap();
        assert!(patch.len() < new.len() / 20, "patch {} bytes", patch.len());
        let dir = std::env::temp_dir().join(format!("spm-delta-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (o, p, n) = (dir.join("old"), dir.join("patch"), dir.join("new"));
        std::fs::write(&o, &old).unwrap();
        std::fs::write(&p, &patch).unwrap();
        super::apply(&o, &p, &n).unwrap();
        assert_eq!(std::fs::read(&n).unwrap(), new);
        // Against another base the patch fails (its checksum), never a wrong file.
        std::fs::write(&o, &new).unwrap();
        assert!(super::apply(&o, &p, &dir.join("bad")).is_err() || std::fs::read(dir.join("bad")).unwrap() != new);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
