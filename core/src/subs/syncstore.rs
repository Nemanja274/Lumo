//! Zapamćene mape sinhronizacije titla (kao SyncStore.kt / syncstore.py).
//!
//! Kad se isti video (isti izvor) ponovo gleda sa istim titlom, SyncTracker dobija mapu od prošli
//! put (restore) i titl je odmah na mestu. Fajl: {"v": 1, "maps": {ključ: [vreme, mapa]}}; ključ je
//! SHA-256 (video, izvor, titl), pa se u fajlu ne vide ni naslovi ni linkovi (link izvora može da
//! sadrži ključ debrid servisa). Čuva se poslednjih MAX mapa.

use crate::addon::Stream;
use crate::{durable, paths};
use parking_lot::Mutex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

pub const MAX: usize = 300;

struct St {
    path: PathBuf,
    maps: Option<HashMap<String, (i64, String)>>,
}

fn st() -> &'static Mutex<St> {
    static S: OnceLock<Mutex<St>> = OnceLock::new();
    S.get_or_init(|| {
        // Android: keš (kao SyncStore.kt), desktop: podešavanja (kao syncstore.py)
        let dir = if paths::is_android() { paths::cache_dir() } else { paths::files_dir() };
        Mutex::new(St { path: dir.join("submaps.json"), maps: None })
    })
}

fn load(s: &mut St) -> &mut HashMap<String, (i64, String)> {
    if s.maps.is_none() {
        let mut m = HashMap::new();
        if let Ok(Some(o)) = durable::read_json(&s.path) {
            if o.get("v").and_then(|v| v.as_i64()) == Some(1) {
                if let Some(src) = o.get("maps").and_then(|m| m.as_object()) {
                    for (k, a) in src {
                        let Some(a) = a.as_array() else { continue };
                        let state = a.get(1).and_then(|v| v.as_str()).unwrap_or("");
                        if a.len() == 2 && !state.is_empty() && state.len() < 20_000 {
                            m.insert(k.clone(), (a[0].as_f64().unwrap_or(0.0) as i64, state.to_string()));
                        }
                    }
                }
            }
        }
        s.maps = Some(m);
    }
    s.maps.as_mut().unwrap()
}

/// Šta je "isti fajl": torrent + fajl u njemu, inače heš/ime i veličina, inače link bez upita.
pub fn stream_identity(s: &Stream) -> String {
    if let Some(h) = &s.info_hash {
        return format!("t:{h}:{}", s.file_idx.unwrap_or(-1));
    }
    if let Some(h) = &s.video_hash {
        return format!("h:{h}");
    }
    if let Some(f) = &s.filename {
        return format!("f:{f}:{}", s.video_size.unwrap_or(0));
    }
    let u = s.url.as_deref().unwrap_or("");
    let u = u.split('?').next().unwrap_or("");
    let u = u.split('#').next().unwrap_or("");
    let u = match u.find("://") {
        Some(i) => &u[i + 3..],
        None => u,
    };
    format!("u:{u}")
}

pub fn key(video_id: &str, stream: &Stream, sub_id: &str) -> String {
    let mut h = Sha256::new();
    for part in [video_id, &stream_identity(stream), sub_id] {
        h.update(part.as_bytes());
        h.update([0u8]);
    }
    let d = h.finalize();
    d.iter().map(|b| format!("{b:02x}")).collect::<String>()[..40].to_string()
}

pub fn get(k: &str) -> Option<String> {
    let mut s = st().lock();
    load(&mut s).get(k).map(|v| v.1.clone())
}

/// Pamti mapu i upisuje fajl (zvati van glavne niti).
pub fn put(k: &str, state: &str) {
    let mut s = st().lock();
    let path = s.path.clone();
    let m = load(&mut s);
    m.insert(k.to_string(), (durable::now_ms() / 1000, state.to_string()));
    if m.len() > MAX {
        let mut keys: Vec<(i64, String)> = m.iter().map(|(k, v)| (v.0, k.clone())).collect();
        keys.sort();
        let drop_n = m.len() - MAX;
        for (_, k) in keys.into_iter().take(drop_n) {
            m.remove(&k);
        }
    }
    let maps: serde_json::Map<String, Value> = m.iter().map(|(k, v)| (k.clone(), json!([v.0, v.1]))).collect();
    let _ = durable::write_atomic(&path, &json!({"v": 1, "maps": maps}).to_string(), false);
}
