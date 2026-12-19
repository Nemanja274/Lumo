//! Prepoznavanje kvaliteta izvora iz naziva/opisa/imena fajla i filtriranje (isto kao Quality.kt).

use crate::addon::Stream;
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::OnceLock;

pub const UHD: &str = "4k";
pub const FHD: &str = "1080p";
pub const HD: &str = "720p";
pub const SD: &str = "sd";
pub const UNKNOWN: &str = "unknown";
pub const HDR: &str = "hdr";
pub const THREE_D: &str = "3d";
pub const CAM: &str = "cam";

/// Redosled i nazivi u podešavanjima.
pub const OPTIONS: [(&str, &str); 8] = [
    (UHD, "4K / 2160p"),
    (FHD, "1080p"),
    (HD, "720p"),
    (SD, "480p i niže (SD)"),
    (UNKNOWN, "Nepoznata rezolucija"),
    (HDR, "HDR / Dolby Vision"),
    (THREE_D, "3D"),
    (CAM, "CAM / TS / SCR (loši snimci)"),
];

pub const OPTIONS_EN: [(&str, &str); 8] = [
    (UHD, "4K / 2160p"),
    (FHD, "1080p"),
    (HD, "720p"),
    (SD, "480p and lower (SD)"),
    (UNKNOWN, "Unknown resolution"),
    (HDR, "HDR / Dolby Vision"),
    (THREE_D, "3D"),
    (CAM, "CAM / TS / SCR (low quality)"),
];

pub fn options() -> [(&'static str, &'static str); 8] {
    if crate::i18n::is_sr() { OPTIONS } else { OPTIONS_EN }
}

pub const RESOLUTIONS: [&str; 5] = [UHD, FHD, HD, SD, UNKNOWN];

struct Rx {
    uhd: Regex,
    fhd: Regex,
    hd: Regex,
    sd: Regex,
    hdr: Regex,
    d3: Regex,
    cam: Regex,
}

/// Granice reči: ne slovo/broj (nazivi fajlova koriste . _ - [ ] razmak kao razdvajače).
/// (Python verzija koristi lookbehind/lookahead; ovde se granica uključuje u sam izraz, a
/// regex prioritet alternativa je isti kao kod backtracking mašine.)
fn token(alts: &str) -> Regex {
    Regex::new(&format!(r"(?i)(?:^|[^a-z0-9])(?:{alts})(?:[^a-z0-9]|$)")).unwrap()
}

fn rx() -> &'static Rx {
    static R: OnceLock<Rx> = OnceLock::new();
    R.get_or_init(|| Rx {
        uhd: token("2160p|4k|uhd"),
        fhd: token("1080p|1080i|fhd"),
        hd: token("720p"),
        sd: token("480p|576p|360p|240p|sd|dvdrip|xvid"),
        hdr: token(r"hdr|hdr10|hdr10\+|hdr10plus|dv|dovi|dolby[ ._-]?vision"),
        d3: token("3d|hsbs|h-sbs|half-sbs|sbs|hou|h-ou|half-ou|mvc"),
        cam: token("cam|camrip|cam-rip|hdcam|telesync|hdts|hd-ts|tsrip|telecine|hdtc|scr|dvdscr|screener"),
    })
}

/// Rezolucija + dodatne oznake (HDR, 3D, CAM) za tekst izvora.
pub fn tags_text(text: &str) -> BTreeSet<&'static str> {
    let r = rx();
    let mut out = BTreeSet::new();
    out.insert(if r.uhd.is_match(text) {
        UHD
    } else if r.fhd.is_match(text) {
        FHD
    } else if r.hd.is_match(text) {
        HD
    } else if r.sd.is_match(text) {
        SD
    } else {
        UNKNOWN
    });
    if r.hdr.is_match(text) {
        out.insert(HDR);
    }
    if r.d3.is_match(text) {
        out.insert(THREE_D);
    }
    if r.cam.is_match(text) {
        out.insert(CAM);
    }
    out
}

pub fn tags(s: &Stream) -> BTreeSet<&'static str> {
    let parts: Vec<&str> = [&s.name, &s.title, &s.filename].iter().filter_map(|p| p.as_deref()).collect();
    tags_text(&parts.join("\n"))
}

/// Samo rezolucija izvora (4k / 1080p / 720p / sd / unknown) — za filter u listi izvora.
pub fn resolution(s: &Stream) -> &'static str {
    tags(s).into_iter().find(|t| RESOLUTIONS.contains(t)).unwrap_or(UNKNOWN)
}

/// Izvor se prikazuje ako nijedna njegova oznaka nije isključena.
pub fn allowed(s: &Stream, hidden: &BTreeSet<String>) -> bool {
    hidden.is_empty() || !tags(s).iter().any(|t| hidden.contains(*t))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detect() {
        let t = tags_text("Movie.2019.2160p.HDR10+.DV.x265");
        assert!(t.contains(UHD) && t.contains(HDR));
        let t = tags_text("Movie.hdr10x"); // "hdr10x" nije oznaka
        assert!(!t.contains(HDR));
        assert!(tags_text("[1080p] HDCAM").contains(CAM));
        assert!(tags_text("x.HSBS.1080p").contains(THREE_D));
        assert!(tags_text("abc").contains(UNKNOWN));
        assert!(tags_text("Dolby Vision 4K").contains(HDR));
        assert!(!tags_text("dvd").contains(HDR));
    }
}
