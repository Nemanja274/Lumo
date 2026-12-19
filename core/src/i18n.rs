//! Lokalizacija (Engleski podrazumevano, Srpski kao opcija u Podešavanjima).

use std::sync::atomic::{AtomicBool, Ordering};

pub const LANGS: [&str; 2] = ["en", "sr"];
pub const LANG_NAMES: [&str; 2] = ["English", "Srpski"];

static SR: AtomicBool = AtomicBool::new(false);

pub fn set_lang(code: &str) {
    SR.store(code.trim().eq_ignore_ascii_case("sr"), Ordering::Relaxed);
}

#[inline]
pub fn is_sr() -> bool {
    SR.load(Ordering::Relaxed)
}

pub fn lang() -> &'static str {
    if is_sr() { "sr" } else { "en" }
}

#[inline]
pub fn tr<'a>(en: &'a str, sr: &'a str) -> &'a str {
    if is_sr() { sr } else { en }
}

#[cfg(test)]
pub static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
