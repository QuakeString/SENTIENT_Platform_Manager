// Copyright © 2016-2026 The SENTIENT Authors

//! Makes and applies delta updates (sentient_installer_core::delta).
//!
//!   sidelta payload <from> <old.tar> <new.tar> <out>
//!       a SENTIENT payload; the installed files are named as in the tar
//!   sidelta file <from> <old program> <new file> <out>
//!       a program; its installed copy is named "program"
//!   sidelta package <from> <old program> <new program> <new package> <out>
//!       an uncompressed Linux package holding <new program>; the installed
//!       program is named "program"
//!   sidelta apply <delta> <installed folder or program> <out>
//!       check one: its SHA-256 must be the delta's
//!
//! The publish scripts check every delta with `apply` before it goes out.

use sentient_installer_core::delta::{self, Part};
use std::path::{Path, PathBuf};

/// The payload's folders that are on every computer it is installed on.
const INSTALLED: [&str; 5] = ["bin/", "ui/", "data/", "fonts/", "services/"];

/// Whether the payload's file `name` is surely on those computers. Not the
/// fonts on Windows: the first releases had none, and a Platform Manager
/// before 0.9.36 left them out of an update.
fn installed(name: &str, windows: bool) -> bool {
    INSTALLED.iter().any(|d| name.starts_with(d)) && !(windows && name.starts_with("fonts/"))
}

fn read(p: &str) -> Result<Vec<u8>, String> {
    std::fs::read(p).map_err(|e| format!("{p}: {e}"))
}

fn write(out: &str, d: &[u8]) -> Result<(), String> {
    std::fs::write(out, d).map_err(|e| format!("{out}: {e}"))?;
    println!("{out}: {} bytes", d.len());
    Ok(())
}

fn find(all: &[u8], part: &[u8]) -> Option<usize> {
    let head = &part[..part.len().min(4096)];
    let mut at = 0;
    while let Some(i) = all[at..].iter().position(|b| *b == head[0]) {
        at += i;
        if all[at..].starts_with(head) && all[at..].starts_with(part) {
            return Some(at);
        }
        at += 1;
    }
    None
}

fn run(args: &[&str]) -> Result<(), String> {
    match args {
        ["payload", from, old, new, out] => {
            let (old, new) = (read(old)?, read(new)?);
            let parts = delta::tar_parts(&old, 0)?;
            let windows = parts.iter().any(|p| p.name == "bin/sentient-server.exe");
            let base: Vec<(String, &[u8])> = parts
                .into_iter()
                .filter(|p| installed(&p.name, windows))
                .map(|p| (p.name, &old[p.offset..p.offset + p.len]))
                .collect();
            write(out, &delta::make(from, &base, &new, &delta::tar_parts(&new, 0)?)?)
        }
        ["file", from, old, new, out] => {
            let (old, new) = (read(old)?, read(new)?);
            let part = Part { name: "program".into(), offset: 0, len: new.len() };
            write(out, &delta::make(from, &[("program".into(), &old[..])], &new, &[part])?)
        }
        ["package", from, old, program, package, out] => {
            let (old, program, package) = (read(old)?, read(program)?, read(package)?);
            let offset = find(&package, &program).ok_or("the package does not hold the program uncompressed")?;
            let part = Part { name: "program".into(), offset, len: program.len() };
            write(out, &delta::make(from, &[("program".into(), &old[..])], &package, &[part])?)
        }
        ["apply", d, installed, out] => {
            let at = PathBuf::from(installed);
            let find = |n: &str| if at.is_dir() { at.join(n) } else { at.clone() };
            delta::apply(Path::new(d), &find, Path::new(out), None)?;
            println!("{out}: {}", delta::header(Path::new(d))?.sha256);
            Ok(())
        }
        _ => Err("usage: sidelta payload|file|package|apply … (see src/bin/sidelta.rs)".into()),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
        eprintln!("sidelta: {e}");
        std::process::exit(1);
    }
}
