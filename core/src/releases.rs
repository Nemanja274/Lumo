//! Kalendar epizoda (isto kao Releases.kt): datumi izlaska epizoda serija sa Moje liste.
//!
//! Epizode svake serije (od pre godinu dana pa nadalje) čuvaju se u releases.json i osvežavaju se
//! posle 12 sati, pa se kalendar otvara odmah i radi i bez interneta.

use crate::addon::Meta;
use crate::durable::{self, keep_bad_copy, now_ms};
use crate::paths;
use crate::watchlist::Item;
use chrono::{Datelike, NaiveDate};
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

pub const TTL_MS: i64 = 12 * 3600 * 1000;
/// neuspelo učitavanje: ponovo tek posle pola sata
pub const RETRY_MS: i64 = 30 * 60 * 1000;
pub const KEEP_PAST_DAYS: i64 = 400;

pub const MONTHS: [&str; 12] = ["Januar", "Februar", "Mart", "April", "Maj", "Jun", "Jul", "Avgust", "Septembar", "Oktobar", "Novembar", "Decembar"];
pub const MONTHS_EN: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
pub const MONTHS_GEN: [&str; 12] = ["januara", "februara", "marta", "aprila", "maja", "juna", "jula", "avgusta", "septembra", "oktobra", "novembra", "decembra"];
pub const WEEKDAYS: [&str; 7] = ["Ponedeljak", "Utorak", "Sreda", "Četvrtak", "Petak", "Subota", "Nedelja"];
pub const WEEKDAYS_EN: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
pub const WEEKDAYS_SHORT: [&str; 7] = ["Pon", "Uto", "Sre", "Čet", "Pet", "Sub", "Ned"];
pub const WEEKDAYS_SHORT_EN: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

pub fn months() -> [&'static str; 12] {
    if crate::i18n::is_sr() { MONTHS } else { MONTHS_EN }
}
pub fn weekdays_short() -> [&'static str; 7] {
    if crate::i18n::is_sr() { WEEKDAYS_SHORT } else { WEEKDAYS_SHORT_EN }
}

pub fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

/// Dan izlaska po lokalnom vremenu ("2026-11-14T02:00:00.000Z" -> 14. 11. ili 13. 11. zavisno od zone).
pub fn local_date(released: Option<&str>) -> Option<NaiveDate> {
    let r = released?;
    if r.len() < 10 || !r.is_char_boundary(10) {
        return None;
    }
    let day = || NaiveDate::parse_from_str(&r[..10], "%Y-%m-%d").ok();
    if r.len() <= 10 || !r.contains('T') {
        return day();
    }
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(r) {
        return Some(d.with_timezone(&chrono::Local).date_naive());
    }
    // bez zone (ili neobičan oblik): smatra se UTC
    for f in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"] {
        if let Ok(n) = chrono::NaiveDateTime::parse_from_str(r.trim_end_matches('Z'), f) {
            return Some(n.and_utc().with_timezone(&chrono::Local).date_naive());
        }
    }
    day()
}

pub fn day_label(d: NaiveDate) -> String {
    let wd = d.weekday().num_days_from_monday() as usize;
    let m = d.month0() as usize;
    if crate::i18n::is_sr() {
        format!("{}, {}. {}", WEEKDAYS[wd], d.day(), MONTHS_GEN[m])
    } else {
        format!("{}, {} {}", WEEKDAYS_EN[wd], MONTHS_EN[m], d.day())
    }
}

pub struct Releases {
    file: PathBuf,
    st: Mutex<(bool, IndexMap<String, Value>)>,
    pub change_count: AtomicU64,
}

impl Default for Releases {
    fn default() -> Self {
        Self::open()
    }
}

impl Releases {
    pub fn open() -> Releases {
        Self::open_at(paths::files_dir().join("releases.json"))
    }
    pub fn open_at(file: PathBuf) -> Releases {
        Releases { file, st: Mutex::new((false, IndexMap::new())), change_count: AtomicU64::new(0) }
    }

    fn ensure(&self, st: &mut (bool, IndexMap<String, Value>)) {
        if st.0 {
            return;
        }
        st.0 = true;
        match durable::read_json(&self.file) {
            Ok(None) => {}
            Ok(Some(o)) => {
                if let Some(s) = o.get("series").and_then(|s| s.as_object()) {
                    for (k, v) in s {
                        if v.get("e").map(|e| e.is_array()).unwrap_or(false) {
                            st.1.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
            Err(()) => keep_bad_copy(&self.file),
        }
    }

    fn save(&self, series: &IndexMap<String, Value>) {
        let o = json!({"v": 1, "series": Value::Object(series.iter().map(|(k, v)| (k.clone(), v.clone())).collect())});
        durable::write_atomic(&self.file, &o.to_string(), false);
    }

    pub fn entries(&self) -> IndexMap<String, Value> {
        let mut st = self.st.lock();
        self.ensure(&mut st);
        st.1.clone()
    }

    /// Stavke Moje liste čije epizode treba (ponovo) učitati.
    pub fn stale(&self, items: &[Item], force: bool) -> Vec<Item> {
        let now = now_ms();
        let mut st = self.st.lock();
        self.ensure(&mut st);
        let mut out = vec![];
        for it in items {
            match st.1.get(&it.id) {
                None => out.push(it.clone()),
                Some(_) if force => out.push(it.clone()),
                Some(e) => {
                    let f = durable::jlong(e, "f");
                    let t = durable::jlong(e, "t");
                    if now - f < RETRY_MS {
                        continue; // nedavno neuspelo učitavanje
                    }
                    if now - t > TTL_MS {
                        out.push(it.clone());
                    }
                }
            }
        }
        out
    }

    /// results: (stavka, Meta ili None). Uklanja serije kojih više nema na listi. Vraća broj promena.
    pub fn store(&self, results: &[(Item, Option<&Meta>)], keep_ids: &HashSet<String>) -> usize {
        let now = now_ms();
        let cutoff = (today() - chrono::Duration::days(KEEP_PAST_DAYS)).format("%Y-%m-%d").to_string();
        let mut changed = 0;
        let mut st = self.st.lock();
        self.ensure(&mut st);
        for (it, meta) in results {
            match meta {
                None => {
                    if let Some(old) = st.1.get_mut(&it.id) {
                        old["f"] = json!(now); // zadržava stare datume, ali ne pokušava odmah ponovo
                    } else {
                        st.1.insert(
                            it.id.clone(),
                            json!({"t": 0, "f": now, "n": it.name, "p": it.poster.clone().unwrap_or_default(), "ty": it.type_,
                                   "src": it.source.clone().unwrap_or_default(), "e": []}),
                        );
                    }
                    changed += 1;
                }
                Some(meta) => {
                    let mut eps = vec![];
                    for v in &meta.videos {
                        let Some(r) = v.released.as_deref() else { continue };
                        if r.len() < 10 || !r.is_char_boundary(10) || &r[..10] < cutoff.as_str() {
                            continue;
                        }
                        eps.push(json!([v.id, v.season.unwrap_or(-1), v.episode.unwrap_or(-1), v.title, r]));
                    }
                    let name = if meta.name.is_empty() { it.name.clone() } else { meta.name.clone() };
                    let poster = meta.poster.clone().or_else(|| it.poster.clone()).unwrap_or_default();
                    let ty = if meta.type_.is_empty() { it.type_.clone() } else { meta.type_.clone() };
                    st.1.insert(
                        it.id.clone(),
                        json!({"t": now, "n": name, "p": poster, "ty": ty, "src": it.source.clone().unwrap_or_default(), "e": eps}),
                    );
                    changed += 1;
                }
            }
        }
        let gone: Vec<String> = st.1.keys().filter(|k| !keep_ids.contains(*k)).cloned().collect();
        for k in gone {
            st.1.shift_remove(&k);
            changed += 1;
        }
        if changed > 0 {
            self.change_count.fetch_add(1, Ordering::SeqCst);
            self.save(&st.1);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dates() {
        let _g = crate::i18n::TEST_LOCK.lock().unwrap();
        assert_eq!(local_date(Some("2026-11-14")), NaiveDate::from_ymd_opt(2026, 11, 14));
        assert!(local_date(Some("2026-11-14T12:00:00.000Z")).is_some());
        assert!(local_date(Some("2026-11-14T12:00:00")).is_some());
        assert_eq!(local_date(Some("bad")), None);
        crate::i18n::set_lang("en");
        assert_eq!(day_label(NaiveDate::from_ymd_opt(2026, 12, 7).unwrap()), "Monday, December 7");
        crate::i18n::set_lang("sr");
        assert_eq!(day_label(NaiveDate::from_ymd_opt(2026, 12, 7).unwrap()), "Ponedeljak, 7. decembra");
        crate::i18n::set_lang("en");
    }
}
