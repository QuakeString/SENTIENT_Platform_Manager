// Copyright © 2016-2026 The SENTIENT Authors

//! The UI's rules that the source itself shows (tests only): what the
//! layout test cannot see in a render.

use std::path::{Path, PathBuf};

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            sources(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") && !p.ends_with("ui_rules.rs") {
            out.push(p);
        }
    }
}

/// (file, line number, line) of every source line `bad` picks.
fn find(bad: impl Fn(&str, &str) -> bool) -> Vec<String> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    let mut out = Vec::new();
    for f in files {
        let name = f.strip_prefix(&src).unwrap().display().to_string().replace('\\', "/");
        for (i, l) in std::fs::read_to_string(&f).unwrap().lines().enumerate() {
            if !l.trim_start().starts_with("//") && bad(&name, l) {
                out.push(format!("{name}:{}: {}", i + 1, l.trim()));
            }
        }
    }
    out
}

/// Yes/no is a switch; a tick box picks several from a list, or accepts.
#[test]
fn a_tick_box_only_picks_from_a_list_or_accepts() {
    let allowed = ["\"understood\"", "gw-dev-", "cat-", "-box", "\"accept\"", "md-what-"];
    assert_eq!(find(|_, l| l.contains("Checkbox::new(") && !allowed.iter().any(|a| l.contains(a))), Vec::<String>::new());
}

/// A dialog's confirm in red is modal::danger_confirm / danger_button.
#[test]
fn one_solid_red_button() {
    assert_eq!(find(|f, l| l.contains("solid_button(") && f != "ui.rs" && f != "modal.rs"), Vec::<String>::new());
}

/// Words that say the same one way.
#[test]
fn one_word_for_each_thing() {
    for gone in ["Retry", "Take it over", "Manage it here", "Customize", "Not connected to SENTIENT", "Remove the Gateway"] {
        assert_eq!(find(|_, l| l.contains(&format!("t!(\"{gone}\""))), Vec::<String>::new(), "{gone}");
    }
}

/// A dialog's title names what it does; it is not a question.
#[test]
fn a_dialog_title_is_not_a_question() {
    assert_eq!(find(|_, l| (l.contains(".title(t!(\"") || l.contains("title: t!(\"")) && l.split("t!(\"").nth(1).and_then(|t| t.split('"').next()).is_some_and(|t| t.ends_with('?'))), Vec::<String>::new());
}
