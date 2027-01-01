// Copyright © 2016-2026 The SENTIENT Authors

//! Cancel for the long jobs.
//!
//! Every job the window starts runs with a [`Token`] of its own ([`scope`]),
//! so one job's Cancel never stops another that runs beside it. An update
//! can be cancelled while nothing has been changed: its token is open until
//! the step that stops or replaces something, which asks [`close`] first.
//! Closing and asking "was it cancelled?" are one atomic step: a click
//! before it stops the job there, a later one does nothing.
//!
//! Without a token (Setup's steps, a data move) the flag is the process's:
//! `request()` sets it and stops the registered child, so a blocking
//! `wait()` returns promptly. Quick helper commands don't register.
//!
//! A job in another process (root's helper, a server's agent) is told with a
//! file ([`FILE_ARG`]): it looks for it while it is open, and says on its
//! output when it no longer is ([`MARK`]).

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

static CANCELLED: AtomicBool = AtomicBool::new(false);
static CHILD_PID: AtomicU32 = AtomicU32::new(0);

/// What a cancelled update answers.
pub const MESSAGE: &str = "Cancelled. Nothing was changed.";

/// `--cancel-file=<path>`: the file whose existence cancels the job. One
/// word, so a job that does not know it never takes the path for its own.
pub const FILE_ARG: &str = "--cancel-file=";

/// A log line of a job started with [`FILE_ARG`]: it can no longer be
/// cancelled.
pub const MARK: &str = "@@CANCEL closed";

const CLOSED: u8 = 0;
const OPEN: u8 = 1;
const REQUESTED: u8 = 2;

/// One job's Cancel.
#[derive(Default)]
pub struct Token {
    state: AtomicU8,
    pid: AtomicU32,
    /// Also cancelled when this file is there.
    file: Option<PathBuf>,
    /// Passes a cancel on to a job elsewhere; false: it did not get there.
    on_request: Mutex<Option<Box<dyn Fn() -> bool + Send>>>,
    /// Why it cannot be cancelled, when the reason is not the usual one.
    why: Mutex<Option<String>>,
    /// Told once when it can no longer be cancelled.
    on_close: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Token {
    /// A job that can be cancelled from now on.
    pub fn open() -> Arc<Token> {
        Arc::new(Token { state: AtomicU8::new(OPEN), ..Token::default() })
    }

    /// A job that cannot.
    pub fn closed() -> Arc<Token> {
        Arc::new(Token::default())
    }

    /// For a job started with [`FILE_ARG`]: cancelled by `file`.
    pub fn with_file(file: PathBuf, on_close: impl FnOnce() + Send + 'static) -> Arc<Token> {
        Arc::new(Token { state: AtomicU8::new(OPEN), file: Some(file), on_close: Mutex::new(Some(Box::new(on_close))), ..Token::default() })
    }

    pub fn is_open(&self) -> bool {
        self.state.load(Ordering::SeqCst) == OPEN
    }

    /// Cancelled, and in time.
    pub fn is_cancelled(&self) -> bool {
        if self.is_open() && self.file.as_ref().is_some_and(|f| f.exists()) {
            self.request();
        }
        self.state.load(Ordering::SeqCst) == REQUESTED
    }

    /// Cancel, while it still can be: false when it was too late, or when
    /// the job elsewhere could not be told (it can be asked for again).
    pub fn request(&self) -> bool {
        if self.state.compare_exchange(OPEN, REQUESTED, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return self.state.load(Ordering::SeqCst) == REQUESTED;
        }
        if !self.pass_on() {
            return false;
        }
        let pid = self.pid.load(Ordering::SeqCst);
        if pid != 0 {
            kill_tree(pid);
        }
        true
    }

    fn pass_on(&self) -> bool {
        let told = self.on_request.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_none_or(|tell| tell());
        if !told {
            let _ = self.state.compare_exchange(REQUESTED, OPEN, Ordering::SeqCst, Ordering::SeqCst);
        }
        told
    }

    /// The point of no return: from here the job cannot be cancelled. Err
    /// when it was cancelled before.
    pub fn close(&self) -> Result<(), String> {
        if self.is_cancelled() {
            return Err(MESSAGE.into());
        }
        match self.state.compare_exchange(OPEN, CLOSED, Ordering::SeqCst, Ordering::SeqCst) {
            Err(REQUESTED) => return Err(MESSAGE.into()),
            Err(_) => return Ok(()),
            Ok(_) => {}
        }
        let tell = self.on_close.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(tell) = tell {
            tell();
        }
        Ok(())
    }

    /// The job elsewhere says it is past that point, whatever was asked here.
    pub fn too_late(&self) {
        self.state.store(CLOSED, Ordering::SeqCst);
    }

    /// Close it with a reason of its own. Err when it was cancelled before.
    pub fn close_because(&self, why: impl Into<String>) -> Result<(), String> {
        *self.why.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.into());
        self.close()
    }

    pub fn why(&self) -> Option<String> {
        self.why.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// `tell` runs when it is cancelled: now, when it already was.
    pub fn when_requested(&self, tell: impl Fn() -> bool + Send + 'static) {
        *self.on_request.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(tell));
        if self.state.load(Ordering::SeqCst) == REQUESTED {
            self.pass_on();
        }
    }

    fn child(&self, pid: u32) {
        self.pid.store(pid, Ordering::SeqCst);
        // Cancelled just before the child started.
        if pid != 0 && self.state.load(Ordering::SeqCst) == REQUESTED {
            kill_tree(pid);
        }
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<Token>>> = const { RefCell::new(None) };
}

/// The token of the job this thread works for.
pub fn current() -> Option<Arc<Token>> {
    CURRENT.with(|c| c.borrow().clone())
}

/// Run `f` as the job of `token`. A thread the job starts has no token
/// unless it is given one the same way.
pub fn scope<T>(token: &Arc<Token>, f: impl FnOnce() -> T) -> T {
    struct Back(Option<Arc<Token>>);
    impl Drop for Back {
        fn drop(&mut self) {
            CURRENT.with(|c| *c.borrow_mut() = self.0.take());
        }
    }
    let _back = Back(CURRENT.with(|c| c.borrow_mut().replace(token.clone())));
    f()
}

/// The point of no return of this thread's job ([`Token::close`]).
pub fn close() -> Result<(), String> {
    current().map_or(Ok(()), |t| t.close())
}

/// [`is_cancelled`] as an error.
pub fn check() -> Result<(), String> {
    if is_cancelled() { Err(MESSAGE.into()) } else { Ok(()) }
}

/// How soon a cancel is noticed while the network says nothing.
const TICK: std::time::Duration = std::time::Duration::from_millis(100);

/// `f`'s answer, or [`MESSAGE`] as soon as the job is cancelled: for a
/// request that may take long to be answered, and changes nothing. It runs
/// on a thread of its own, which is left to end by itself.
pub fn wait<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    if current().is_none() {
        return f();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    loop {
        check()?;
        match rx.recv_timeout(TICK) {
            Ok(r) => return r,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => return Err("the request ended unexpectedly".into()),
        }
    }
}

/// A download that stops as soon as the job is cancelled, also while no
/// data comes. What was read ahead is at most a few parts.
pub struct Reader {
    parts: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    part: Vec<u8>,
    at: usize,
    ended: bool,
}

impl Reader {
    pub fn new(mut from: impl std::io::Read + Send + 'static) -> Reader {
        let (tx, parts) = std::sync::mpsc::sync_channel(4);
        std::thread::spawn(move || loop {
            let mut part = vec![0u8; 1 << 18];
            let r = from.read(&mut part).map(|n| {
                part.truncate(n);
                part
            });
            let last = r.as_ref().map_or(true, |p| p.is_empty());
            // The job ended (cancelled): nobody reads any more.
            if tx.send(r).is_err() || last {
                break;
            }
        });
        Reader { parts, part: Vec::new(), at: 0, ended: false }
    }
}

impl std::io::Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.at == self.part.len() && !self.ended {
            if is_cancelled() {
                return Err(std::io::Error::other(MESSAGE));
            }
            match self.parts.recv_timeout(TICK) {
                Ok(Ok(p)) => {
                    self.ended = p.is_empty();
                    (self.part, self.at) = (p, 0);
                }
                Ok(Err(e)) => {
                    self.ended = true;
                    return Err(e);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return Err(std::io::Error::other("the download ended unexpectedly")),
            }
        }
        let n = buf.len().min(self.part.len() - self.at);
        buf[..n].copy_from_slice(&self.part[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// `std::io::copy` that stops when the job is cancelled.
pub fn copy(from: &mut dyn std::io::Read, to: &mut dyn std::io::Write) -> std::io::Result<u64> {
    let (mut buf, mut done) = (vec![0u8; 1 << 16], 0u64);
    loop {
        if is_cancelled() {
            return Err(std::io::Error::other(MESSAGE));
        }
        let n = from.read(&mut buf)?;
        if n == 0 {
            return Ok(done);
        }
        to.write_all(&buf[..n])?;
        done += n as u64;
    }
}

/// `sink` for a job elsewhere that was started with [`FILE_ARG`]: its
/// [`MARK`] closes this thread's token and is not shown.
pub fn watch(sink: &crate::progress::ProgressFn) -> crate::progress::ProgressFn {
    let (sink, token) = (sink.clone(), current());
    Arc::new(move |p| match &p {
        crate::progress::Progress::Log { line } if line == MARK => {
            if let Some(t) = &token {
                t.too_late();
            }
        }
        _ => sink(p),
    })
}

/// `path` of a [`FILE_ARG`] argument.
pub fn file_arg(arg: &str) -> Option<PathBuf> {
    arg.strip_prefix(FILE_ARG).filter(|p| !p.is_empty()).map(PathBuf::from)
}

/// Clear the process's flag at the start of a step (a previous run may have
/// set it).
pub fn reset() {
    CANCELLED.store(false, Ordering::SeqCst);
    CHILD_PID.store(0, Ordering::SeqCst);
}

/// Has the user asked to cancel this job (without a token: the process's
/// current step)?
pub fn is_cancelled() -> bool {
    match current() {
        Some(t) => t.is_cancelled(),
        None => CANCELLED.load(Ordering::SeqCst),
    }
}

/// Register the child currently doing the long work, so a cancel can kill it.
pub fn register_pid(pid: u32) {
    match current() {
        Some(t) => t.child(pid),
        None => CHILD_PID.store(pid, Ordering::SeqCst),
    }
}

/// The registered child has exited normally — stop tracking it.
pub fn clear_pid() {
    register_pid(0);
}

/// Cancel the process's current step: set the flag and kill the tracked
/// child process tree.
pub fn request() {
    CANCELLED.store(true, Ordering::SeqCst);
    let pid = CHILD_PID.load(Ordering::SeqCst);
    if pid != 0 {
        kill_tree(pid);
    }
}

#[cfg(windows)]
fn kill_tree(pid: u32) {
    use std::os::windows::process::CommandExt;
    // /T kills the whole tree (wsl.exe + its children), /F forces it.
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output();
}

/// The process and everything it started (`bash -c "docker pull …"`: bash
/// alone would leave the pull running).
#[cfg(not(windows))]
fn kill_tree(pid: u32) {
    let mut parents = Vec::new();
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(p) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        // "pid (name) state ppid …": the name may hold spaces and brackets.
        let parent = std::fs::read_to_string(e.path().join("stat")).ok().and_then(|s| s.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse::<u32>().ok());
        if let Some(parent) = parent {
            parents.push((p, parent));
        }
    }
    let mut tree = vec![pid];
    let mut i = 0;
    while i < tree.len() {
        let of = tree[i];
        tree.extend(parents.iter().filter(|(p, parent)| *parent == of && !tree.contains(p)).map(|(p, _)| *p).collect::<Vec<_>>());
        i += 1;
    }
    // The shell's own kill: a small system may have no /bin/kill.
    let send = |signal: &str| std::process::Command::new("sh").args(["-c", &format!("kill {signal} {}", tree.iter().map(u32::to_string).collect::<Vec<_>>().join(" "))]).output();
    let _ = send("-TERM");
    // `docker pull` takes a TERM and goes on until the image is there: a
    // moment to end properly, then it is ended. (Still its own process: the
    // waiting parent has not reaped it, or it is gone and the kill fails.)
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if !tree.iter().any(|p| std::fs::read_to_string(format!("/proc/{p}/stat")).is_ok_and(|s| !s.rsplit_once(')').is_some_and(|(_, r)| r.trim_start().starts_with('Z')))) {
            return;
        }
    }
    let _ = send("-KILL");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_counts_until_the_point_of_no_return() {
        let t = Token::open();
        assert!(t.request() && t.is_cancelled());
        assert_eq!(t.close(), Err(MESSAGE.to_string()));
        // Closed first: a later click does nothing.
        let t = Token::open();
        t.close().unwrap();
        assert!(!t.request() && !t.is_cancelled() && !t.is_open());
        t.close().unwrap();
        // Never offered.
        assert!(!Token::closed().request());
    }

    /// Many clicks against many closes: always exactly one of them wins.
    #[test]
    fn click_and_close_never_both_win() {
        for _ in 0..2000 {
            let t = Token::open();
            let t2 = t.clone();
            let click = std::thread::spawn(move || t2.request());
            let closed = t.close().is_ok();
            assert_ne!(click.join().unwrap(), closed);
        }
    }

    #[test]
    fn one_jobs_cancel_leaves_the_other_alone() {
        let (a, b) = (Token::open(), Token::open());
        a.request();
        scope(&a, || {
            assert!(is_cancelled() && close().is_err());
            scope(&b, || assert!(!is_cancelled() && close().is_ok()));
            assert!(is_cancelled());
        });
        assert!(current().is_none() && !is_cancelled());
    }

    #[test]
    fn a_file_cancels_a_job_elsewhere_and_closing_is_told_once() {
        let f = std::env::temp_dir().join(format!("spm-cancel-test-{}", std::process::id()));
        let _ = std::fs::remove_file(&f);
        let told = Arc::new(AtomicU32::new(0));
        let make = || {
            let n = told.clone();
            Token::with_file(f.clone(), move || {
                n.fetch_add(1, Ordering::SeqCst);
            })
        };
        let t = make();
        assert!(!t.is_cancelled());
        t.close().unwrap();
        t.close().unwrap();
        assert_eq!(told.load(Ordering::SeqCst), 1);
        std::fs::write(&f, "").unwrap();
        assert!(!t.is_cancelled());
        let t = make();
        assert!(t.close().is_err());
        assert_eq!(told.load(Ordering::SeqCst), 1);
        std::fs::remove_file(&f).unwrap();
        assert_eq!(file_arg("--cancel-file=/run/x y"), Some(PathBuf::from("/run/x y")));
        assert_eq!(file_arg("update"), None);
    }

    #[test]
    fn a_silent_network_does_not_hold_a_cancel_up() {
        use std::io::Read as _;
        struct Silent(u8);
        impl std::io::Read for Silent {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.0 == 0 {
                    std::thread::sleep(std::time::Duration::from_secs(20));
                    return Ok(0);
                }
                self.0 -= 1;
                buf[..3].copy_from_slice(b"abc");
                Ok(3)
            }
        }
        let t = Token::open();
        let t2 = t.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            t2.request();
        });
        let began = std::time::Instant::now();
        scope(&t, || {
            let mut got = Vec::new();
            assert!(Reader::new(Silent(2)).read_to_end(&mut got).is_err());
            assert_eq!(got, b"abcabc");
            assert_eq!(wait(|| Ok(1)), Err(MESSAGE.to_string()));
        });
        assert!(began.elapsed() < std::time::Duration::from_secs(5));
        // Nothing lost or added when it is not cancelled.
        let data: Vec<u8> = (0..1_000_003u32).map(|i| (i % 251) as u8).collect();
        let mut got = Vec::new();
        scope(&Token::open(), || Reader::new(std::io::Cursor::new(data.clone())).read_to_end(&mut got).unwrap());
        assert!(got == data);
        assert_eq!(scope(&Token::open(), || wait(|| Ok(7))), Ok(7));
    }

    #[test]
    fn a_request_is_passed_on_also_when_it_came_first() {
        let n = Arc::new(AtomicU32::new(0));
        let add = |n: &Arc<AtomicU32>| {
            let n = n.clone();
            move || n.fetch_add(1, Ordering::SeqCst) < 10
        };
        let t = Token::open();
        t.when_requested(add(&n));
        t.request();
        t.request();
        t.when_requested(add(&n));
        assert_eq!(n.load(Ordering::SeqCst), 2);
        // The other side went on: what was asked here no longer counts.
        t.too_late();
        assert!(!t.is_cancelled());
        // It did not get there: it can be asked for again.
        let t = Token::open();
        t.when_requested(|| false);
        assert!(!t.request() && t.is_open());
        t.when_requested(|| true);
        assert!(t.request() && t.is_cancelled());
    }

    #[cfg(unix)]
    #[test]
    fn a_cancel_stops_the_child_and_what_it_started() {
        let t = Token::open();
        let t2 = t.clone();
        let began = std::time::Instant::now();
        let stop = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            t2.request();
        });
        let sink: crate::progress::ProgressFn = Arc::new(|_| {});
        let r = scope(&t, || crate::exec::stream(&sink, "bash", &["-c", "sleep 31.7; true"]));
        stop.join().unwrap();
        assert_eq!(r, Err("Cancelled.".into()));
        assert!(began.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(200));
        let left = std::process::Command::new("pgrep").args(["-f", "^sleep 31.7"]).output().unwrap();
        assert!(left.stdout.is_empty(), "the child's own child is stopped too");
    }
}
