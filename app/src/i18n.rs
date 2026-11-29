// Copyright © 2016-2026 The SENTIENT Authors

//! The Platform Manager's languages.
//!
//! Every text a person reads is written in English in the code, through
//! [`t!`](crate::t): `t!("Back up now")`, or with named values,
//! `t!("Updating to {version}", version = v)`. The English is the source; a
//! translation is found by a hash of it ([`key`]), so changing an English
//! text makes it untranslated again (it shows in English until it is
//! translated anew) instead of showing a stale translation.
//!
//! The translations are `app/locales/locale.constant-<code>.json`, the same
//! codes and file shape as SENTIENT's UI (`{"<key>": "text"}`);
//! `locale.constant-en_US.json` is written from the code by
//! `scripts/i18n.py extract` and lists every text to translate. build.rs
//! packs the other languages into the program, compressed; one is unpacked
//! when it is chosen. A text a language does not have yet shows in English.
//!
//! Logs, commands, file names and identifiers stay English: only what the
//! person reads in the window is translated.

use std::collections::HashMap;
use std::sync::RwLock;

include!(concat!(env!("OUT_DIR"), "/locales.rs"));

/// The key of an English text: FNV-1a (64 bits) of its UTF-8 bytes, as
/// `scripts/i18n.py` computes it. A `const fn`, so `t!` hashes at compile
/// time.
pub const fn key(s: &str) -> u64 {
    let b = s.as_bytes();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < b.len() {
        h ^= b[i] as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        i += 1;
    }
    h
}

/// A language's texts by key. Kept for the rest of the run (a language is
/// unpacked at most once), so a text can be handed out as `&'static str`.
type Catalog = HashMap<u64, &'static str>;

static CURRENT: RwLock<Option<(&'static str, &'static Catalog)>> = RwLock::new(None);
static LOADED: RwLock<Vec<(&'static str, &'static Catalog)>> = RwLock::new(Vec::new());

/// The text for `english` (whose key is `k`) in the current language;
/// English when there is no translation.
pub fn tr(k: u64, english: &'static str) -> &'static str {
    let current = CURRENT.read().ok().and_then(|c| *c);
    match current {
        Some((_, catalog)) => catalog.get(&k).copied().unwrap_or(english),
        None => english,
    }
}

/// A fixed English text that is not a literal here (a core crate's
/// label), in the current language when it is listed for translation
/// (crate::core_texts); else as it is.
pub fn tr_dyn(english: &str) -> &str {
    let current = CURRENT.read().ok().and_then(|c| *c);
    match current {
        Some((_, catalog)) => catalog.get(&key(english)).copied().unwrap_or(english),
        None => english,
    }
}

/// `text` with each `{name}` replaced by its value.
pub fn fill(text: &str, values: &[(&str, &dyn std::fmt::Display)]) -> String {
    let mut out = text.to_string();
    for (name, value) in values {
        let token = format!("{{{name}}}");
        if out.contains(&token) {
            out = out.replace(&token, &value.to_string());
        }
    }
    out
}

/// The language a translated text is in now: a code from [`LANGUAGES`].
pub fn current() -> &'static str {
    CURRENT.read().ok().and_then(|c| c.map(|(code, _)| code)).unwrap_or("en_US")
}

/// Show the Platform Manager in `choice`: a code from [`LANGUAGES`], or
/// [`SYSTEM`] for the desktop's language. An unknown code, or a language
/// with no translations in this build, is English.
pub fn set(choice: &str) {
    let code = if choice == SYSTEM { system_language() } else { known(choice) };
    let catalog = code.and_then(catalog);
    if let Ok(mut c) = CURRENT.write() {
        *c = catalog;
    }
}

/// [`set`] to the saved choice (About's Language: appearance.json beside
/// the other preferences); the desktop's language when none is saved.
pub fn set_saved() {
    let saved = std::fs::read_to_string(crate::updates::prefs_dir().join("appearance.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("language").and_then(|l| l.as_str()).map(str::to_string));
    set(saved.as_deref().unwrap_or(SYSTEM));
}

fn known(code: &str) -> Option<&'static str> {
    LANGUAGES.iter().map(|(c, _)| *c).find(|c| *c == code)
}

fn catalog(code: &'static str) -> Option<(&'static str, &'static Catalog)> {
    if code == "en_US" {
        return None;
    }
    if let Some(c) = LOADED.read().ok().and_then(|l| l.iter().find(|(c, _)| *c == code).copied()) {
        return Some(c);
    }
    unpack(code)
}

fn unpack(code: &'static str) -> Option<(&'static str, &'static Catalog)> {
    let packed = PACKED.iter().find(|(c, _)| *c == code)?.1;
    let json = zstd::stream::decode_all(packed).ok()?;
    let texts: HashMap<String, String> = serde_json::from_slice(&json).ok()?;
    let mut catalog = Catalog::with_capacity(texts.len());
    for (k, v) in texts {
        if let Ok(k) = u64::from_str_radix(&k, 16) {
            if !v.is_empty() {
                catalog.insert(k, &*Box::leak(v.into_boxed_str()));
            }
        }
    }
    let catalog: &'static Catalog = Box::leak(Box::new(catalog));
    if let Ok(mut l) = LOADED.write() {
        l.push((code, catalog));
    }
    Some((code, catalog))
}

/// The saved choice that follows the desktop's language.
pub const SYSTEM: &str = "system";

/// The languages there are translations for in this build, English first,
/// each by its own name.
pub fn available() -> Vec<(&'static str, &'static str)> {
    LANGUAGES.iter().copied().filter(|(c, _)| *c == "en_US" || PACKED.iter().any(|(p, _)| p == c)).collect()
}

/// Whether `shown` (a text made with `t!`, in the current language or in
/// English) begins like one of the English `prefixes`: for code that tells
/// kinds of job apart by their label. Each English text starting with a
/// prefix counts in its translation too, up to its first `{value}`.
pub fn begins_like(shown: &str, prefixes: &[&str]) -> bool {
    if prefixes.iter().any(|p| shown.starts_with(p)) {
        return true;
    }
    let Some((_, catalog)) = CURRENT.read().ok().and_then(|c| *c) else { return false };
    let Some(english) = catalog_of("en_US") else { return false };
    english.iter().filter(|(_, en)| prefixes.iter().any(|p| en.starts_with(p))).filter_map(|(k, _)| catalog.get(k)).any(|tr| {
        let head = tr.split('{').next().unwrap_or(tr).trim_end();
        !head.is_empty() && shown.starts_with(head)
    })
}

/// Whether `shown` (an error or message made with `t!`, in the current
/// language or in English) contains one of the English `fragments`: for
/// code that recognises a message from another place. A translated message
/// counts when it contains the translation of an English text that has the
/// fragment (each piece between its `{values}`, the longest one).
pub fn contains_like(shown: &str, fragments: &[&str]) -> bool {
    if fragments.iter().any(|f| shown.contains(f)) {
        return true;
    }
    let Some((_, catalog)) = CURRENT.read().ok().and_then(|c| *c) else { return false };
    let Some(english) = catalog_of("en_US") else { return false };
    english.iter().filter(|(_, en)| fragments.iter().any(|f| en.contains(f))).filter_map(|(k, _)| catalog.get(k)).any(|tr| {
        let piece = tr.split(['{', '}']).enumerate().filter(|(i, _)| i % 2 == 0).map(|(_, p)| p.trim()).max_by_key(|p| p.chars().count()).unwrap_or("");
        piece.chars().count() >= 4 && shown.contains(piece)
    })
}

/// A packed catalog, English included (for [`begins_like`]).
fn catalog_of(code: &'static str) -> Option<&'static Catalog> {
    if let Some(c) = LOADED.read().ok().and_then(|l| l.iter().find(|(c, _)| *c == code).map(|(_, c)| *c)) {
        return Some(c);
    }
    unpack(code).map(|(_, c)| c)
}

/// The desktop's language as one of [`LANGUAGES`]: the exact language and
/// region, else the language alone (`de_AT` is `de_DE`, `pt_PT` is `pt_BR`).
pub fn system_language() -> Option<&'static str> {
    best_match(&system_locale()?)
}

/// `de-DE`, `de_DE.UTF-8`, `zh-Hant-TW`, `pt` → the code to use.
pub fn best_match(locale: &str) -> Option<&'static str> {
    let l = locale.split(['.', '@']).next().unwrap_or(locale).replace('-', "_");
    let parts: Vec<&str> = l.split('_').filter(|p| !p.is_empty()).collect();
    let lang = parts.first()?.to_ascii_lowercase();
    // Chinese by script or region: Traditional for Hant, Taiwan, Hong Kong, Macau.
    if lang == "zh" {
        let traditional = parts.iter().skip(1).any(|p| matches!(p.to_ascii_uppercase().as_str(), "HANT" | "TW" | "HK" | "MO"));
        return Some(if traditional { "zh_TW" } else { "zh_CN" });
    }
    // Norwegian: Bokmål and Nynorsk read the Bokmål texts.
    let lang = if lang == "nb" || lang == "nn" { "no".to_string() } else { lang };
    let region = parts.iter().skip(1).find(|p| p.len() == 2).map(|p| p.to_ascii_uppercase());
    if let Some(region) = region {
        let exact = format!("{lang}_{region}");
        if let Some(c) = known(&exact) {
            return Some(c);
        }
    }
    // The language alone: its home variant (nl_NL before nl_BE), else the first.
    let same = |c: &&str| c.split('_').next() == Some(lang.as_str());
    let home = format!("{lang}_{}", lang.to_ascii_uppercase());
    LANGUAGES.iter().map(|(c, _)| *c).filter(same).find(|c| *c == home).or_else(|| LANGUAGES.iter().map(|(c, _)| *c).find(same))
}

#[cfg(windows)]
fn system_locale() -> Option<String> {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    let mut buf = [0u16; 85];
    let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    (n > 1).then(|| String::from_utf16_lossy(&buf[..(n as usize - 1)]))
}

#[cfg(not(windows))]
fn system_locale() -> Option<String> {
    // LANGUAGE is a list (de:en); LC_ALL, then LC_MESSAGES, then LANG.
    if let Some(first) = std::env::var("LANGUAGE").ok().and_then(|l| l.split(':').find(|x| !x.is_empty()).map(str::to_string)) {
        return Some(first);
    }
    ["LC_ALL", "LC_MESSAGES", "LANG"].iter().filter_map(|v| std::env::var(v).ok()).find(|v| !v.is_empty() && v != "C" && v != "POSIX" && !v.starts_with("C."))
}

/// Every language the Platform Manager can show, SENTIENT's 63 and English:
/// the locale code and the language's own name.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("en_US", "English"),
    ("ar_AE", "العربية"),
    ("as_IN", "অসমীয়া"),
    ("bn_BD", "বাংলা (বাংলাদেশ)"),
    ("bn_IN", "বাংলা (ভারত)"),
    ("brx_IN", "बड़ो"),
    ("ca_ES", "Català"),
    ("cs_CZ", "Čeština"),
    ("da_DK", "Dansk"),
    ("de_DE", "Deutsch"),
    ("doi_IN", "डोगरी"),
    ("dz_BT", "རྫོང་ཁ"),
    ("el_GR", "Ελληνικά"),
    ("es_ES", "Español"),
    ("fa_IR", "فارسی"),
    ("fil_PH", "Filipino"),
    ("fr_FR", "Français"),
    ("gu_IN", "ગુજરાતી"),
    ("he_IL", "עברית"),
    ("hi_IN", "हिन्दी"),
    ("hu_HU", "Magyar"),
    ("id_ID", "Bahasa Indonesia"),
    ("it_IT", "Italiano"),
    ("ja_JP", "日本語"),
    ("ka_GE", "ქართული"),
    ("km_KH", "ខ្មែរ"),
    ("kn_IN", "ಕನ್ನಡ"),
    ("ko_KR", "한국어"),
    ("kok_IN", "कोंकणी"),
    ("ks_IN", "كٲشُر"),
    ("lt_LT", "Lietuvių"),
    ("lv_LV", "Latviešu"),
    ("mai_IN", "मैथिली"),
    ("ml_IN", "മലയാളം"),
    ("mni_IN", "ꯃꯤꯇꯩꯂꯣꯟ"),
    ("mr_IN", "मराठी"),
    ("ms_MY", "Bahasa Melayu"),
    ("my_MM", "မြန်မာ"),
    ("ne_IN", "नेपाली"),
    ("nl_BE", "Nederlands (België)"),
    ("nl_NL", "Nederlands"),
    ("no_NO", "Norsk bokmål"),
    ("or_IN", "ଓଡ଼ିଆ"),
    ("pa_IN", "ਪੰਜਾਬੀ"),
    ("pl_PL", "Polski"),
    ("pt_BR", "Português (Brasil)"),
    ("ro_RO", "Română"),
    ("ru_RU", "Русский"),
    ("sa_IN", "संस्कृतम्"),
    ("sat_IN", "ᱥᱟᱱᱛᱟᱲᱤ"),
    ("sd_IN", "سنڌي"),
    ("si_LK", "සිංහල"),
    ("sl_SI", "Slovenščina"),
    ("sv_SE", "Svenska"),
    ("sw_KE", "Kiswahili"),
    ("ta_IN", "தமிழ்"),
    ("te_IN", "తెలుగు"),
    ("th_TH", "ไทย"),
    ("tr_TR", "Türkçe"),
    ("uk_UA", "Українська"),
    ("ur_IN", "اردو"),
    ("vi_VN", "Tiếng Việt"),
    ("zh_CN", "简体中文"),
    ("zh_TW", "繁體中文"),
];

/// A text in the current language: `t!("Back up now")` is a `&'static str`;
/// `t!("Updating to {version}", version = v)` a `String` with the values in.
#[macro_export]
macro_rules! t {
    ($en:literal) => {
        $crate::i18n::tr({ const K: u64 = $crate::i18n::key($en); K }, $en)
    };
    ($en:literal, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::i18n::fill(
            $crate::i18n::tr({ const K: u64 = $crate::i18n::key($en); K }, $en),
            &[$((stringify!($name), &$value as &dyn ::std::fmt::Display)),+],
        )
    };
}

/// An English text that stays English where it is written (a `const`, a
/// marker other code compares) but is listed for translation: the window
/// shows it with [`tr_dyn`].
#[macro_export]
macro_rules! en {
    ($en:literal) => {
        $en
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sixty_three_languages_and_english() {
        assert_eq!(LANGUAGES.len(), 64);
        let mut codes: Vec<_> = LANGUAGES.iter().map(|(c, _)| *c).collect();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), 64);
    }

    #[test]
    fn matches_the_desktop_locale() {
        assert_eq!(best_match("de_DE.UTF-8"), Some("de_DE"));
        assert_eq!(best_match("de-AT"), Some("de_DE"));
        assert_eq!(best_match("pt_PT"), Some("pt_BR"));
        assert_eq!(best_match("nl_BE"), Some("nl_BE"));
        assert_eq!(best_match("nl"), Some("nl_NL"));
        assert_eq!(best_match("zh-Hant-TW"), Some("zh_TW"));
        assert_eq!(best_match("zh_HK"), Some("zh_TW"));
        assert_eq!(best_match("zh-Hans-CN"), Some("zh_CN"));
        assert_eq!(best_match("nb_NO"), Some("no_NO"));
        assert_eq!(best_match("bn_BD"), Some("bn_BD"));
        assert_eq!(best_match("en_GB"), Some("en_US"));
        assert_eq!(best_match("xx_YY"), None);
    }

    #[test]
    fn fills_named_values() {
        assert_eq!(fill("Updating {a} to {b}", &[("a", &"SENTIENT"), ("b", &"4.4.3.7")]), "Updating SENTIENT to 4.4.3.7");
        assert_eq!(crate::t!("{n} files", n = 3), "3 files");
    }

    /// Every translation file's keys are the hashes of the English texts
    /// (scripts/i18n.py and this file hash alike), and each translation
    /// keeps the English text's {placeholders}.
    #[test]
    fn locale_files_match_the_english() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("locales");
        let en: HashMap<String, String> = serde_json::from_str(&std::fs::read_to_string(dir.join("locale.constant-en_US.json")).unwrap()).unwrap();
        for (k, v) in &en {
            assert_eq!(*k, format!("{:016x}", key(v)), "key of {v:?}");
        }
        let names = |s: &str| {
            let mut v: Vec<String> = s.split('{').skip(1).filter_map(|p| p.split_once('}').map(|(n, _)| n.to_string())).filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).collect();
            v.sort();
            v
        };
        for (code, _) in LANGUAGES.iter().filter(|(c, _)| *c != "en_US") {
            let p = dir.join(format!("locale.constant-{code}.json"));
            let Ok(text) = std::fs::read_to_string(&p) else { continue };
            let tr: HashMap<String, String> = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{code}: {e}"));
            for (k, v) in &tr {
                let Some(english) = en.get(k) else { continue };
                assert_eq!(names(english), names(v), "{code} {k}: {english:?} → {v:?}");
            }
        }
    }
}
