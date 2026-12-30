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

/// Parsira broj seedera iz opisa torrenta (npr. "👤 148", "S: 148", "Seeds: 42").
fn parse_seeders(text: &str) -> Option<u32> {
    static RX: OnceLock<Regex> = OnceLock::new();
    let rx = RX.get_or_init(|| Regex::new(r"(?i)(?:👤|👥|seeds?\s*[:=]?|\bS\s*[:=])\s*(\d{1,6})").unwrap());
    rx.captures(text).and_then(|c| c.get(1)).and_then(|m| m.as_str().parse::<u32>().ok())
}

/// Parsira veličinu fajla u MB iz opisa (npr. "1.15 GB", "650 MB", "12.4 GiB").
fn parse_size_mb(text: &str) -> Option<f64> {
    static RX: OnceLock<Regex> = OnceLock::new();
    let rx = RX.get_or_init(|| Regex::new(r"(?i)(\d+(?:[.,]\d+)?)\s*(gb|gib|mb|mib)\b").unwrap());
    let cap = rx.captures(text)?;
    let num: f64 = cap.get(1)?.as_str().replace(',', ".").parse().ok()?;
    let unit = cap.get(2)?.as_str().to_ascii_lowercase();
    Some(if unit.starts_with('g') { num * 1024.0 } else { num })
}

/// Bira najbolji izvor za reprodukciju jednim klikom ("Play best"):
/// poštuje filter kvaliteta i izabranu rezoluciju, daje prednost direktnim HTTP/Debrid izvorima,
/// zatim zdravim 1080p/4K streamovima sa najviše seedera i razumnom veličinom fajla (bez CAM/3D).
pub fn pick_best_stream<'a>(
    streams: &'a [Stream],
    hidden: &BTreeSet<String>,
    prefer_res: Option<&str>,
    low_ram: bool,
) -> Option<&'a Stream> {
    let pref = prefer_res.filter(|s| !s.is_empty());
    let score = |s: &Stream| -> f64 {
        let t = tags(s);
        let res = t.iter().copied().find(|x| RESOLUTIONS.contains(x)).unwrap_or(UNKNOWN);
        let mut sc = 0.0;

        // Direktan HTTP / Debrid stream kreće odmah (bez čekanja peer-ova)
        let is_direct = s.url.is_some() && !s.is_torrent();
        if is_direct {
            sc += 420.0;
        }

        // Rezolucija (poštuje izabrani čip ako je aktivan; na slabom 32-bit Androidu 1080p > 4K)
        if pref == Some(res) {
            sc += 550.0;
        } else {
            sc += match res {
                FHD => 300.0,
                UHD => if low_ram { 110.0 } else { 265.0 },
                HD => 190.0,
                SD => 70.0,
                _ => 40.0,
            };
        }

        if t.contains(CAM) {
            sc -= 600.0;
        }
        if t.contains(THREE_D) {
            sc -= 500.0;
        }

        let desc = [&s.name, &s.title, &s.filename]
            .iter()
            .filter_map(|p| p.as_deref())
            .collect::<Vec<_>>()
            .join("\n");

        if s.is_torrent() {
            if let Some(seeds) = parse_seeders(&desc) {
                if seeds == 0 {
                    sc -= 450.0;
                } else {
                    sc += ((seeds as f64) + 1.0).ln() * 65.0;
                }
            }
        }

        if let Some(mb) = parse_size_mb(&desc) {
            if mb < 40.0 {
                sc -= 100.0;
            } else if low_ram && mb > 6_000.0 {
                sc -= 160.0;
            } else if mb > 25_000.0 {
                sc -= 90.0;
            } else if (400.0..=14_000.0).contains(&mb) {
                sc += 30.0;
            }
        }

        sc
    };

    streams
        .iter()
        .filter(|s| (s.url.is_some() || s.info_hash.is_some()) && allowed(s, hidden))
        .max_by(|a, b| score(a).partial_cmp(&score(b)).unwrap_or(std::cmp::Ordering::Equal))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_stream(name: &str, title: &str, url: Option<&str>, hash: Option<&str>) -> Stream {
        Stream {
            name: Some(name.into()),
            title: Some(title.into()),
            url: url.map(String::from),
            info_hash: hash.map(String::from),
            file_idx: None,
            filename: None,
            video_hash: None,
            video_size: None,
            binge_group: None,
            external_url: None,
            yt_id: None,
            headers: vec![],
            sources: vec![],
            subtitles: vec![],
            addon_name: "Test".into(),
            raw: serde_json::Value::Null,
        }
    }

    #[test]
    fn picks_best_stream_by_source_resolution_seeders_and_device() {
        let s_cam = mk_stream("Addon 1080p", "Movie 1080p CAM 👤 500 💾 1.2 GB", None, Some("a1"));
        let s_low_seed = mk_stream("Addon 1080p", "Movie 1080p WEB-DL 👤 2 💾 1.5 GB", None, Some("a2"));
        let s_good_1080 = mk_stream("Addon 1080p", "Movie 1080p WEB-DL 👤 148 💾 1.8 GB", None, Some("a3"));
        let s_huge_4k = mk_stream("Addon 4k", "Movie 2160p Remux 👤 90 💾 38.0 GB", None, Some("a4"));
        let s_debrid = mk_stream("Debrid 1080p", "Movie 1080p WEB-DL 💾 2.1 GB", Some("https://cdn.example/video.mkv"), None);

        let hidden = BTreeSet::new();
        // 1) Među torrentima pobeđuje 1080p sa 148 seedera (ne CAM sa 500, ne 38 GB remux)
        let list = [s_cam.clone(), s_low_seed.clone(), s_good_1080.clone(), s_huge_4k.clone()];
        let best = pick_best_stream(&list, &hidden, None, false).unwrap();
        assert_eq!(best.info_hash.as_deref(), Some("a3"));

        // 2) Sa izabranim 4K filterom na desktopu bira 4K
        let best_4k = pick_best_stream(&list, &hidden, Some(UHD), false).unwrap();
        assert_eq!(best_4k.info_hash.as_deref(), Some("a4"));

        // 3) Direktan HTTP/Debrid izvor ima prednost nad P2P torrentom
        let with_debrid = [s_good_1080, s_debrid];
        let best_direct = pick_best_stream(&with_debrid, &hidden, None, false).unwrap();
        assert_eq!(best_direct.url.as_deref(), Some("https://cdn.example/video.mkv"));
    }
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
