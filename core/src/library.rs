//! Lokalna istorija gledanja (isto kao Library.kt): "Nastavi gledanje" i napredak po epizodi/filmu.
//!
//! Pored napretka (pozicija/trajanje po videu) pamti se i skup odgledanih videa sa naslovom kom
//! pripadaju: video ostaje odgledan dok ga korisnik izričito ne označi kao neodgledan (i kad ga gleda
//! ponovo, ili kad stari napredak ispadne iz istorije) — isto kao Stremio. Iz toga i iz liste
//! uklonjenih stavki "Nastavi gledanje" radi sinhronizacija sa Stremio nalogom.

use crate::addon::Meta;
use crate::durable::{self, jlong, keep_bad_copy, now_ms, SerialIo};
use crate::json::*;
use crate::paths;
use indexmap::{IndexMap, IndexSet};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

/// "Nastavi gledanje" (najstarije po vremenu gledanja ispada)
pub const METAS_CAP: usize = 300;
/// pozicije po videu
pub const PROGRESS_CAP: usize = 20000;
/// izričito uklonjeni iz "Nastavi gledanje" (za sinhronizaciju)
pub const REMOVED_CAP: usize = 2000;
// Odgledani videi se ne ograničavaju: izbacivanje najstarijih bi za sinhronizaciju izgledalo kao
// "nije odgledano" (desetine hiljada epizoda su par MB).

pub fn is_finished(pos: i64, dur: i64) -> bool {
    dur > 0 && pos as f64 >= dur as f64 * 0.92
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
}

/// Naslov kom video pripada kad nije zapisan (stari podaci): poznati naslov sa istim početkom,
/// pa uobičajeni oblici id-jeva (tt…:sezona:epizoda, kitsu:…:epizoda), inače sam video (film).
pub fn guess_meta_id(video_id: &str, known: &dyn Fn(&str) -> bool) -> String {
    if known(video_id) {
        return video_id.to_string();
    }
    let mut end = video_id.len();
    while let Some(i) = video_id[..end].rfind(':') {
        if i == 0 {
            break;
        }
        let p = &video_id[..i];
        if known(p) {
            return p.to_string();
        }
        end = i;
    }
    // ^(tt\d+):\d+:\d+$
    let parts: Vec<&str> = video_id.split(':').collect();
    if parts.len() == 3 && parts[0].starts_with("tt") && is_digits(&parts[0][2..]) && is_digits(parts[1]) && is_digits(parts[2]) {
        return parts[0].to_string();
    }
    if parts.len() >= 3 && is_digits(parts[parts.len() - 1]) && is_digits(parts[parts.len() - 2]) {
        let head = parts[..parts.len() - 2].join(":");
        if head.contains(':') || head.starts_with("tt") {
            return head;
        }
        return parts[..parts.len() - 1].join(":"); // npr. kitsu:123:5 -> kitsu:123
    }
    if parts.len() >= 2 && is_digits(parts[parts.len() - 1]) {
        return parts[..parts.len() - 1].join(":");
    }
    video_id.to_string()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub meta_id: String,
    pub type_: String,
    pub name: String,
    pub poster: Option<String>,
    pub video_id: String,
    pub label: Option<String>,
    pub pos: i64,
    pub dur: i64,
    pub ts: i64,
}

impl Entry {
    pub fn fraction(&self) -> f64 {
        if self.dur > 0 {
            (self.pos as f64 / self.dur as f64).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
    pub fn finished(&self) -> bool {
        is_finished(self.pos, self.dur)
    }
    pub fn to_json(&self) -> Value {
        json!({
            "m": self.meta_id, "t": self.type_, "n": self.name, "p": self.poster.clone().unwrap_or_default(),
            "v": self.video_id, "l": self.label.clone().unwrap_or_default(), "pos": self.pos, "dur": self.dur, "ts": self.ts,
        })
    }
    pub fn from_json(o: &Value) -> Option<Entry> {
        let m = jstr(o, "m")?;
        Some(Entry {
            type_: jstr(o, "t").unwrap_or_else(|| "movie".into()),
            name: jstr(o, "n").unwrap_or_else(|| m.clone()),
            poster: jstr(o, "p"),
            video_id: jstr(o, "v").unwrap_or_else(|| m.clone()),
            label: jstr(o, "l"),
            pos: jlong(o, "pos"),
            dur: jlong(o, "dur"),
            ts: jlong(o, "ts"),
            meta_id: m,
        })
    }
}

pub type EntryRef = Arc<Entry>;

#[derive(Default)]
struct St {
    loaded: bool,
    metas: IndexMap<String, EntryRef>,
    /// LRU (kao access-order LinkedHashMap)
    progress: IndexMap<String, [i64; 2]>,
    /// naslovi odgledani do kraja — ✓ na posteru
    done: IndexSet<String>,
    /// odgledan video -> naslov
    watched: IndexMap<String, String>,
    /// naslov -> kada je uklonjen iz "Nastavi gledanje"
    cw_removed: IndexMap<String, i64>,
    batch: u32,
    batch_dirty: bool,
}

impl St {
    fn pget(&mut self, video_id: &str) -> Option<[i64; 2]> {
        let i = self.progress.get_index_of(video_id)?;
        let last = self.progress.len() - 1;
        self.progress.move_index(i, last);
        Some(self.progress[last])
    }
    fn pset(&mut self, video_id: &str, v: [i64; 2]) {
        self.progress.shift_remove(video_id);
        self.progress.insert(video_id.to_string(), v);
    }
    fn mark(&mut self, video_id: &str, meta_id: &str) {
        self.watched.shift_remove(video_id);
        self.watched.insert(video_id.to_string(), meta_id.to_string());
    }
    fn put_meta(&mut self, e: EntryRef) {
        self.metas.shift_remove(&e.meta_id);
        self.cw_removed.shift_remove(&e.meta_id);
        self.metas.insert(e.meta_id.clone(), e);
    }
    fn drop_meta(&mut self, meta_id: &str) -> bool {
        if self.metas.shift_remove(meta_id).is_none() {
            return false;
        }
        self.cw_removed.shift_remove(meta_id);
        self.cw_removed.insert(meta_id.to_string(), now_ms());
        true
    }
    fn trim(&mut self) {
        while self.metas.len() > METAS_CAP {
            let oldest = self.metas.values().min_by_key(|x| x.ts).map(|e| e.meta_id.clone());
            match oldest {
                Some(k) => {
                    self.metas.shift_remove(&k);
                }
                None => break,
            }
        }
        if self.progress.len() > PROGRESS_CAP {
            let n = self.progress.len() - PROGRESS_CAP;
            self.progress.drain(..n);
        }
        if self.cw_removed.len() > REMOVED_CAP {
            let n = self.cw_removed.len() - REMOVED_CAP;
            self.cw_removed.drain(..n);
        }
    }
    fn serialize(&self) -> String {
        let mut o = serde_json::Map::new();
        o.insert("metas".into(), Value::Array(self.metas.values().map(|e| e.to_json()).collect()));
        o.insert("p".into(), Value::Object(self.progress.iter().map(|(k, v)| (k.clone(), json!([v[0], v[1]]))).collect()));
        o.insert("done".into(), Value::Array(self.done.iter().map(|d| Value::String(d.clone())).collect()));
        o.insert("w".into(), Value::Object(self.watched.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect()));
        o.insert("cr".into(), Value::Object(self.cw_removed.iter().map(|(k, v)| (k.clone(), json!(v))).collect()));
        Value::Object(o).to_string()
    }
}

type Listener = Arc<dyn Fn(bool) + Send + Sync>;

/// Snimak za sinhronizaciju: (Nastavi gledanje, odgledani videi po naslovu, ✓ naslovi,
/// uklonjeni iz Nastavi gledanje -> vreme).
pub struct SyncSnapshot {
    pub metas: IndexMap<String, EntryRef>,
    pub watched_by_meta: HashMap<String, HashSet<String>>,
    pub done: HashSet<String>,
    pub cw_removed: HashMap<String, i64>,
}

pub struct Library {
    file: PathBuf,
    st: Mutex<St>,
    io: SerialIo,
    listeners: Mutex<Vec<Listener>>,
    pub change_count: AtomicU64,
    // stanje fajla pri učitavanju (sinhronizacija tada ne veruje "nestalim" podacima)
    pub load_failed: AtomicBool,
    pub file_missing: AtomicBool,
    pub write_error: Arc<AtomicBool>,
}

impl Library {
    pub fn open() -> Arc<Library> {
        Self::open_at(paths::files_dir().join("library.json"))
    }

    pub fn open_at(file: PathBuf) -> Arc<Library> {
        let l = Arc::new(Library {
            file,
            st: Mutex::new(St::default()),
            io: SerialIo::new("library-io"),
            listeners: Mutex::new(vec![]),
            change_count: AtomicU64::new(0),
            load_failed: AtomicBool::new(false),
            file_missing: AtomicBool::new(false),
            write_error: Arc::new(AtomicBool::new(false)),
        });
        let w = Arc::downgrade(&l);
        l.io.submit(move || {
            if let Some(l) = w.upgrade() {
                let mut st = l.st.lock();
                l.ensure(&mut st);
            }
        });
        l
    }

    /// fn(soon): soon = izričita radnja korisnika (označavanje, uklanjanje), inače napredak gledanja.
    pub fn add_listener(&self, f: impl Fn(bool) + Send + Sync + 'static) {
        self.listeners.lock().push(Arc::new(f));
    }

    fn notify(&self, soon: bool) {
        let ls: Vec<_> = self.listeners.lock().clone();
        for f in ls {
            f(soon);
        }
    }

    fn ensure(&self, st: &mut St) {
        if st.loaded {
            return;
        }
        st.loaded = true;
        let o = match durable::read_json(&self.file) {
            Ok(None) => {
                self.file_missing.store(true, Ordering::SeqCst);
                return;
            }
            Ok(Some(o)) if o.is_object() => o,
            _ => {
                self.load_failed.store(true, Ordering::SeqCst);
                keep_bad_copy(&self.file);
                return;
            }
        };
        for e in map_objects(jarr(&o, "metas"), Entry::from_json) {
            st.metas.insert(e.meta_id.clone(), Arc::new(e));
        }
        for d in jarr(&o, "done").map(|a| a.as_slice()).unwrap_or(&[]) {
            if let Some(s) = d.as_str().filter(|s| !s.is_empty()) {
                st.done.insert(s.to_string());
            }
        }
        if let Some(p) = jobj(&o, "p") {
            for (k, a) in p {
                if let Some(a) = a.as_array() {
                    let g = |i: usize| a.get(i).and_then(|v| v.as_f64()).map(|f| f as i64).unwrap_or(0);
                    st.progress.insert(k.clone(), [g(0), g(1)]);
                }
            }
        }
        match jobj(&o, "w") {
            Some(w) => {
                for (k, m) in w {
                    if let Some(m) = m.as_str().filter(|m| !m.is_empty() && !k.is_empty()) {
                        st.watched.insert(k.clone(), m.to_string());
                    }
                }
            }
            None => Self::migrate_watched(st),
        }
        if let Some(cr) = jobj(&o, "cr") {
            for (k, t) in cr {
                if let (false, Some(t)) = (t.is_boolean(), t.as_f64()) {
                    st.cw_removed.insert(k.clone(), t as i64);
                }
            }
        }
    }

    /// Starija verzija je "odgledano" znala samo iz napretka: odatle se pravi skup odgledanih.
    fn migrate_watched(st: &mut St) {
        let known: HashSet<String> = st.metas.keys().cloned().chain(st.done.iter().cloned()).collect();
        let by_video: HashMap<String, String> = st.metas.values().map(|e| (e.video_id.clone(), e.meta_id.clone())).collect();
        let mut add = vec![];
        for (vid, [pos, dur]) in &st.progress {
            if is_finished(*pos, *dur) {
                let m = by_video.get(vid).cloned().unwrap_or_else(|| guess_meta_id(vid, &|x| known.contains(x)));
                add.push((vid.clone(), m));
            }
        }
        for (v, m) in add {
            st.watched.insert(v, m);
        }
    }

    fn commit(&self, st: &mut St) {
        st.trim();
        self.change_count.fetch_add(1, Ordering::SeqCst);
        if st.batch > 0 {
            st.batch_dirty = true;
            return;
        }
        self.submit_write(st.serialize());
    }

    fn submit_write(&self, s: String) {
        let (f, err) = (self.file.clone(), self.write_error.clone());
        self.io.submit(move || {
            err.store(!durable::write_atomic(&f, &s, false), Ordering::SeqCst);
        });
    }

    /// Više promena (sinhronizacija) -> jedan upis na kraju.
    pub fn begin_batch(&self) {
        self.st.lock().batch += 1;
    }

    pub fn end_batch(&self) {
        let mut st = self.st.lock();
        st.batch = st.batch.saturating_sub(1);
        if st.batch == 0 && st.batch_dirty {
            st.batch_dirty = false;
            let s = st.serialize();
            self.submit_write(s);
        }
    }

    fn locked(&self) -> parking_lot::MutexGuard<'_, St> {
        let mut st = self.st.lock();
        self.ensure(&mut st);
        st
    }

    // --- čitanje ---------------------------------------------------------------------------------

    pub fn continue_watching(&self) -> Vec<EntryRef> {
        let mut lst: Vec<EntryRef> = {
            let st = self.locked();
            st.metas.values().filter(|e| !(e.type_ == "movie" && e.finished()) && !st.done.contains(&e.meta_id)).cloned().collect()
        };
        lst.sort_by(|a, b| b.ts.cmp(&a.ts));
        lst.truncate(30);
        lst
    }

    /// [pozicija, trajanje] u ms ili None.
    pub fn progress(&self, video_id: &str) -> Option<[i64; 2]> {
        self.locked().pget(video_id)
    }

    /// Napredak više videa odjednom (lista epizoda) — jedno zaključavanje.
    pub fn progress_many(&self, ids: &[&str]) -> Vec<Option<[i64; 2]>> {
        let mut st = self.locked();
        ids.iter().map(|v| st.pget(v)).collect()
    }

    pub fn is_watched(&self, video_id: &str) -> bool {
        self.locked().watched.contains_key(video_id)
    }

    pub fn last_for(&self, meta_id: &str) -> Option<EntryRef> {
        self.locked().metas.get(meta_id).cloned()
    }

    pub fn is_done(&self, meta_id: &str) -> bool {
        self.locked().done.contains(meta_id)
    }

    /// Naslovi sa ikakvom istorijom gledanja: "Nastavi gledanje", bar jedan odgledan video ili
    /// zapamćena pozicija bilo kog videa (i delimično gledana epizoda serije uklonjene iz "Nastavi
    /// gledanje": id epizode "tt123:1:2" pripada naslovu "tt123").
    pub fn metas_with_history(&self) -> HashSet<String> {
        let st = self.locked();
        let mut out: HashSet<String> = st.metas.keys().cloned().chain(st.watched.values().cloned()).collect();
        let known: HashSet<String> = out.iter().cloned().chain(st.done.iter().cloned()).collect();
        for (k, [pos, _]) in &st.progress {
            if *pos > 0 {
                out.insert(k.clone());
                out.insert(guess_meta_id(k, &|x| known.contains(x)));
            }
        }
        out
    }

    pub fn sync_snapshot(&self) -> SyncSnapshot {
        let st = self.locked();
        let mut by_meta: HashMap<String, HashSet<String>> = HashMap::new();
        for (vid, mid) in &st.watched {
            by_meta.entry(mid.clone()).or_default().insert(vid.clone());
        }
        SyncSnapshot {
            metas: st.metas.clone(),
            watched_by_meta: by_meta,
            done: st.done.iter().cloned().collect(),
            cw_removed: st.cw_removed.iter().map(|(k, v)| (k.clone(), *v)).collect(),
        }
    }

    // --- promene iz aplikacije -------------------------------------------------------------------

    pub fn update(&self, e: Entry) {
        {
            let mut st = self.locked();
            let (vid, mid, pos, dur) = (e.video_id.clone(), e.meta_id.clone(), e.pos, e.dur);
            st.put_meta(Arc::new(e));
            st.pset(&vid, [pos, dur]);
            if is_finished(pos, dur) {
                st.mark(&vid, &mid);
            }
            self.commit(&mut st);
        }
        self.notify(false);
    }

    /// Ručno označavanje epizode/filma kao (ne)odgledanog.
    #[allow(clippy::too_many_arguments)]
    pub fn set_watched(&self, meta_id: &str, type_: &str, name: &str, poster: Option<String>, video_id: &str, label: Option<String>, watched: bool) {
        {
            let mut st = self.locked();
            if watched {
                st.pset(video_id, [1, 1]);
                st.put_meta(Arc::new(Entry {
                    meta_id: meta_id.into(),
                    type_: type_.into(),
                    name: name.into(),
                    poster,
                    video_id: video_id.into(),
                    label,
                    pos: 1,
                    dur: 1,
                    ts: now_ms(),
                }));
                st.mark(video_id, meta_id);
            } else {
                st.progress.shift_remove(video_id);
                st.watched.shift_remove(video_id);
                if st.metas.get(meta_id).map(|c| c.video_id == video_id).unwrap_or(false) {
                    st.drop_meta(meta_id);
                }
            }
            self.commit(&mut st);
        }
        self.notify(true);
    }

    /// Cela serija kao (ne)odgledana: sve izašle epizode dobijaju ✓ (ili se oznake brišu).
    pub fn mark_series(&self, m: &Meta, watched: bool) {
        let eps = m.released_episodes();
        {
            let mut st = self.locked();
            if watched {
                for v in &eps {
                    st.pset(&v.id, [1, 1]);
                    st.mark(&v.id, &m.id);
                }
                st.done.insert(m.id.clone());
                if let Some(last) = eps.last() {
                    st.put_meta(Arc::new(Entry {
                        meta_id: m.id.clone(),
                        type_: m.type_.clone(),
                        name: m.name.clone(),
                        poster: m.poster.clone(),
                        video_id: last.id.clone(),
                        label: Some(last.label()),
                        pos: 1,
                        dur: 1,
                        ts: now_ms(),
                    }));
                }
            } else {
                for v in &eps {
                    st.watched.shift_remove(&v.id);
                    if let Some([p, d]) = st.pget(&v.id) {
                        if is_finished(p, d) {
                            st.progress.shift_remove(&v.id);
                        }
                    }
                }
                st.done.shift_remove(&m.id);
                if let Some(e) = st.metas.get(&m.id).cloned() {
                    if st.pget(&e.video_id).is_none() {
                        st.drop_meta(&m.id);
                    }
                }
            }
            self.commit(&mut st);
        }
        self.notify(true);
    }

    /// Samo oznaka (kad lista epizoda nije dostupna, ili za film).
    pub fn set_done(&self, meta_id: &str, value: bool, notify: bool) {
        {
            let mut st = self.locked();
            if value {
                if !st.done.insert(meta_id.to_string()) {
                    return;
                }
            } else if !st.done.shift_remove(meta_id) {
                return;
            }
            self.commit(&mut st);
        }
        if notify {
            self.notify(false);
        }
    }

    /// Automatski ✓: sve izašle epizode (bez specijala) su odgledane. Vraća novo stanje.
    pub fn refresh_done(&self, m: &Meta, notify: bool) -> bool {
        let eps = m.released_episodes();
        let all_done = {
            let mut st = self.locked();
            let mut all = !eps.is_empty();
            for v in &eps {
                match st.pget(&v.id) {
                    Some([p, d]) if is_finished(p, d) => {}
                    _ => {
                        all = false;
                        break;
                    }
                }
            }
            all
        };
        self.set_done(&m.id, all_done, notify);
        all_done
    }

    /// Uklanjanje iz "Nastavi gledanje".
    pub fn remove(&self, meta_id: &str) {
        {
            let mut st = self.locked();
            if !st.drop_meta(meta_id) {
                return;
            }
            self.commit(&mut st);
        }
        self.notify(true);
    }

    // --- promene sa Stremio naloga (bez obaveštavanja sinhronizacije) ------------------------------

    /// Postavlja ili uklanja "Nastavi gledanje" za naslov. expected: stavka koju je sinhronizacija
    /// videla (Some(None) = nije je bilo) — ako se u međuvremenu promenila (npr. plejer upravo upisao
    /// poziciju), ne dira se.
    pub fn apply_cw(&self, meta_id: &str, e: Option<Entry>, expected: Option<Option<&EntryRef>>) -> bool {
        let mut st = self.locked();
        if let Some(exp) = expected {
            let cur = st.metas.get(meta_id);
            let same = match (cur, exp) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            };
            if !same {
                return false;
            }
        }
        match e {
            None => {
                if !st.drop_meta(meta_id) {
                    return true;
                }
            }
            Some(e) => {
                let (vid, pos, dur) = (e.video_id.clone(), e.pos, e.dur);
                st.put_meta(Arc::new(e));
                if pos > 1 {
                    // Stremio pokazivač na sledeću epizodu (1 ms) nije stvarni napredak
                    st.pset(&vid, [pos, dur]);
                }
            }
        }
        self.commit(&mut st);
        true
    }

    /// Označava videe kao (ne)odgledane; delimično gledan video zadržava svoju poziciju.
    pub fn apply_watched(&self, meta_id: &str, add: &[String], remove: &[String]) {
        if add.is_empty() && remove.is_empty() {
            return;
        }
        let mut st = self.locked();
        for v in add {
            st.mark(v, meta_id);
            if !st.progress.contains_key(v) {
                st.progress.insert(v.clone(), [1, 1]);
            }
        }
        for v in remove {
            st.watched.shift_remove(v);
            if let Some([p, d]) = st.progress.get(v).copied() {
                if is_finished(p, d) {
                    st.progress.shift_remove(v);
                }
            }
        }
        self.commit(&mut st);
    }

    /// Sačeka da se upiše sve; false ako upis nije uspeo ili nije stigao.
    pub fn flush(&self, timeout_s: f64) -> bool {
        self.io.flush(std::time::Duration::from_secs_f64(timeout_s)) && !self.write_error.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guess() {
        let none = |_: &str| false;
        assert_eq!(guess_meta_id("tt123:1:2", &none), "tt123");
        assert_eq!(guess_meta_id("kitsu:123:5", &none), "kitsu:123");
        assert_eq!(guess_meta_id("a:b:1:2", &none), "a:b");
        assert_eq!(guess_meta_id("tt9", &none), "tt9");
        assert_eq!(guess_meta_id("x:7", &none), "x");
        let k = |s: &str| s == "yt:abc";
        assert_eq!(guess_meta_id("yt:abc:vid", &k), "yt:abc");
    }

    #[test]
    fn roundtrip() {
        let d = std::env::temp_dir().join(format!("lumo-lib-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("library.json");
        let _ = std::fs::remove_file(&f);
        let l = Library::open_at(f.clone());
        l.update(Entry { meta_id: "tt1".into(), type_: "series".into(), name: "S".into(), poster: None, video_id: "tt1:1:1".into(), label: None, pos: 95, dur: 100, ts: 5 });
        assert!(l.is_watched("tt1:1:1"));
        assert!(l.flush(5.0));
        let l2 = Library::open_at(f);
        assert_eq!(l2.progress("tt1:1:1"), Some([95, 100]));
        assert_eq!(l2.continue_watching().len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
