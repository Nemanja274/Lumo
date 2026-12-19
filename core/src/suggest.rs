//! Brzi predlozi za pretragu (autocomplete dok korisnik kuca) i pomoć za IME preedit tekst.

use crate::http;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub id: String,
    pub title: String,
    /// "movie" | "series"
    pub kind: String,
    pub year: String,
}

impl Suggestion {
    /// Lokalizovana kratka oznaka desno u redu predloga (npr. "Series · 2024" / "Film · 2021").
    pub fn meta_label(&self) -> String {
        let kind_lbl = match self.kind.as_str() {
            "series" => crate::i18n::tr("Series", "Serija"),
            _ => crate::i18n::tr("Movie", "Film"),
        };
        if self.year.is_empty() {
            kind_lbl.to_string()
        } else {
            format!("{kind_lbl} · {}", self.year)
        }
    }
}

/// Spaja potvrđeni tekst iz `TextInput`-a sa nepotvrđenim IME `preedit` tekstom na mestu kursora.
/// Na Androidu (npr. Samsung Keyboard) i desktop IME tastaturama osigurava da predlozi, pretraga
/// i prijava uvek vide ceo tekst koji korisnik upravo kuca.
pub fn compose_text(text: &str, preedit: &str, cursor_byte: i32) -> String {
    if preedit.is_empty() {
        return text.to_string();
    }
    let raw = cursor_byte.max(0) as usize;
    let mut pos = raw.min(text.len());
    while pos > 0 && !text.is_char_boundary(pos) {
        pos -= 1;
    }
    let mut out = String::with_capacity(text.len() + preedit.len());
    out.push_str(&text[..pos]);
    out.push_str(preedit);
    out.push_str(&text[pos..]);
    out
}

fn cache() -> &'static Mutex<HashMap<String, (Instant, Vec<Suggestion>)>> {
    static C: OnceLock<Mutex<HashMap<String, (Instant, Vec<Suggestion>)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

const CACHE_TTL: Duration = Duration::from_secs(300);
const TIMEOUT_MS: u64 = 3500;

/// Parsira IMDb `suggestion/titles` JSON odgovor u čistu listu predloga filmova i serija.
pub fn parse_imdb_suggestions(obj: &Value, limit: usize) -> Vec<Suggestion> {
    let Some(arr) = obj.get("d").and_then(|v| v.as_array()) else {
        return vec![];
    };
    let mut primary = Vec::new();
    let mut secondary = Vec::new();
    let mut seen: Vec<(String, String)> = Vec::new();

    for it in arr {
        let Some(id) = it.get("id").and_then(|v| v.as_str()) else { continue };
        if !id.starts_with("tt") {
            continue;
        }
        let Some(title) = it.get("l").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let qid = it.get("qid").and_then(|v| v.as_str()).unwrap_or("");
        let (kind, is_primary) = match qid {
            "movie" | "tvMovie" => ("movie", true),
            "tvSeries" | "tvMiniSeries" | "tvSpecial" => ("series", true),
            "short" | "video" | "" => ("movie", false),
            // musicVideo, videoGame, podcastSeries, tvEpisode…
            _ => continue,
        };
        let year = it
            .get("y")
            .and_then(|v| v.as_i64())
            .filter(|y| *y > 1880 && *y < 2100)
            .map(|y| y.to_string())
            .unwrap_or_default();
        let dedup_key = (title.to_lowercase(), year.clone());
        if seen.contains(&dedup_key) {
            continue;
        }
        seen.push(dedup_key);
        let s = Suggestion { id: id.to_string(), title: title.to_string(), kind: kind.to_string(), year };
        if is_primary {
            primary.push(s);
        } else {
            secondary.push(s);
        }
    }

    if primary.len() < limit {
        for s in secondary {
            if primary.len() >= limit {
                break;
            }
            primary.push(s);
        }
    }
    primary.truncate(limit);
    primary
}

/// Preuzima predloge pretrage uživo (prolazi kroz `http::get_json_object`, dakle poštuje DoH,
/// anoniman User-Agent i proxy). Vraća praznu listu na grešci mreže bez blokiranja korisnika.
pub fn fetch(query: &str, limit: usize) -> Vec<Suggestion> {
    let q = query.trim();
    if q.chars().count() < 2 || limit == 0 {
        return vec![];
    }
    let key = q.to_lowercase();
    {
        let g = cache().lock();
        if let Some((exp, list)) = g.get(&key) {
            if Instant::now() < *exp {
                return list.iter().take(limit).cloned().collect();
            }
        }
    }
    let encoded = http::enc(&key);
    let url = format!("https://v3.sg.media-imdb.com/suggestion/titles/x/{encoded}.json");
    let Ok(obj) = http::get_json_object(&url, TIMEOUT_MS, false) else {
        return vec![];
    };
    let list = parse_imdb_suggestions(&obj, limit.max(8));
    {
        let mut g = cache().lock();
        if g.len() > 64 {
            let now = Instant::now();
            g.retain(|_, (exp, _)| *exp > now);
            if g.len() > 64 {
                g.clear();
            }
        }
        g.insert(key, (Instant::now() + CACHE_TTL, list.clone()));
    }
    list.into_iter().take(limit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_handles_preedit_and_utf8() {
        assert_eq!(compose_text("", "Georgie", 0), "Georgie");
        assert_eq!(compose_text("Georgie ", "Mandy", 8), "Georgie Mandy");
        assert_eq!(compose_text("abc def", "XYZ ", 4), "abc XYZ def");
        assert_eq!(compose_text("Žikina", " din", 999), "Žikina din");
        // Mid-UTF-8 byte offset falls back cleanly to char boundary
        assert_eq!(compose_text("Žikina", "X", 1), "XŽikina");
        assert_eq!(compose_text("hello", "", 2), "hello");
    }

    #[test]
    fn parses_and_filters_imdb_suggestions() {
        let v: Value = serde_json::json!({
            "d": [
                {"id": "tt31589662", "l": "Georgie & Mandy's First Marriage", "qid": "tvSeries", "y": 2024},
                {"id": "nm1670137", "l": "Georgie Henley"},
                {"id": "tt11295568", "l": "Song", "qid": "musicVideo", "y": 1976},
                {"id": "tt0150710", "l": "Georgie and the Dragon", "qid": "short", "y": 1951},
                {"id": "tt31589662", "l": "Georgie & Mandy's First Marriage", "qid": "tvSeries", "y": 2024},
                {"id": "tt8649252", "l": "Scrapper", "qid": "movie", "y": 2023}
            ]
        });
        let list = parse_imdb_suggestions(&v, 5);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].title, "Georgie & Mandy's First Marriage");
        assert_eq!(list[0].kind, "series");
        assert_eq!(list[0].year, "2024");
        assert_eq!(list[1].title, "Scrapper");
        assert_eq!(list[1].kind, "movie");
        assert_eq!(list[2].title, "Georgie and the Dragon");
    }
}
