//! Stremio "watched" polje: koje epizode su odgledane (isto kao stremio-watched-bitfield).
//!
//! Format: "{id poslednje odgledane}:{njen redni broj + 1}:{base64(zlib(bitovi))}"; bit i (najniži
//! bit bajta prvi) = video na mestu i u listi epizoda sortiranoj kao u Stremio-u (sezona, epizoda,
//! datum). Sidro (poslednja odgledana epizoda) omogućava da polje ostane tačno i kad serija dobije
//! nove epizode.

use crate::addon::Video;
use base64::Engine;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::io::{Read, Write};

const U32_MAX: i64 = u32::MAX as i64;

pub fn released_ms(s: Option<&str>) -> Option<i64> {
    let t = s?.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(t) {
        return Some(d.timestamp_millis());
    }
    for f in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(n) = chrono::NaiveDateTime::parse_from_str(t.trim_end_matches('Z'), f) {
            return Some(n.and_utc().timestamp_millis());
        }
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d") {
        return Some(d.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis());
    }
    None
}

fn unique(videos: &[Video]) -> Vec<&Video> {
    let mut seen = HashSet::new();
    videos.iter().filter(|v| seen.insert(v.id.as_str())).collect()
}

/// Epizode redom kao u Stremio-u (MetaItem.videos): bez duplikata, sezone 1..n pa specijali,
/// zatim videi bez sezone/epizode po datumu.
pub fn stremio_sorted(videos: &[Video]) -> Vec<&Video> {
    let mut vids = unique(videos);
    let is_series = vids.iter().any(|v| v.sinfo.is_some());
    let rel: std::collections::HashMap<&str, Option<i64>> = vids.iter().map(|v| (v.id.as_str(), released_ms(v.released.as_deref()))).collect();
    vids.sort_by(|a, b| match (a.sinfo, b.sinfo) {
        (Some(sa), Some(sb)) => {
            let ka = (if sa.0 == 0 { U32_MAX } else { sa.0 as i64 }, sa.1 as i64);
            let kb = (if sb.0 == 0 { U32_MAX } else { sb.0 as i64 }, sb.1 as i64);
            ka.cmp(&kb)
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => match (rel[a.id.as_str()], rel[b.id.as_str()]) {
            (Some(ra), Some(rb)) => {
                let c = ra.cmp(&rb);
                if is_series {
                    c
                } else {
                    c.reverse()
                }
            }
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        },
    });
    vids
}

/// Id-jevi epizoda redom kao u Stremio-u (LibraryItemState::watched_bitfield): sezona, epizoda,
/// datum izlaska; bez sezone/epizode = na početak. Stabilno sortiranje.
pub fn video_order(videos: &[Video]) -> Vec<String> {
    let mut v = stremio_sorted(videos);
    v.sort_by_key(|x| {
        let (s, e) = x.sinfo.map(|(s, e)| (s as i64, e as i64)).unwrap_or((i64::MIN, i64::MIN));
        (s, e, released_ms(x.released.as_deref()).unwrap_or(i64::MIN))
    });
    v.into_iter().map(|x| x.id.clone()).collect()
}

fn unpack(encoded: &str) -> Option<Vec<u8>> {
    // kao base64.b64decode(validate=False): znakovi van azbuke se preskaču
    let mut clean: String = encoded.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '+' || *c == '/').collect();
    while clean.len() % 4 != 0 {
        clean.push('=');
    }
    let raw = base64::engine::general_purpose::STANDARD.decode(clean.as_bytes()).ok()?;
    let mut out = vec![];
    flate2::read::ZlibDecoder::new(&raw[..]).read_to_end(&mut out).ok()?;
    Some(out)
}

fn pack(values: &[u8]) -> String {
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    let _ = e.write_all(values);
    base64::engine::general_purpose::STANDARD.encode(e.finish().unwrap_or_default())
}

/// Skup odgledanih epizoda. Prazan skup ako polja nema; None ako polje postoji, ali ne može da se
/// poveže sa ovom listom epizoda (pokvareno, ili sidro nije u listi) — tada se ne sme prepisati.
pub fn decode(serialized: Option<&str>, video_ids: &[String]) -> Option<HashSet<String>> {
    let s = match serialized {
        Some(s) if !s.is_empty() => s,
        _ => return Some(HashSet::new()),
    };
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() < 3 {
        return None;
    }
    let values = unpack(parts[parts.len() - 1])?;
    let anchor_len: i64 = parts[parts.len() - 2].trim().parse().ok()?;
    let anchor = parts[..parts.len() - 2].join(":");
    let Some(anchor_idx) = video_ids.iter().position(|v| *v == anchor) else {
        // Stremio tada počinje od praznog polja; ako u polju ima oznaka, ne znamo kojim epizodama pripadaju.
        return if values.iter().any(|b| *b != 0) { None } else { Some(HashSet::new()) };
    };
    let offset = anchor_len - anchor_idx as i64 - 1;
    let n = video_ids.len() as i64;
    let bit = |j: i64| j >= 0 && ((j / 8) as usize) < values.len() && (values[(j / 8) as usize] >> (j % 8)) & 1 == 1;
    let mut out = HashSet::new();
    for (i, vid) in video_ids.iter().enumerate() {
        let i = i as i64;
        let j = i + offset;
        // kao construct_with_videos: pomereno polje se čita samo unutar dužine nove liste
        if (offset == 0 && bit(i)) || (offset != 0 && j < n && bit(j)) {
            out.insert(vid.clone());
        }
    }
    Some(out)
}

pub fn encode(watched: &HashSet<String>, video_ids: &[String]) -> String {
    let n = video_ids.len();
    let mut values = vec![0u8; n.div_ceil(8)];
    let mut last: i64 = -1;
    for (i, vid) in video_ids.iter().enumerate() {
        if watched.contains(vid) {
            values[i / 8] |= 1 << (i % 8);
            last = i as i64;
        }
    }
    let (last_id, anchor) = if last < 0 {
        (0, video_ids.first().cloned().unwrap_or_else(|| "undefined".into()))
    } else {
        (last, video_ids[last as usize].clone())
    };
    format!("{anchor}:{}:{}", last_id + 1, pack(&values))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let ids: Vec<String> = (1..=20).map(|i| format!("tt1:1:{i}")).collect();
        let w: HashSet<String> = ["tt1:1:1", "tt1:1:5", "tt1:1:9"].iter().map(|s| s.to_string()).collect();
        let s = encode(&w, &ids);
        assert!(s.starts_with("tt1:1:9:9:"));
        assert_eq!(decode(Some(&s), &ids).unwrap(), w);
        // nova epizoda na početku liste: sidro drži tačnost
        let mut ids2 = vec!["tt1:0:1".to_string()];
        ids2.extend(ids.iter().cloned());
        assert_eq!(decode(Some(&s), &ids2).unwrap(), w);
        assert!(decode(Some("x:1:%%%"), &ids).is_none());
        assert_eq!(decode(None, &ids).unwrap().len(), 0);
    }
    #[test]
    fn stremio_example() {
        // primer iz stremio-watched-bitfield testova
        let ids: Vec<String> = (1..=6).map(|i| format!("tt2934286:1:{i}")).collect();
        let d = decode(Some("tt2934286:1:5:5:eJyTZwAAAEAAIA=="), &ids).unwrap();
        assert_eq!(d.len(), 5);
    }
}
