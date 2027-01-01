// Copyright © 2016-2026 The SENTIENT Authors

//! Finding files by name: the one matching and ranking used by the search
//! field and by typing to jump, and the search of a folder's subfolders, on
//! this computer (a walk) and on a server (a search that runs there, so the
//! tree never crosses the network).

use std::collections::VecDeque;
use std::io::Read;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::fs::{Entry, Place};

/// At most this many results from subfolders; the page says when there
/// are more.
pub const MAX: usize = 500;
/// A search stops by itself after this long.
const LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Matching
// ---------------------------------------------------------------------------

/// How well a name fits, best first: where the word was found, then how far
/// in, then the shorter name.
pub type Rank = (u8, usize, usize);

fn separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, '-' | '_' | '.' | '(' | ')' | '[' | ']' | '+' | ',' | '@' | '~')
}

/// A name prepared for matching: lower case without separators, and where
/// its words start.
struct Name {
    chars: Vec<char>,
    starts: Vec<usize>,
}

fn prepare(name: &str) -> Name {
    let (mut chars, mut starts, mut new) = (Vec::new(), Vec::new(), true);
    let mut before: Option<char> = None;
    for c in name.chars() {
        if separator(c) {
            new = true;
            before = None;
            continue;
        }
        // A word also starts at a capital after a small letter, and where
        // letters and digits meet.
        let hump = before.is_some_and(|b| (b.is_lowercase() && c.is_uppercase()) || b.is_ascii_digit() != c.is_ascii_digit());
        if new || hump {
            starts.push(chars.len());
        }
        new = false;
        before = Some(c);
        chars.extend(c.to_lowercase());
    }
    Name { chars, starts }
}

/// The typed text as words (spaces part them), separators inside ignored.
fn words(typed: &str) -> Vec<Vec<char>> {
    typed.split_whitespace().map(|w| prepare(w).chars).filter(|w| !w.is_empty()).collect()
}

/// Typing mistakes allowed in a word of this length.
fn slips(len: usize) -> usize {
    match len {
        0..=3 => 0,
        4..=7 => 1,
        _ => 2,
    }
}

/// The fewest changes (a letter wrong, missing, extra, or two swapped) that
/// make `word` the start of `text`, when at most `max`.
fn near_prefix(word: &[char], text: &[char], max: usize) -> Option<usize> {
    let text = &text[..text.len().min(word.len() + max)];
    let (n, m) = (word.len(), text.len());
    let mut rows: [Vec<usize>; 3] = [vec![0; m + 1], vec![0; m + 1], (0..=m).collect()];
    for i in 1..=n {
        rows.rotate_left(1);
        // After the turn: two rows before, the row before, this one.
        let (a, b) = rows.split_at_mut(1);
        let (prev, cur) = b.split_at_mut(1);
        let (prev2, prev, cur) = (&a[0], &prev[0], &mut cur[0]);
        cur[0] = i;
        for j in 1..=m {
            let same = usize::from(word[i - 1] != text[j - 1]);
            let mut v = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + same);
            if i > 1 && j > 1 && word[i - 1] == text[j - 2] && word[i - 2] == text[j - 1] {
                v = v.min(prev2[j - 2] + 1);
            }
            cur[j] = v;
        }
        if cur.iter().min().is_some_and(|m| *m > max) {
            return None;
        }
    }
    rows[2].iter().min().copied().filter(|d| *d <= max)
}

fn rank_word(word: &[char], name: &Name) -> Option<(u8, usize)> {
    if word.len() <= name.chars.len() {
        if name.chars.starts_with(word) {
            return Some((0, 0));
        }
        let at = |i: usize| name.chars[i..].starts_with(word);
        if let Some(i) = name.starts.iter().copied().find(|i| at(*i)) {
            return Some((1, i));
        }
        if let Some(i) = (0..=name.chars.len() - word.len()).find(|i| at(*i)) {
            return Some((2, i));
        }
    }
    let max = slips(word.len());
    if max == 0 {
        return None;
    }
    // A slip is looked for at the start of words only, with the first
    // letter right or swapped: anywhere it finds everything.
    name.starts
        .iter()
        .filter(|i| name.chars[**i..].iter().take(2).any(|c| *c == word[0]))
        .filter_map(|i| near_prefix(word, &name.chars[*i..], max).map(|d| (2 + d as u8, *i)))
        .min()
}

/// How `name` fits the typed text: every word in it, in any order. None: it
/// does not.
pub struct Query(Vec<Vec<char>>);

impl Query {
    /// A search: words in any order.
    pub fn new(typed: &str) -> Self {
        Query(words(typed))
    }
    /// Typing to jump: the text as one, its spaces part of the name.
    pub fn one(typed: &str) -> Self {
        let w = prepare(typed).chars;
        Query(if w.is_empty() { Vec::new() } else { vec![w] })
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn rank(&self, name: &str) -> Option<Rank> {
        if self.0.is_empty() {
            return None;
        }
        let n = prepare(name);
        let (mut tier, mut at) = (0, 0);
        for w in &self.0 {
            let (t, i) = rank_word(w, &n)?;
            tier = tier.max(t);
            at += i;
        }
        Some((tier, at, n.chars.len()))
    }
    /// Long enough for the subfolders (one Latin letter finds everything).
    pub fn goes_deep(&self) -> bool {
        self.0.iter().map(Vec::len).sum::<usize>() >= 2 || self.0.iter().flatten().any(|c| !c.is_ascii())
    }
}

// ---------------------------------------------------------------------------
// The subfolders
// ---------------------------------------------------------------------------

/// Something found below the folder: its path from there, in the side's own
/// separator, as [`Entry::name`].
#[derive(Debug, Clone)]
pub struct Found {
    pub rank: Rank,
    pub entry: Entry,
}

pub enum News {
    Found(Vec<Found>),
    /// Ended: more than [`MAX`] were there, or why it could not search.
    End { more: bool, error: Option<String> },
}

/// Search below `dir` (not in it: the open folder is filtered by the page)
/// until `stop`; what is found is handed on as it comes. Blocking: a thread
/// of its own.
pub fn below(place: &Place, admin: bool, dir: &str, typed: &str, stop: Arc<AtomicBool>, mut tell: impl FnMut(News) -> bool) {
    let q = Query::new(typed);
    let r = match place {
        Place::Local => Ok(walk(std::path::Path::new(dir), &q, &stop, &mut tell)),
        Place::Remote(i) => remote(i, admin, dir, &q, &stop, &mut tell),
    };
    let (more, error) = match r {
        Ok(more) => (more, None),
        Err(e) => (false, Some(e)),
    };
    if !stop.load(Ordering::Relaxed) {
        tell(News::End { more, error });
    }
}

/// Folders a search does not enter: the kernel's own trees, and other
/// computers' disks.
fn skipped_mounts() -> Vec<std::path::PathBuf> {
    let mut out: Vec<std::path::PathBuf> = ["/proc", "/sys", "/dev", "/run"].map(Into::into).into();
    for l in std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default().lines() {
        // "36 35 98:0 /root /mount opts - type source super"
        let Some((a, b)) = l.split_once(" - ") else { continue };
        let kind = b.split(' ').next().unwrap_or("");
        if network_or_virtual(kind) {
            if let Some(m) = a.split(' ').nth(4) {
                out.push(m.replace("\\040", " ").into());
            }
        }
    }
    out
}

const SKIPPED: [&str; 20] = ["proc", "sysfs", "devtmpfs", "devpts", "cgroup", "cgroup2", "debugfs", "tracefs", "securityfs", "pstore", "bpf", "nfs", "nfs4", "cifs", "smb3", "9p", "ceph", "glusterfs", "autofs", "afs"];

fn network_or_virtual(kind: &str) -> bool {
    SKIPPED.contains(&kind) || kind.starts_with("fuse.")
}

/// Breadth first, so what is near comes first. True: there were more.
fn walk(root: &std::path::Path, q: &Query, stop: &AtomicBool, tell: &mut dyn FnMut(News) -> bool) -> bool {
    let (skip, until) = (skipped_mounts(), std::time::Instant::now() + LIMIT);
    let mut todo: VecDeque<std::path::PathBuf> = [root.to_path_buf()].into();
    let (mut batch, mut told, mut n) = (Vec::new(), std::time::Instant::now(), 0usize);
    while let Some(dir) = todo.pop_front() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            if stop.load(Ordering::Relaxed) {
                return false;
            }
            // The entry's own type: a link is listed, never followed.
            let Ok(kind) = e.file_type() else { continue };
            let path = e.path();
            if kind.is_dir() && !skip.contains(&path) {
                todo.push_back(path.clone());
            }
            if dir == root {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_string();
            let Some(rank) = q.rank(&name) else { continue };
            if n == MAX {
                tell(News::Found(std::mem::take(&mut batch)));
                return true;
            }
            n += 1;
            let m = std::fs::metadata(&path).ok();
            let is_dir = m.as_ref().is_some_and(|m| m.is_dir());
            batch.push(Found {
                rank,
                entry: Entry {
                    name: path.strip_prefix(root).unwrap_or(&path).to_string_lossy().to_string(),
                    dir: is_dir,
                    size: m.as_ref().filter(|_| !is_dir).map(|m| m.len()).unwrap_or(0),
                    mtime: m.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64),
                    owner: String::new(),
                },
            });
        }
        if !batch.is_empty() && told.elapsed() > std::time::Duration::from_millis(80) {
            if !tell(News::Found(std::mem::take(&mut batch))) {
                return false;
            }
            told = std::time::Instant::now();
        }
        if std::time::Instant::now() > until {
            break;
        }
    }
    if !batch.is_empty() {
        tell(News::Found(batch));
    }
    !todo.is_empty()
}

/// One typed word as an extended regular expression over a file's name:
/// separators between its letters do not count, and a word of four letters
/// or more may have one slip (the page ranks what comes back again).
fn pattern(word: &[char]) -> String {
    let esc = |c: char| -> String {
        // Letters and digits only: everything else was a separator, or is
        // quoted by a class of one.
        if c.is_alphanumeric() { c.to_string() } else if c == '^' { "\\^".into() } else if c == '\\' { "\\\\".into() } else { format!("[{c}]") }
    };
    let gap = "[-_. ()+,@~]*";
    let whole = |skip: Option<usize>| {
        let mut out = String::new();
        for (i, c) in word.iter().enumerate() {
            if i > 0 {
                out.push_str(gap);
            }
            if skip == Some(i) {
                // This letter wrong, missing, or with another beside it.
                out.push_str(".{0,2}");
            } else {
                out.push_str(&esc(*c));
            }
        }
        out
    };
    let mut all = vec![whole(None)];
    if word.len() >= 4 && word.len() <= 24 {
        all.extend((1..word.len()).map(|i| whole(Some(i))));
    }
    format!("({})", all.join("|"))
}

fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The search a Linux server runs: find prints every entry two levels down
/// and deeper (not following links, not entering the kernel's trees or
/// network disks), grep keeps the names, head the first [`MAX`] and one
/// more. Each word is a grep of its own (any order). The whole of it ends
/// with the connection: `cat` sees its input close.
fn script(dir: &str, q: &Query) -> String {
    let mut prune: Vec<String> = ["/proc", "/sys", "/dev", "/run"].iter().map(|p| format!("-path {p}")).collect();
    prune.extend(SKIPPED.iter().map(|k| format!("-fstype {k}")));
    prune.push("-fstype fuse.sshfs".into());
    let greps: String = q.0.iter().map(|w| format!(" | grep -zaiE --line-buffered -e {}", quoted(&format!("{}[^/]*$", pattern(w))))).collect();
    format!(
        "export LC_ALL=C.UTF-8; exec 3<&0; (timeout {} find {} -mindepth 1 \\( {} \\) -prune -o -mindepth 2 -printf '%y\\t%Y\\t%s\\t%T@\\t%u\\t%P\\0' 2>/dev/null{} | head -z -n {}; echo; kill 0) & cat <&3 >/dev/null; kill 0",
        LIMIT.as_secs(),
        quoted(dir),
        prune.join(" -o "),
        greps,
        MAX + 1
    )
}

/// The same on a Windows server, in PowerShell: a walk of its own (links
/// and junctions left out), the names kept by the same expressions.
fn windows_script(dir: &str, q: &Query) -> String {
    let dir = crate::remote::windows_path(dir).replace('\'', "''");
    let tests: String = q.0.iter().map(|w| format!(" -and $n -match '{}'", pattern(w).replace('\'', "''"))).collect();
    format!(
        "$OutputEncoding=[Console]::OutputEncoding=New-Object Text.UTF8Encoding $false; $r=(Get-Item -LiteralPath '{dir}').FullName.TrimEnd('\\'); $q=New-Object Collections.Generic.Queue[string]; $q.Enqueue($r); $c=0; $t=[Diagnostics.Stopwatch]::StartNew(); \
         while($q.Count -and $c -le {MAX} -and $t.Elapsed.TotalSeconds -lt {}) {{ $d=$q.Dequeue(); try {{ $l=(New-Object IO.DirectoryInfo $d).GetFileSystemInfos() }} catch {{ continue }}; \
         foreach($e in $l) {{ $n=$e.Name; $k=($e.Attributes -band 16) -ne 0; if($k -and ($e.Attributes -band 1024) -eq 0) {{ $q.Enqueue($e.FullName) }}; if($d -ne $r{tests}) {{ $c++; \
         $y='f'; $s=0; if($k) {{ $y='d' }} else {{ $s=$e.Length }}; $u=[DateTimeOffset]::new($e.LastWriteTimeUtc).ToUnixTimeSeconds(); [Console]::Out.Write(\"$y`t$y`t$s`t$u`t`t\"+$e.FullName.Substring($r.Length+1).Replace('\\','/')+\"`0\"); [Console]::Out.Flush(); if($c -gt {MAX}) {{ break }} }} }} }}",
        LIMIT.as_secs()
    )
}

/// One record of either script.
fn record(r: &str, q: &Query) -> Option<Found> {
    let f: Vec<&str> = r.trim_start_matches(['\n', '\r']).splitn(6, '\t').collect();
    let [kind, target, size, time, owner, path] = f[..] else { return None };
    let rank = q.rank(path.rsplit('/').next()?)?;
    let dir = kind == "d" || target == "d";
    Some(Found { rank, entry: Entry { name: path.to_string(), dir, size: if dir { 0 } else { size.parse().unwrap_or(0) }, mtime: time.split('.').next().and_then(|t| t.parse().ok()), owner: owner.to_string() } })
}

fn remote(inst: &crate::remote::Instance, admin: bool, dir: &str, q: &Query, stop: &Arc<AtomicBool>, tell: &mut dyn FnMut(News) -> bool) -> Result<bool, String> {
    let windows = crate::remote::is_windows(inst);
    let (mut cmd, password) = if windows { (crate::remote::powershell_command(inst, &windows_script(dir, q)), None) } else { crate::remote::shell_command(inst, &script(dir, q), admin) };
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| t!("start ssh: {error}", error = e))?;
    let mut input = child.stdin.take();
    if let (Some(pw), Some(i)) = (password, input.as_mut()) {
        use std::io::Write;
        let _ = writeln!(i, "{pw}");
    }
    let (mut out, mut err) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    let said = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    // A new letter stops it: ssh goes, and with it the search there.
    let child = Arc::new(std::sync::Mutex::new(child));
    let (watch, over) = (child.clone(), Arc::new(AtomicBool::new(false)));
    let (stop2, over2) = (stop.clone(), over.clone());
    let watcher = std::thread::spawn(move || {
        while !over2.load(Ordering::Relaxed) {
            if stop2.load(Ordering::Relaxed) {
                if let Ok(mut c) = watch.lock() {
                    let _ = c.kill();
                }
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
    });
    let (mut rest, mut buf, mut n, mut more) = (Vec::new(), vec![0u8; 16 << 10], 0usize, false);
    while let Ok(k) = out.read(&mut buf) {
        if k == 0 {
            break;
        }
        rest.extend_from_slice(&buf[..k]);
        let mut batch = Vec::new();
        while let Some(i) = rest.iter().position(|b| *b == 0) {
            let one: Vec<u8> = rest.drain(..=i).collect();
            n += 1;
            if n > MAX {
                more = true;
                break;
            }
            batch.extend(record(&String::from_utf8_lossy(&one[..i]), q));
        }
        if !batch.is_empty() && !tell(News::Found(batch)) {
            break;
        }
        if more {
            break;
        }
    }
    drop(input);
    over.store(true, Ordering::Relaxed);
    if let Ok(mut c) = child.lock() {
        let _ = c.kill();
        let _ = c.wait();
    }
    let _ = watcher.join();
    let said = said.join().unwrap_or_default();
    if n == 0 && !stop.load(Ordering::Relaxed) {
        let why = crate::remote::clean_stderr(&said);
        if !why.trim().is_empty() {
            return Err(why.trim().to_string());
        }
    }
    Ok(more)
}

#[cfg(test)]
mod tests {
    use super::{Query, below, record, script};

    fn best<'a>(typed: &str, names: &[&'a str]) -> Vec<&'a str> {
        let q = Query::new(typed);
        let mut v: Vec<_> = names.iter().filter_map(|n| q.rank(n).map(|r| (r, *n))).collect();
        v.sort();
        v.into_iter().map(|(_, n)| n).collect()
    }

    #[test]
    fn prefix_then_word_then_anywhere_then_a_slip() {
        assert_eq!(best("gate", &["investigate.txt", "sentient-gateway.deb", "gateway.log", "gaet.txt"]), ["gateway.log", "sentient-gateway.deb", "investigate.txt", "gaet.txt"]);
        // Words in any order, separators and case ignored.
        assert_eq!(best("gateway sentient", &["Sentient_Gateway-4.24.deb", "gateway.log"]), ["Sentient_Gateway-4.24.deb"]);
        assert_eq!(best("dockercompose", &["docker-compose.yml"]), ["docker-compose.yml"]);
        assert_eq!(best("docker-compose", &["DockerCompose.yml"]), ["DockerCompose.yml"]);
        // Slips: swapped, missing, extra, wrong; none in short words.
        for t in ["gatewya", "gatway", "gatewway", "gatevay"] {
            assert_eq!(best(t, &["gateway.log", "database.log"]), ["gateway.log"], "{t}");
        }
        assert!(best("gta", &["gateway.log"]).is_empty());
        assert!(best("zzz", &["gateway.log"]).is_empty());
    }

    #[test]
    fn other_scripts_and_odd_names() {
        assert_eq!(best("отч", &["годовой отчёт.xlsx", "Отчёт.pdf", "план.txt"]), ["Отчёт.pdf", "годовой отчёт.xlsx"]);
        assert_eq!(best("報告", &["年度報告.pdf", "計画.txt"]), ["年度報告.pdf"]);
        assert!(Query::new("  ").is_empty() && Query::new("---").is_empty());
        assert!(!Query::new("a").goes_deep() && Query::new("ab").goes_deep() && Query::new("報").goes_deep());
        // Typing to jump: a space is part of the name.
        assert!(Query::one("annual rep").rank("Annual report.pdf").is_some_and(|r| r.0 == 0));
    }

    #[test]
    fn a_walk_finds_below_the_folder_and_follows_no_link() {
        let root = std::env::temp_dir().join(format!("spm-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a/b c")).unwrap();
        std::fs::write(root.join("report.txt"), "x").unwrap();
        std::fs::write(root.join("a/b c/Report 2026.txt"), "xyz").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&root, root.join("a/loop")).unwrap();
        let mut got = Vec::new();
        let mut ended = false;
        below(&super::Place::Local, false, root.to_str().unwrap(), "report", Default::default(), |n| {
            match n {
                super::News::Found(f) => got.extend(f.into_iter().map(|f| (f.entry.name, f.entry.size))),
                super::News::End { more, error } => ended = !more && error.is_none(),
            }
            true
        });
        std::fs::remove_dir_all(&root).unwrap();
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(got, [(format!("a{sep}b c{sep}Report 2026.txt"), 3)]);
        assert!(ended);
    }

    /// The server's script, run by the shell here: the same results as the
    /// walk, quotes in the folder's name and the text harmless.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_servers_script_finds_the_same() {
        let root = std::env::temp_dir().join(format!("spm find's {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("x/y")).unwrap();
        for f in ["x/Gateway-4.log", "x/y/gatewya.txt", "x/y/other.txt", "gateway-top.log", "x/y/it's [1].txt"] {
            std::fs::write(root.join(f), "abc").unwrap();
        }
        let run = |typed: &str| {
            let q = Query::new(typed);
            let out = std::process::Command::new("setsid").args(["sh", "-c", &format!("sleep 3 | sh -c {}", super::quoted(&script(root.to_str().unwrap(), &q)))]).output().unwrap();
            let mut v: Vec<String> = String::from_utf8_lossy(&out.stdout).split('\0').filter_map(|r| record(r, &q)).map(|f| f.entry.name).collect();
            v.sort();
            v
        };
        let (gateway, quote) = (run("gateway"), run("it's"));
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(gateway, ["x/Gateway-4.log", "x/y/gatewya.txt"]);
        assert_eq!(quote, ["x/y/it's [1].txt"]);
    }

    /// A real server (SPM_E2E_FIND=<user>@<host>, SPM_E2E_KEY,
    /// SPM_E2E_FIND_DIR: a folder there as SFTP names it, holding
    /// deep/er/gateway-old.txt), Linux or Windows: what is below is found, and
    /// a search that is stopped ends at once.
    #[test]
    #[ignore]
    fn a_servers_subfolders() {
        use crate::remote::{Auth, Instance, Os};
        let at = std::env::var("SPM_E2E_FIND").unwrap();
        let (user, host) = at.split_once('@').unwrap();
        let (keys, fp) = crate::remote::scan(host, 22).unwrap();
        crate::remote::trust(&keys).unwrap();
        let mut inst = Instance { id: "e2e".into(), name: "e2e".into(), color: "#000000".into(), os: Os::Linux, host: host.into(), port: 22, user: user.into(), auth: Auth::Key, key_file: Some(std::env::var("SPM_E2E_KEY").unwrap().into()), key_has_passphrase: false, host_key: Some(fp), detected: None };
        let d = crate::remote::detect(&inst, None).unwrap();
        (inst.os, inst.detected) = (d.os, Some(d));
        let dir = std::env::var("SPM_E2E_FIND_DIR").unwrap();
        let look = |typed: &str, stop: std::sync::Arc<std::sync::atomic::AtomicBool>| {
            let (mut v, mut end, t) = (Vec::new(), None, std::time::Instant::now());
            below(&super::Place::Remote(inst.clone()), false, &dir, typed, stop, |n| {
                match n {
                    super::News::Found(f) => v.extend(f.into_iter().map(|f| f.entry)),
                    super::News::End { more, error } => end = Some((more, error)),
                }
                true
            });
            eprintln!("{typed}: {v:?} {end:?} {:?}", t.elapsed());
            (v, end, t.elapsed())
        };
        for typed in ["gateway", "old gatewya", "GATEWAY-OLD"] {
            let (v, end, _) = look(typed, Default::default());
            assert!(v.iter().any(|e| e.name == "deep/er/gateway-old.txt" && !e.dir && e.size > 0), "{typed}");
            assert_eq!(end, Some((false, None)));
        }
        assert!(look("gateway", std::sync::Arc::new(true.into())).2 < std::time::Duration::from_secs(5));
    }
}
