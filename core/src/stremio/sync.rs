//! Dvosmerna sinhronizacija sa Stremio nalogom: Moja lista, "Nastavi gledanje" i odgledane
//! epizode/filmovi (isto kao sync.py / StremioSync.kt).
//!
//! Stremio čuva biblioteku kao stavke (libraryItem) sa vremenom izmene; aplikacije ih menjaju i
//! šalju (datastorePut) ili preuzimaju novije (datastoreMeta + datastoreGet) — isto radi i Lumo.
//!
//! Spajanje je trostrano i po delovima (članstvo u listi / dokle si stigao / odgledane epizode):
//! za svaku stavku pamti se poslednje stanje sa servera ("base") i poslednje stanje u Lumo-u ("snap").
//! - promenilo se samo u Lumo-u  -> šalje se na Stremio,
//! - promenilo se samo na Stremio-u -> upisuje se u Lumo,
//! - promenilo se na obe strane -> lista i odgledano: važi Lumo; dokle si stigao: novije gledanje.
//!
//! Lozinka se ne čuva: posle prijave ostaje samo ključ sesije (authKey), kao u Stremio aplikaciji.

use super::api::{self, StremioError};
use super::bitfield;
use crate::addon::Meta;
use crate::durable::{self, now_ms};
use crate::library::{is_finished, Entry, Library, SyncSnapshot};
use crate::paths;
use crate::watchlist::{Item, Watchlist};
use parking_lot::{Condvar, Mutex};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// naslov čija lista epizoda nije dostupna/usklađena: ponovni pokušaj posle 6 h
pub const META_RETRY_S: f64 = 6.0 * 3600.0;
// Više naslova odjednom skinutih sa liste / sa ✓ nego što korisnik stigne između dve sinhronizacije
// (više od MASS_LIMIT, ili bar MASS_MIN i više od MASS_SHARE poznatih): verovatno su lokalni podaci
// izgubljeni — tada se ne briše ništa na Stremio-u, već se spaja kao pri prvoj prijavi.
pub const MASS_LIMIT: usize = 25;
pub const MASS_MIN: usize = 5;
pub const MASS_SHARE: f64 = 0.4;

pub const PERIOD_S: f64 = 600.0; // redovno (promene sa drugih uređaja)
pub const PLAYBACK_DELAY_S: f64 = 300.0; // napredak gledanja: najviše na 5 min (i odmah po izlasku iz plejera)
pub const ACTION_DELAY_S: f64 = 5.0; // izričita radnja (lista, ✓)
pub const MAX_META: usize = 250; // najviše učitanih lista epizoda po prolazu

fn log(msg: impl AsRef<str>) {
    if std::env::var_os("LUMO_DEBUG").is_some() {
        eprintln!("[stremio] {}", msg.as_ref());
    }
}

fn now_s() -> f64 {
    now_ms() as f64 / 1000.0
}

pub fn iso(ms: i64) -> String {
    let d = chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default();
    d.format("%Y-%m-%dT%H:%M:%S.%3fZ").to_string()
}

/// ISO 8601 (Stremio) -> ms; 0 ako nema/neispravno.
pub fn parse_ts(s: Option<&Value>) -> i64 {
    match s {
        Some(Value::String(s)) => bitfield::released_ms(Some(s)).unwrap_or(0),
        _ => 0,
    }
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
}

/// "S1 E3" iz id-ja epizode (tt0903747:1:3) kad lista epizoda nije učitana.
pub fn episode_label(meta_id: &str, video_id: &str) -> Option<String> {
    let rest = video_id.strip_prefix(meta_id)?.strip_prefix(':')?;
    let p: Vec<&str> = rest.split(':').collect();
    let n = |s: &str| s.parse::<u64>().ok();
    if p.len() == 2 && is_digits(p[0]) && is_digits(p[1]) {
        return Some(format!("S{} E{}", n(p[0])?, n(p[1])?));
    }
    if p.len() == 1 && is_digits(p[0]) {
        return Some(format!("E{}", n(p[0])?));
    }
    None
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn nonempty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(String::from)
}

// =================================================================================================
// nalog (ključ sesije) i skladište sinhronizacije

/// stremio.json u podešavanjima: authKey + e-mail (bez lozinke), vreme i ishod poslednje sinhronizacije.
#[derive(Debug, Clone, Default)]
pub struct Account {
    file: PathBuf,
    pub auth_key: Option<String>,
    pub email: Option<String>,
    pub last_sync: i64,
    pub last_error: Option<String>,
}

impl Account {
    pub fn load() -> Account {
        let file = paths::config_dir().join("stremio.json");
        let mut a = Account { file, ..Default::default() };
        if let Ok(Some(o)) = durable::read_json(&a.file) {
            a.auth_key = nonempty_str(o.get("authKey"));
            a.email = nonempty_str(o.get("email"));
            a.last_sync = durable::jlong(&o, "lastSync");
            a.last_error = nonempty_str(o.get("lastError"));
        }
        a
    }

    pub fn save(&self) {
        if let Some(p) = self.file.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        if self.auth_key.is_none() && self.last_error.as_deref().unwrap_or("").is_empty() {
            let _ = std::fs::remove_file(&self.file);
            return;
        }
        let o = json!({
            "authKey": self.auth_key.clone().unwrap_or_default(), "email": self.email.clone().unwrap_or_default(),
            "lastSync": self.last_sync, "lastError": self.last_error.clone().unwrap_or_default(),
        });
        // fajl sadrži ključ sesije: samo za korisnika (0600)
        durable::write_atomic(&self.file, &o.to_string(), true);
    }
}

pub type Cw = (String, i64, i64, i64);

/// Stanje jedne stavke u Lumo-u (samo ono što se sinhronizuje).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    pub in_list: bool,
    /// (video_id, pozicija ms, trajanje ms, vreme ms)
    pub cw: Option<Cw>,
    /// odgledane epizode (serije)
    pub watched: BTreeSet<String>,
    pub movie_watched: bool,
}

fn py_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        Value::Bool(b) => Some(*b as i64),
        _ => None,
    }
}

impl Facts {
    pub fn to_json(&self) -> Value {
        json!({
            "l": self.in_list,
            "c": self.cw.as_ref().map(|c| json!([c.0, c.1, c.2, c.3])),
            "w": self.watched.iter().collect::<Vec<_>>(),
            "m": self.movie_watched,
        })
    }
    pub fn from_json(o: Option<&Value>) -> Facts {
        let Some(o) = o.filter(|o| o.is_object()) else { return Facts::default() };
        let cw = match o.get("c") {
            Some(Value::Array(c)) if c.len() == 4 => {
                let id = match &c[0] {
                    Value::String(s) => Some(s.clone()),
                    Value::Null => Some("None".to_string()),
                    other => Some(other.to_string()),
                };
                match (id, py_int(&c[1]), py_int(&c[2]), py_int(&c[3])) {
                    (Some(a), Some(b), Some(c2), Some(d)) => Some((a, b, c2, d)),
                    _ => None,
                }
            }
            _ => None,
        };
        let watched = o
            .get("w")
            .and_then(|w| w.as_array())
            .map(|a| a.iter().map(|x| x.as_str().map(String::from).unwrap_or_else(|| x.to_string())).collect())
            .unwrap_or_default();
        Facts { in_list: truthy(o.get("l")), cw, watched, movie_watched: truthy(o.get("m")) }
    }
}

/// stremio_sync.json: po stavci poslednje stanje sa servera (base), u Lumo-u (snap) i vreme izmene
/// na serveru (rm, ms — tačno kako ga vraća datastoreMeta; promena = drugačija vrednost).
pub struct Store {
    file: PathBuf,
    pub items: Map<String, Value>,
    /// nalog kom stanje pripada (e-mail)
    pub account: String,
}

impl Store {
    pub fn load() -> Store {
        let file = paths::config_dir().join("stremio_sync.json");
        let mut s = Store { file, items: Map::new(), account: String::new() };
        if let Ok(Some(o)) = durable::read_json(&s.file) {
            if let Some(Value::Object(m)) = o.get("items") {
                s.items = m.clone();
            }
            s.account = match o.get("account") {
                Some(Value::String(a)) => a.clone(),
                _ => String::new(),
            };
        }
        s
    }
    pub fn base(&self, id: &str) -> Option<&Value> {
        self.items.get(id)?.get("base").filter(|b| b.is_object())
    }
    pub fn snap(&self, id: &str) -> Facts {
        match self.items.get(id) {
            Some(e) if e.is_object() => Facts::from_json(e.get("snap")),
            _ => Facts::default(),
        }
    }
    pub fn rm(&self, id: &str) -> i64 {
        match self.items.get(id).and_then(|e| e.get("rm")) {
            Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(0),
            _ => 0,
        }
    }
    /// Deo stavke (odgledane epizode) čeka listu epizoda: ponovo se preuzima kad istekne pauza.
    pub fn retry(&self, id: &str) -> bool {
        truthy(self.items.get(id).and_then(|e| e.get("retry")))
    }
    pub fn put(&mut self, id: &str, base: Option<Value>, snap: &Facts, rm: i64, retry: bool) {
        let mut e = json!({"base": base.unwrap_or(Value::Null), "snap": snap.to_json(), "rm": rm});
        if retry {
            e["retry"] = Value::Bool(true);
        }
        self.items.insert(id.to_string(), e);
    }
    /// Da li je pri poslednjoj sinhronizaciji Lumo imao išta u listi ("list") ili istoriji ("history").
    pub fn has_local(&self, part: &str) -> bool {
        self.items.values().any(|e| {
            let Some(sn) = e.get("snap").filter(|s| s.is_object()) else { return false };
            match part {
                "list" => truthy(sn.get("l")),
                "history" => truthy(sn.get("w")) || truthy(sn.get("m")) || truthy(sn.get("c")),
                _ => false,
            }
        })
    }
    pub fn save(&self) -> bool {
        if let Some(p) = self.file.parent() {
            if std::fs::create_dir_all(p).is_err() {
                return false;
            }
        }
        let o = json!({"account": self.account, "items": Value::Object(self.items.clone())});
        durable::write_atomic(&self.file, &o.to_string(), true)
    }
    pub fn clear(&mut self) {
        self.items = Map::new();
        let _ = std::fs::remove_file(&self.file);
    }
}

// =================================================================================================
// Stremio stavka

fn num_v(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => {
            let f = n.as_f64().unwrap_or(0.0);
            if f > 0.0 {
                n.as_i64().unwrap_or(f as i64)
            } else {
                0
            }
        }
        _ => 0,
    }
}

fn st_of(item: Option<&Value>) -> Option<&Map<String, Value>> {
    item?.get("state")?.as_object()
}

fn snum(item: Option<&Value>, k: &str) -> i64 {
    num_v(st_of(item).and_then(|s| s.get(k)))
}

const COUNTERS: [&str; 6] = ["timeWatched", "timeOffset", "overallTimeWatched", "timesWatched", "flaggedWatched", "duration"];

/// "state" stavke (napravi ako ga nema), sa brojačima kao nenegativnim celim brojevima.
fn state(item: &mut Value) -> &mut Map<String, Value> {
    if !item.get("state").map(|s| s.is_object()).unwrap_or(false) {
        item["state"] = json!({});
    }
    let st = item["state"].as_object_mut().unwrap();
    for k in COUNTERS {
        let ok = matches!(st.get(k), Some(Value::Number(n)) if n.as_u64().is_some());
        if !ok {
            let v = num_v(st.get(k));
            st.insert(k.to_string(), json!(v));
        }
    }
    st
}

pub fn item_in_list(item: Option<&Value>) -> bool {
    match item {
        Some(i) if truthy(Some(i)) => !truthy(i.get("removed")) && !truthy(i.get("temp")),
        _ => false,
    }
}

/// (video_id, timeOffset, duration, lastWatched ms) ako je u "Nastavi gledanje" na Stremio-u
/// (kao LibraryItem::is_in_continue_watching).
pub fn item_cw(item: Option<&Value>) -> Option<Cw> {
    let it = item.filter(|i| truthy(Some(i)))?;
    if it.get("type").and_then(|t| t.as_str()) == Some("other") {
        return None;
    }
    let off = snum(item, "timeOffset");
    if off <= 0 || (truthy(it.get("removed")) && !truthy(it.get("temp"))) {
        return None;
    }
    let st = st_of(item);
    let vid = nonempty_str(st.and_then(|s| s.get("video_id"))).unwrap_or_else(|| it.get("_id").and_then(|v| v.as_str()).unwrap_or("").to_string());
    Some((vid, off, snum(item, "duration"), parse_ts(st.and_then(|s| s.get("lastWatched")))))
}

pub fn item_watched_raw(item: Option<&Value>) -> Option<String> {
    nonempty_str(st_of(item.filter(|i| truthy(Some(i))))?.get("watched"))
}

pub fn item_movie_watched(item: Option<&Value>) -> bool {
    item.map(|i| truthy(Some(i))).unwrap_or(false) && snum(item, "timesWatched") > 0
}

fn cw_key(cw: &Option<Cw>) -> Option<(&str, i64, i64)> {
    cw.as_ref().map(|c| (c.0.as_str(), c.1, c.2))
}

/// Nova stavka kao LibraryItem iz stremio-core (van biblioteke dok se ne doda).
pub fn new_item(id: &str, type_: &str, name: &str, poster: Option<&str>, now: i64) -> Value {
    json!({
        "_id": id, "name": if name.is_empty() { id } else { name }, "type": if type_.is_empty() { "movie" } else { type_ },
        "poster": poster.filter(|p| p.starts_with("http")), "posterShape": "poster",
        "removed": true, "temp": true, "_ctime": iso(now), "_mtime": iso(now),
        "state": {"lastWatched": null, "timeWatched": 0, "timeOffset": 0, "overallTimeWatched": 0,
                  "timesWatched": 0, "flaggedWatched": 0, "duration": 0, "video_id": null, "watched": null,
                  "noNotif": false},
        "behaviorHints": {"defaultVideoId": null, "featuredVideoId": null, "hasScheduledVideos": false},
    })
}

/// Za poređenje sadržaja: 5000.0 i 5000 su isto (kao u Android verziji).
fn canon(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), canon(x))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(canon).collect()),
        Value::Number(n) if n.is_f64() => {
            let f = n.as_f64().unwrap_or(0.0);
            if f.fract() == 0.0 && f.abs() < 1e15 {
                json!(f as i64)
            } else {
                v.clone()
            }
        }
        _ => v.clone(),
    }
}

fn same_item(a: &Value, b: &Value) -> bool {
    let strip = |v: &Value| {
        let mut x = canon(v);
        if let Some(m) = x.as_object_mut() {
            m.shift_remove("_mtime");
        }
        x
    };
    // poređenje mapa ne zavisi od redosleda ključeva
    strip(a) == strip(b)
}

/// Kao MetaItem::next_video u Stremio-u: sledeći po Stremio redosledu, bez prelaska na specijale,
/// samo već izašle epizode.
pub fn next_video<'a>(meta: &'a Meta, video_id: &str, now: i64) -> Option<&'a crate::addon::Video> {
    let vids = bitfield::stremio_sorted(&meta.videos);
    let i = vids.iter().position(|v| v.id == video_id)?;
    let nxt = *vids.get(i + 1)?;
    let cur_s = vids[i].sinfo.map(|s| s.0).unwrap_or(0);
    let nxt_s = nxt.sinfo.map(|s| s.0).unwrap_or(0);
    let rel = bitfield::released_ms(nxt.released.as_deref());
    if (nxt_s != 0 || cur_s == nxt_s) && rel.map(|r| r <= now).unwrap_or(true) {
        return Some(nxt);
    }
    None
}

fn destructive(snap: &Facts, now: &Facts) -> bool {
    (snap.in_list && !now.in_list) || !snap.watched.is_subset(&now.watched) || (snap.movie_watched && !now.movie_watched)
}

fn guess_type(id: &str, vids: Option<&HashSet<String>>) -> String {
    let Some(vids) = vids.filter(|v| !v.is_empty()) else { return String::new() };
    let pre = format!("{id}:");
    if vids.iter().any(|v| v != id && v.starts_with(&pre)) {
        "series".into()
    } else {
        "movie".into()
    }
}

// =================================================================================================

#[derive(Debug, Clone, Default)]
pub struct SyncResult {
    pub pulled: usize,
    pub pushed: usize,
    pub changed_local: usize,
    pub deferred: usize,
    /// ostalo je posla za sledeći prolaz (velika biblioteka ide u delovima)
    pub more: bool,
    /// lokalni podaci su vraćeni sa naloga (izgubljeni/oštećeni fajlovi)
    pub restored: usize,
    pub error: Option<String>,
}

impl SyncResult {
    pub fn err(e: &str) -> SyncResult {
        SyncResult { error: Some(e.into()), ..Default::default() }
    }
    pub fn text(&self) -> String {
        use crate::i18n::tr;
        if let Some(e) = &self.error {
            return format!("Stremio: {e}");
        }
        if self.changed_local == 0 && self.pushed == 0 {
            return tr("Stremio: everything is up to date", "Stremio: sve je usklađeno").into();
        }
        let mut parts = vec![];
        if self.changed_local > 0 {
            parts.push(format!("{}: {}", tr("from Stremio", "sa Stremio-a"), self.changed_local));
        }
        if self.pushed > 0 {
            parts.push(format!("{}: {}", tr("to Stremio", "na Stremio"), self.pushed));
        }
        format!("{} ({})", tr("Stremio synced", "Stremio sinhronizovan"), parts.join(", "))
    }
}

type Info = (String, String, Option<String>);
pub type MetaLoader = Box<dyn Fn(&str, &str) -> Option<Arc<Meta>> + Send + Sync>;

struct Pass<'a> {
    store: &'a mut Store,
    off: i64,
}

/// Jedna instanca po aplikaciji. sync() je blokirajući (pozadinska nit); prolazi se ne preklapaju.
pub struct StremioSync {
    library: Arc<Library>,
    watchlist: Arc<Watchlist>,
    meta_loader: MetaLoader,
    on_applied: Mutex<Option<Box<dyn Fn(&SyncResult) + Send + Sync>>>,
    pub account: Mutex<Account>,
    store: Mutex<Option<Store>>,
    pass: Mutex<()>,
    timer: Mutex<Option<Instant>>,
    timer_cv: Condvar,
    dirty: AtomicBool,
    meta_fail: Mutex<HashMap<String, f64>>,
    off: AtomicI64,
    stopped: AtomicBool,
    running: AtomicBool,
    passes: AtomicUsize,
}

impl StremioSync {
    pub fn new(library: Arc<Library>, watchlist: Arc<Watchlist>, meta_loader: MetaLoader) -> Arc<StremioSync> {
        let s = Arc::new(StremioSync {
            library: library.clone(),
            watchlist: watchlist.clone(),
            meta_loader,
            on_applied: Mutex::new(None),
            account: Mutex::new(Account::load()),
            store: Mutex::new(None),
            pass: Mutex::new(()),
            timer: Mutex::new(None),
            timer_cv: Condvar::new(),
            dirty: AtomicBool::new(false),
            meta_fail: Mutex::new(HashMap::new()),
            off: AtomicI64::new(0),
            stopped: AtomicBool::new(false),
            running: AtomicBool::new(false),
            passes: AtomicUsize::new(0),
        });
        let w = Arc::downgrade(&s);
        library.add_listener(move |soon| {
            if let Some(s) = w.upgrade() {
                s.local_changed(soon)
            }
        });
        let w = Arc::downgrade(&s);
        watchlist.add_listener(move |soon| {
            if let Some(s) = w.upgrade() {
                s.local_changed(soon)
            }
        });
        let w = Arc::downgrade(&s);
        let _ = std::thread::Builder::new().name("stremio-timer".into()).spawn(move || Self::timer_loop(w));
        s
    }

    pub fn set_on_applied(&self, f: impl Fn(&SyncResult) + Send + Sync + 'static) {
        *self.on_applied.lock() = Some(Box::new(f));
    }

    // --- nalog ---------------------------------------------------------------------------------

    pub fn logged_in(&self) -> bool {
        self.account.lock().auth_key.is_some()
    }
    pub fn auth_key(&self) -> Option<String> {
        self.account.lock().auth_key.clone()
    }
    pub fn email(&self) -> Option<String> {
        self.account.lock().email.clone()
    }
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn start(&self) {
        if self.logged_in() {
            self.request_sync(3.0);
        }
    }

    /// Samo prijava (brzo); sinhronizacija posle toga. Vraća e-mail naloga.
    pub fn connect(&self, email: &str, password: &str) -> Result<String, StremioError> {
        let (key, mail) = api::login(email, password)?;
        let _g = self.pass.lock();
        {
            let mut a = self.account.lock();
            a.auth_key = Some(key);
            a.email = Some(mail.clone());
            a.last_sync = 0;
            a.last_error = None;
            a.save();
        }
        let mut store = Store::load();
        if store.account.to_lowercase() != mail.to_lowercase() {
            // drugi (ili prvi) nalog: prvo spajanje kreće od početka; isti nalog nastavlja odakle je stao
            store.clear();
            store.account = mail.clone();
        }
        *self.store.lock() = Some(store);
        self.meta_fail.lock().clear();
        Ok(mail)
    }

    /// Lista i istorija ostaju u Lumo-u; stanje sinhronizacije ostaje za ponovnu prijavu na isti nalog.
    pub fn logout(&self) {
        let key = self.auth_key();
        self.cancel_timer();
        {
            let _g = self.pass.lock();
            let mut a = self.account.lock();
            a.auth_key = None;
            a.email = None;
            a.last_error = None;
            a.last_sync = 0;
            a.save();
            *self.store.lock() = None;
        }
        if let Some(k) = key {
            let _ = api::logout(&k); // sesija se lokalno zaboravlja u svakom slučaju
        }
    }

    pub fn status_text(&self) -> String {
        use crate::i18n::tr;
        if self.is_running() {
            return tr("Syncing…", "Sinhronizacija u toku…").into();
        }
        let a = self.account.lock();
        if let Some(e) = &a.last_error {
            return format!("{}: {e}", tr("Error", "Greška"));
        }
        if a.auth_key.is_none() {
            return String::new();
        }
        if a.last_sync <= 0 {
            return tr("Not synced yet", "Još nije sinhronizovano").into();
        }
        let mins = (now_ms() - a.last_sync) / 60000;
        if mins < 1 {
            return tr("Synced just now", "Sinhronizovano upravo sada").into();
        }
        if mins < 60 {
            return if crate::i18n::is_sr() { format!("Sinhronizovano pre {mins} min") } else { format!("Synced {mins} min ago") };
        }
        let h = mins / 60;
        if h < 48 {
            if crate::i18n::is_sr() { format!("Sinhronizovano pre {h} h") } else { format!("Synced {h} h ago") }
        } else {
            tr("Synced several days ago", "Sinhronizovano pre više dana").into()
        }
    }

    // --- zakazivanje ---------------------------------------------------------------------------

    /// Sinhronizacija za delay_s sekundi (raniji zahtev ima prednost).
    pub fn request_sync(&self, delay_s: f64) {
        if !self.logged_in() || self.stopped.load(Ordering::SeqCst) {
            return;
        }
        let at = Instant::now() + Duration::from_secs_f64(delay_s.max(0.0));
        let mut t = self.timer.lock();
        if let Some(cur) = *t {
            if cur <= at {
                return;
            }
        }
        *t = Some(at);
        self.timer_cv.notify_all();
    }

    pub fn cancel_timer(&self) {
        *self.timer.lock() = None;
        self.timer_cv.notify_all();
    }

    fn timer_loop(w: Weak<StremioSync>) {
        loop {
            let Some(s) = w.upgrade() else { return };
            let fire = {
                let mut t = s.timer.lock();
                match *t {
                    None => {
                        s.timer_cv.wait_for(&mut t, Duration::from_secs(30));
                        false
                    }
                    Some(at) => {
                        let now = Instant::now();
                        if at <= now {
                            *t = None;
                            true
                        } else {
                            s.timer_cv.wait_for(&mut t, (at - now).min(Duration::from_secs(30)));
                            false
                        }
                    }
                }
            };
            if fire {
                let _ = s.sync();
            }
            drop(s);
        }
    }

    /// Promena u Lumo-u (lista, napredak, odgledano).
    pub fn local_changed(&self, soon: bool) {
        if !self.logged_in() {
            return;
        }
        self.dirty.store(true, Ordering::SeqCst);
        self.request_sync(if soon { ACTION_DELAY_S } else { PLAYBACK_DELAY_S });
    }

    pub fn player_closed(&self) {
        if self.logged_in() && self.dirty.load(Ordering::SeqCst) {
            self.request_sync(4.0);
        }
    }

    /// Pri izlasku iz aplikacije: prolaz u toku se završava, nesinhronizovane promene se šalju
    /// (ukupno najviše timeout sekundi).
    pub fn flush(self: &Arc<Self>, timeout_s: f64) {
        self.stopped.store(true, Ordering::SeqCst);
        self.cancel_timer();
        let deadline = Instant::now() + Duration::from_secs_f64(timeout_s);
        drop(self.pass.try_lock_for(Duration::from_secs_f64(timeout_s)));
        let left = deadline.saturating_duration_since(Instant::now());
        if !self.logged_in() || !self.dirty.load(Ordering::SeqCst) || left.is_zero() {
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        let s = self.clone();
        let _ = std::thread::Builder::new().name("stremio-flush".into()).spawn(move || {
            let _ = s.sync();
            let _ = tx.send(());
        });
        let _ = rx.recv_timeout(left);
    }

    // --- prolaz --------------------------------------------------------------------------------

    pub fn sync(&self) -> SyncResult {
        use crate::i18n::tr;
        if !self.logged_in() {
            return SyncResult::err(tr("not signed in to Stremio", "nisi prijavljen na Stremio"));
        }
        let res = {
            let _g = self.pass.lock();
            if !self.logged_in() {
                return SyncResult::err(tr("not signed in to Stremio", "nisi prijavljen na Stremio"));
            }
            self.running.store(true, Ordering::SeqCst);
            self.dirty.store(false, Ordering::SeqCst);
            let r = self.sync_locked();
            self.running.store(false, Ordering::SeqCst);
            self.passes.fetch_add(1, Ordering::SeqCst);
            let mut a = self.account.lock();
            let res = match r {
                Ok(res) => {
                    a.last_sync = now_ms();
                    a.last_error = None;
                    res
                }
                Err(e) => {
                    self.dirty.store(true, Ordering::SeqCst);
                    let msg = if e.network {
                        tr("cannot reach Stremio server", "nema veze sa Stremio serverom").to_string()
                    } else if e.session_expired() {
                        // kao Stremio: sesija više ne važi -> odjava (lista i istorija ostaju u Lumo-u;
                        // stanje sinhronizacije ostaje za ponovnu prijavu na isti nalog)
                        a.auth_key = None;
                        *self.store.lock() = None;
                        tr("session expired — please sign in again", "sesija je istekla — prijavi se ponovo").to_string()
                    } else if e.message.is_empty() {
                        tr("Stremio server error", "greška Stremio servera").to_string()
                    } else {
                        e.message.clone()
                    };
                    log(format!("greška: {e:?}"));
                    a.last_error = Some(msg.clone());
                    SyncResult::err(&msg)
                }
            };
            a.save();
            res
        };
        if let Some(cb) = self.on_applied.lock().as_ref() {
            cb(&res);
        }
        if res.more && res.error.is_none() {
            self.request_sync(60.0); // ostatak velike biblioteke (liste epizoda idu u delovima)
        }
        self.request_sync(PERIOD_S);
        res
    }

    fn facts(
        &self,
        ids: &[String],
        snapshot: &SyncSnapshot,
        wl: &HashMap<String, Item>,
        store: &Store,
        remote_items: &HashMap<String, Value>,
        fresh: bool,
    ) -> (HashMap<String, Facts>, HashMap<String, Info>, HashMap<String, String>) {
        let mut facts = HashMap::new();
        let mut info = HashMap::new();
        let mut types = HashMap::new();
        for id in ids {
            let e = snapshot.metas.get(id);
            let it = wl.get(id);
            let inf: Option<Info> = match (it, e) {
                (Some(it), _) => Some((it.type_.clone(), it.name.clone(), it.poster.clone())),
                (None, Some(e)) => Some((e.type_.clone(), e.name.clone(), e.poster.clone())),
                _ => None,
            };
            let vids = snapshot.watched_by_meta.get(id);
            let remote = remote_items.get(id).or_else(|| store.base(id));
            let typ = nonempty_str(remote.and_then(|r| r.get("type")))
                .or_else(|| inf.as_ref().map(|i| i.0.clone()).filter(|t| !t.is_empty()))
                .unwrap_or_else(|| guess_type(id, vids));
            let is_movie = typ == "movie";
            if let Some(i) = inf {
                info.insert(id.clone(), i);
            }
            types.insert(id.clone(), typ);
            let snap = if fresh { Facts::default() } else { store.snap(id) };
            let cw = match e {
                // nema u "Nastavi gledanje": izričito uklonjeno, ili samo ispalo iz istorije (ne menja se)
                None => {
                    if snapshot.cw_removed.contains_key(id) {
                        None
                    } else {
                        snap.cw.clone()
                    }
                }
                // ručno označena epizoda ne pomera Stremio "Nastavi gledanje" (kao u Stremio-u)
                Some(e) if e.dur <= 1 && !is_movie => snap.cw.clone(),
                Some(e) => Some((e.video_id.clone(), e.pos, e.dur, e.ts)),
            };
            let f = if is_movie {
                Facts { in_list: it.is_some(), cw, watched: BTreeSet::new(), movie_watched: vids.map(|v| !v.is_empty()).unwrap_or(false) || snapshot.done.contains(id) }
            } else {
                let w = vids.map(|v| v.iter().filter(|x| *x != id).cloned().collect()).unwrap_or_default();
                Facts { in_list: it.is_some(), cw, watched: w, movie_watched: false }
            };
            facts.insert(id.clone(), f);
        }
        (facts, info, types)
    }

    #[allow(clippy::too_many_arguments)]
    fn needs_meta(&self, id: &str, store: &Store, f: &Facts, remote_new: Option<&Value>, info: &HashMap<String, Info>, typ: &str, fresh: bool) -> bool {
        let mut base = store.base(id);
        let remote = remote_new.or(base);
        if fresh {
            base = None;
        }
        let typ = nonempty_str(remote.and_then(|r| r.get("type"))).unwrap_or_else(|| typ.to_string());
        if typ == "other" {
            return false;
        }
        let s = if fresh { Facts::default() } else { store.snap(id) };
        if typ != "movie" {
            if f.watched != s.watched || item_watched_raw(remote) != item_watched_raw(base) {
                return true;
            }
            if let Some(cw) = &f.cw {
                if cw.2 > 1 && is_finished(cw.1, cw.2) && cw_key(&f.cw) != cw_key(&s.cw) {
                    return true; // sledeća epizoda za Stremio "Nastavi gledanje"
                }
            }
        }
        remote.is_none() && !info.contains_key(id) // nov naslov bez imena
    }

    fn load_metas(&self, ids: &[String], types: &HashMap<String, String>, remote_items: &HashMap<String, Value>, store: &Store) -> HashMap<String, Arc<Meta>> {
        let mut out = HashMap::new();
        if ids.is_empty() {
            return out;
        }
        let jobs: Vec<(String, String)> = ids
            .iter()
            .map(|id| {
                let remote = remote_items.get(id).or_else(|| store.base(id));
                let typ = nonempty_str(remote.and_then(|r| r.get("type")))
                    .or_else(|| types.get(id).cloned().filter(|t| !t.is_empty()))
                    .unwrap_or_else(|| "series".into());
                (id.clone(), typ)
            })
            .collect();
        let next = AtomicUsize::new(0);
        let results: Mutex<Vec<(String, Option<Arc<Meta>>)>> = Mutex::new(vec![]);
        std::thread::scope(|sc| {
            for _ in 0..6.min(jobs.len()) {
                sc.spawn(|| loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some((id, typ)) = jobs.get(i) else { break };
                    let m = (self.meta_loader)(typ, id);
                    results.lock().push((id.clone(), m));
                });
            }
        });
        let mut fail = self.meta_fail.lock();
        for (id, m) in results.into_inner() {
            match m {
                None => {
                    fail.insert(id, now_s());
                }
                Some(m) => {
                    fail.remove(&id);
                    out.insert(id, m);
                }
            }
        }
        out
    }

    fn sync_locked(&self) -> Result<SyncResult, StremioError> {
        let key = self
            .auth_key()
            .ok_or_else(|| StremioError::new(crate::i18n::tr("not signed in to Stremio", "nisi prijavljen na Stremio")))?;
        let mut store_guard = self.store.lock();
        if store_guard.is_none() {
            *store_guard = Some(Store::load());
        }
        let store = store_guard.as_mut().unwrap();
        if store.account.is_empty() {
            if let Some(e) = self.email() {
                store.account = e;
            }
        }
        let mut res = SyncResult::default();
        let remote_mtimes: HashMap<String, i64> = api::datastore_meta(&key)?.into_iter().collect();
        let snapshot = self.library.sync_snapshot();
        let wl: HashMap<String, Item> = self.watchlist.all().into_iter().map(|i| (i.id.clone(), i)).collect();
        let mut ids: BTreeSet<String> = BTreeSet::new();
        ids.extend(remote_mtimes.keys().cloned());
        ids.extend(store.items.keys().cloned());
        ids.extend(snapshot.metas.keys().cloned());
        ids.extend(snapshot.watched_by_meta.keys().cloned());
        ids.extend(snapshot.done.iter().cloned());
        ids.extend(wl.keys().cloned());
        ids.remove("");
        let ids: Vec<String> = ids.into_iter().collect(); // sortirano

        // Fajl liste/istorije nije mogao da se pročita, ili je nestao posle ranije sinhronizacije:
        // lokalnom "nestanku" se ne veruje — spaja se kao pri prvoj prijavi.
        let (lib, wlist) = (&self.library, &self.watchlist);
        let ld = |b: &AtomicBool| b.load(Ordering::SeqCst);
        let suspicious = ld(&lib.load_failed)
            || ld(&wlist.load_failed)
            || (ld(&lib.file_missing) && store.has_local("history"))
            || (ld(&wlist.file_missing) && store.has_local("list"));
        let mut fresh = suspicious;
        let empty = HashMap::new();
        let (mut facts, _, _) = self.facts(&ids, &snapshot, &wl, store, &empty, fresh);

        // 1) šta se promenilo na kojoj strani
        let now_sec = now_s();
        let mut work: Vec<String> = vec![];
        let mut pull: Vec<String> = vec![];
        {
            let fail = self.meta_fail.lock();
            for id in &ids {
                let base = store.base(id);
                let rm = remote_mtimes.get(id);
                // deo stavke čeka listu epizoda: ponovo se preuzima tek kad istekne pauza
                let retry_due = store.retry(id) && now_sec - fail.get(id).copied().unwrap_or(0.0) > META_RETRY_S;
                let remote_changed = rm.is_some() && (base.is_none() || *rm.unwrap() != store.rm(id) || retry_due);
                if remote_changed {
                    pull.push(id.clone());
                }
                if fresh || remote_changed || facts[id] != store.snap(id) {
                    work.push(id.clone());
                }
            }
        }
        if !fresh {
            let destr = work.iter().filter(|i| destructive(&store.snap(i), &facts[*i])).count();
            let known = store.items.keys().filter(|i| destructive(&store.snap(i), &Facts::default())).count();
            if destr > MASS_LIMIT || (destr >= MASS_MIN && destr as f64 > MASS_SHARE * known as f64) {
                log(format!("lokalno nestalo {destr} od {known}: spajanje kao pri prvoj prijavi"));
                fresh = true;
                facts = self.facts(&ids, &snapshot, &wl, store, &empty, true).0;
                work = ids.clone();
            }
        }
        log(format!("stavki {}, za obradu {}, preuzimanje {}, kao prvi put {fresh}", ids.len(), work.len(), pull.len()));
        let clear_flags = || {
            for b in [&lib.load_failed, &lib.file_missing, &wlist.load_failed, &wlist.file_missing] {
                b.store(false, Ordering::SeqCst);
            }
        };
        if work.is_empty() {
            clear_flags();
            return Ok(res);
        }
        let mut remote_items: HashMap<String, Value> = HashMap::new();
        if !pull.is_empty() {
            for it in api::datastore_get(&key, &pull)? {
                if let Some(id) = it.get("_id").and_then(|v| v.as_str()) {
                    remote_items.insert(id.to_string(), it.clone());
                }
            }
        }
        res.pulled = remote_items.len();
        let missing: HashSet<&String> = pull.iter().filter(|p| !remote_items.contains_key(*p)).collect();
        if !missing.is_empty() {
            // server je izostavio stavku: sledeći put (bez pogađanja njenog stanja)
            work.retain(|i| !missing.contains(i));
        }

        // 2) liste epizoda samo gde su potrebne
        let (_, info0, types0) = self.facts(&work, &snapshot, &wl, store, &empty, fresh);
        let eligible: Vec<String> = {
            let fail = self.meta_fail.lock();
            work.iter()
                .filter(|i| {
                    self.needs_meta(i, store, &facts[*i], remote_items.get(*i), &info0, &types0[*i], fresh)
                        && now_sec - fail.get(*i).copied().unwrap_or(0.0) > META_RETRY_S
                })
                .cloned()
                .collect()
        };
        res.more = eligible.len() > MAX_META;
        let metas = self.load_metas(&eligible[..eligible.len().min(MAX_META)], &types0, &remote_items, store);

        // 3) sveže stanje Lumo-a neposredno pred spajanje (promene za vreme učitavanja nisu izgubljene)
        let snapshot = self.library.sync_snapshot();
        let wl: HashMap<String, Item> = self.watchlist.all().into_iter().map(|i| (i.id.clone(), i)).collect();
        let (facts, info, types) = self.facts(&work, &snapshot, &wl, store, &remote_items, fresh);
        // vremena na Stremio-u su po satu servera (ostali uređaji); Lumo-ova po lokalnom satu
        let off = api::server_offset_ms();
        self.off.store(off, Ordering::SeqCst);
        let now = now_ms() + off;
        let mut push: Vec<Value> = vec![];
        let mut pending: Vec<(String, Option<Value>, Facts, bool, i64, bool)> = vec![];
        lib.begin_batch(); // sve promene ovog prolaza -> jedan upis po fajlu
        wlist.begin_batch();
        {
            let mut pass = Pass { store, off };
            for id in &work {
                let out = self.merge_one(
                    &mut pass,
                    id,
                    &facts[id],
                    remote_items.get(id),
                    info.get(id),
                    &types[id],
                    metas.get(id).map(|m| m.as_ref()),
                    &snapshot,
                    now,
                    &mut res,
                    fresh,
                );
                let Some((send_item, base_store, snap_store, retry)) = out else { continue };
                let rm = match &send_item {
                    Some(s) => parse_ts(s.get("_mtime")),
                    None => remote_mtimes.get(id).copied().unwrap_or(0),
                };
                let sent = send_item.is_some();
                if let Some(s) = send_item {
                    push.push(s);
                }
                pending.push((id.clone(), base_store, snap_store, sent, rm, retry));
            }
        }
        lib.end_batch();
        wlist.end_batch();

        // 4) slanje; stanje sinhronizacije se čuva tek kad su lista i istorija sigurno na disku
        //    (inače bi posle pada aplikacije izgledalo kao da je korisnik poništio te promene)
        let mut err: Option<StremioError> = None;
        if !push.is_empty() {
            match api::datastore_put(&key, &push) {
                Ok(()) => res.pushed = push.len(),
                Err(e) => err = Some(e),
            }
        }
        if !(lib.flush(30.0) && wlist.flush(30.0)) {
            return Err(StremioError::new(crate::i18n::tr(
                "could not save list or history to disk",
                "lista ili istorija nisu mogle da se sačuvaju na disk",
            )));
        }
        for (id, b, s, sent, rm, retry) in pending {
            if sent && err.is_some() {
                continue; // sledeći prolaz ponavlja (lokalne promene ostaju "nove")
            }
            store.put(&id, b, &s, rm, retry);
        }
        if !store.save() {
            return Err(StremioError::new(crate::i18n::tr(
                "could not save sync state",
                "stanje sinhronizacije nije moglo da se sačuva",
            )));
        }
        if fresh {
            res.restored = res.changed_local;
        }
        if err.is_none() {
            // stanje na disku i stanje sinhronizacije su sada usklađeni
            clear_flags();
        }
        log(format!("preuzeto {}, u Lumo {}, poslato {}, odloženo {}", res.pulled, res.changed_local, res.pushed, res.deferred));
        if let Some(e) = err {
            if e.network {
                return Err(StremioError::new(crate::i18n::tr(
                    "failed to push changes",
                    "slanje promena nije uspelo",
                )));
            }
            return Err(e);
        }
        Ok(res)
    }

    /// Vraća (stavka za slanje ili None, base, snap, ponovo preuzmi sledeći put) ili None (pokušaj kasnije).
    #[allow(clippy::too_many_arguments)]
    fn merge_one(
        &self,
        pass: &mut Pass,
        id: &str,
        now_f: &Facts,
        remote_new: Option<&Value>,
        info: Option<&Info>,
        typ: &str,
        meta: Option<&Meta>,
        snapshot: &SyncSnapshot,
        now: i64,
        res: &mut SyncResult,
        fresh: bool,
    ) -> Option<(Option<Value>, Option<Value>, Facts, bool)> {
        let off = pass.off;
        let store = &*pass.store;
        let mut base = store.base(id).cloned();
        let mut snap = store.snap(id);
        let remote: Option<Value> = remote_new.cloned().or_else(|| base.clone());
        if fresh {
            // kao pri prvoj prijavi: svaka strana donosi sve što ima, ništa se ne briše
            base = None;
            snap = Facts::default();
        }
        let mut typ = typ.to_string();
        if typ.is_empty() {
            if let Some(m) = meta {
                typ = m.type_.clone();
            }
        }
        if typ.is_empty() {
            let v = now_f.cw.as_ref().map(|c| c.0.as_str()).unwrap_or("");
            typ = if !now_f.watched.is_empty() || v.starts_with(&format!("{id}:")) { "series".into() } else { "movie".into() };
        }
        if typ == "other" {
            return remote.map(|r| (None, Some(r), now_f.clone(), false));
        }
        let is_movie = typ == "movie";
        let mut item = match &remote {
            Some(r) => r.clone(),
            None => {
                let name = info.map(|i| i.1.clone()).filter(|n| !n.is_empty()).or_else(|| meta.map(|m| m.name.clone()).filter(|n| !n.is_empty()));
                let poster = info.and_then(|i| i.2.clone()).filter(|p| !p.is_empty()).or_else(|| meta.and_then(|m| m.poster.clone()));
                let Some(name) = name else {
                    res.deferred += 1;
                    return None; // bez imena (lista epizoda nije dostupna) — sledeći put
                };
                new_item(id, &typ, &name, poster.as_deref(), now)
            }
        };
        state(&mut item);
        let (lib, wl) = (&self.library, &self.watchlist);
        let live = typ == "tv" || truthy(item.get("behaviorHints").and_then(|b| b.get("isLive")));
        let (mut n_in, mut n_cw, mut n_w, mut n_mw) = (now_f.in_list, now_f.cw.clone(), now_f.watched.clone(), now_f.movie_watched);
        let mut applied = false;
        let mut keep_base_watched = false;
        let item_name = |item: &Value| nonempty_str(item.get("name")).unwrap_or_else(|| id.to_string());
        let item_poster = |item: &Value| nonempty_str(item.get("poster"));

        // --- Moja lista <-> Stremio biblioteka ---
        let (r_in, b_in) = (item_in_list(remote.as_ref()), item_in_list(base.as_ref()));
        let want = if now_f.in_list != snap.in_list {
            // promena u Lumo-u; ako je stavka na Stremio-u menjana posle nje (npr. Lumo je bio ugašen
            // pre slanja), važi novija promena
            let lt = match wl.get(id) {
                Some(it) => it.added,
                None => wl.removed_at(id),
            };
            let rt = remote_new.map(|r| parse_ts(r.get("_mtime"))).unwrap_or(0);
            if r_in != now_f.in_list && lt != 0 && rt > lt + off {
                r_in
            } else {
                now_f.in_list
            }
        } else if r_in != b_in {
            r_in
        } else {
            now_f.in_list
        };
        if want != now_f.in_list {
            // sa Stremio-a u Lumo
            if want {
                let ctime = parse_ts(item.get("_ctime"));
                wl.add(id, &typ, &item_name(&item), item_poster(&item), None, None, if ctime != 0 { Some(ctime - off) } else { None }, false);
            } else {
                wl.remove(id, false);
            }
            n_in = want;
            applied = true;
        }

        // --- dokle si stigao ("Nastavi gledanje") ---
        let mut winner: Option<&str> = None;
        if !live {
            let (r_cw, b_cw) = (item_cw(remote.as_ref()), item_cw(base.as_ref()));
            let l_changed = cw_key(&now_f.cw) != cw_key(&snap.cw);
            let r_changed = cw_key(&r_cw) != cw_key(&b_cw);
            if l_changed && r_changed {
                let lt = match &now_f.cw {
                    Some(c) => c.3,
                    None => snapshot.cw_removed.get(id).copied().unwrap_or(0),
                };
                let lt = if lt != 0 { lt + off } else { 0 };
                let rt = r_cw.as_ref().map(|c| c.3).filter(|t| *t != 0).unwrap_or_else(|| parse_ts(remote.as_ref().and_then(|r| r.get("_mtime"))));
                winner = Some(if lt >= rt { "local" } else { "remote" });
            } else if l_changed {
                winner = Some("local");
            } else if r_changed {
                winner = Some("remote");
            }
            match winner {
                Some("local") => {
                    let cw = now_f.cw.clone();
                    let failed = self.meta_fail.lock().contains_key(id);
                    if matches!(&cw, Some(c) if !is_movie && c.2 > 1 && is_finished(c.1, c.2)) && meta.is_none() && !failed {
                        n_cw = snap.cw.clone(); // sledeća epizoda se zna tek iz liste epizoda (stiže u sledećem delu)
                        winner = None;
                        res.deferred += 1;
                    } else {
                        // (lista epizoda nedostupna: kao Stremio kad nema sledeće epizode — izlazi iz "Nastavi")
                        Self::cw_to_item(&mut item, cw.as_ref(), is_movie, meta, now, off);
                    }
                }
                Some("remote") => match r_cw {
                    None => {
                        if snapshot.metas.contains_key(id) {
                            if lib.apply_cw(id, None, Some(snapshot.metas.get(id))) {
                                applied = true;
                                n_cw = None;
                            }
                            // (u međuvremenu promenjeno u Lumo-u: ostaje, šalje se sledeći put)
                        } else {
                            n_cw = None;
                        }
                    }
                    Some((vid, pos, dur, ts)) => {
                        let ts0 = if ts != 0 {
                            ts
                        } else {
                            let m = parse_ts(item.get("_mtime"));
                            if m != 0 {
                                m
                            } else {
                                now
                            }
                        };
                        let ts = ts0 - off; // u lokalno vreme
                        let mut label = meta.and_then(|m| m.videos.iter().find(|x| x.id == vid)).map(|v| v.label());
                        if label.is_none() && !is_movie {
                            label = episode_label(id, &vid);
                        }
                        let entry = Entry {
                            meta_id: id.to_string(),
                            type_: typ.clone(),
                            name: item_name(&item),
                            poster: item_poster(&item),
                            video_id: vid.clone(),
                            label,
                            pos,
                            dur,
                            ts,
                        };
                        if lib.apply_cw(id, Some(entry), Some(snapshot.metas.get(id))) {
                            n_cw = Some((vid, pos, dur, ts));
                            applied = true;
                        }
                        // (u međuvremenu promenjeno u Lumo-u, npr. plejer je upisao poziciju: novije, šalje se)
                    }
                },
                _ => {}
            }
        }

        // --- zastavice biblioteke (removed/temp) ---
        let offset_now = snum(Some(&item), "timeOffset");
        if want {
            item["removed"] = json!(false);
            item["temp"] = json!(false);
        } else if remote.is_none() {
            item["removed"] = json!(true);
            item["temp"] = json!(true);
        } else if r_in {
            // uklonjeno iz Moje liste u Lumo-u: ostaje u "Nastavi gledanje" ako je započeto (kao u Lumo-u)
            item["removed"] = json!(true);
            item["temp"] = json!(offset_now > 0);
        } else if winner == Some("local") && offset_now > 0 {
            item["temp"] = json!(true); // gledano u Lumo-u, nije u listi: privremena stavka (kao u Stremio-u)
        }

        // --- odgledano ---
        if is_movie {
            let (r_w, b_w) = (item_movie_watched(remote.as_ref()), item_movie_watched(base.as_ref()));
            let want_w = if now_f.movie_watched != snap.movie_watched {
                now_f.movie_watched
            } else if r_w != b_w {
                r_w
            } else {
                now_f.movie_watched
            };
            if want_w != now_f.movie_watched {
                let vid = nonempty_str(item["state"].get("video_id")).unwrap_or_else(|| id.to_string());
                if want_w {
                    lib.apply_watched(id, std::slice::from_ref(&vid), &[]);
                    lib.set_done(id, true, false);
                } else {
                    let mut rem: BTreeSet<String> = snapshot.watched_by_meta.get(id).cloned().unwrap_or_default().into_iter().collect();
                    rem.insert(id.to_string());
                    rem.insert(vid);
                    lib.apply_watched(id, &[], &rem.into_iter().collect::<Vec<_>>());
                    lib.set_done(id, false, false);
                }
                n_mw = want_w;
                applied = true;
            }
            if want_w != r_w {
                let tw = snum(Some(&item), "timesWatched");
                let st = state(&mut item);
                if want_w {
                    st.insert("timesWatched".into(), json!(tw.max(1)));
                    st.insert("flaggedWatched".into(), json!(1));
                    if !truthy(st.get("lastWatched")) {
                        st.insert("lastWatched".into(), json!(iso(now)));
                    }
                } else {
                    st.insert("timesWatched".into(), json!(0));
                    st.insert("flaggedWatched".into(), json!(0));
                }
            }
        } else {
            let (r_raw, b_raw) = (item_watched_raw(remote.as_ref()), item_watched_raw(base.as_ref()));
            if now_f.watched != snap.watched || r_raw != b_raw {
                match meta.map(|m| &m.videos) {
                    None => {
                        n_w = snap.watched.clone(); // lista epizoda nije dostupna: pokušaj kasnije
                        keep_base_watched = true;
                        res.deferred += 1;
                    }
                    Some(v) if v.is_empty() => {} // naslov bez epizoda (npr. kanal): ne sinhronizuje se
                    Some(videos) => {
                        let order = bitfield::video_order(videos);
                        let oset: HashSet<&String> = order.iter().collect();
                        match bitfield::decode(r_raw.as_deref(), &order) {
                            None => {
                                // Stremio polje ne odgovara ovoj listi epizoda: ne prepisuje se; pokušaj kasnije
                                n_w = snap.watched.clone();
                                keep_base_watched = true;
                                self.meta_fail.lock().insert(id.to_string(), now_s());
                                res.deferred += 1;
                            }
                            Some(r_set) => {
                                let b_set = bitfield::decode(b_raw.as_deref(), &order).unwrap_or_default();
                                let mut all: BTreeSet<&String> = oset.iter().copied().collect();
                                all.extend(now_f.watched.iter());
                                all.extend(snap.watched.iter());
                                let mut merged: BTreeSet<String> = BTreeSet::new();
                                for v in all {
                                    let (in_now, in_snap) = (now_f.watched.contains(v), snap.watched.contains(v));
                                    let val = if in_now != in_snap {
                                        in_now
                                    } else if oset.contains(v) && r_set.contains(v) != b_set.contains(v) {
                                        r_set.contains(v)
                                    } else {
                                        in_now
                                    };
                                    if val {
                                        merged.insert(v.clone());
                                    }
                                }
                                let add: Vec<String> = merged.difference(&now_f.watched).cloned().collect();
                                let rem: Vec<String> = now_f.watched.difference(&merged).cloned().collect();
                                if !add.is_empty() || !rem.is_empty() {
                                    lib.apply_watched(id, &add, &rem);
                                    if let Some(m) = meta {
                                        lib.refresh_done(m, false);
                                    }
                                    applied = true;
                                }
                                let known: HashSet<String> = merged.iter().filter(|v| oset.contains(v)).cloned().collect();
                                n_w = merged;
                                if known != r_set {
                                    let tw = snum(Some(&item), "timesWatched");
                                    let st = state(&mut item);
                                    st.insert("watched".into(), json!(bitfield::encode(&known, &order)));
                                    st.insert("timesWatched".into(), json!(if known.is_empty() { 0 } else { tw.max(known.len() as i64) }));
                                    let fv = st.get("video_id").and_then(|v| v.as_str()).map(|v| known.contains(v)).unwrap_or(false);
                                    st.insert("flaggedWatched".into(), json!(if fv { 1 } else { 0 }));
                                }
                            }
                        }
                    }
                }
            }
        }

        if applied {
            res.changed_local += 1;
        }
        let new_snap = Facts { in_list: n_in, cw: n_cw, watched: n_w, movie_watched: n_mw };
        if remote.is_none() {
            let meaningful = want
                || snum(Some(&item), "timeOffset") > 0
                || item_watched_raw(Some(&item)).is_some()
                || snum(Some(&item), "timesWatched") > 0;
            if !meaningful {
                return Some((None, None, new_snap, false)); // ništa za Stremio (npr. sve je uklonjeno)
            }
        }
        let send = match &remote {
            None => true,
            Some(r) => !same_item(&item, r),
        };
        if send {
            // novije od verzije na serveru i kad sat nekog drugog uređaja žuri (Stremio poredi u sekundama)
            let rt = parse_ts(remote.as_ref().and_then(|r| r.get("_mtime")));
            item["_mtime"] = json!(iso(now.max(rt + 1000)));
        }
        let mut base_store = item.clone();
        if keep_base_watched {
            // stara vrednost polja ostaje kao "poslednje viđeno" -> promena se ponovo obrađuje sledeći put
            let old = item_watched_raw(base.as_ref());
            state(&mut base_store).insert("watched".into(), old.map(Value::String).unwrap_or(Value::Null));
        }
        Some((if send { Some(item) } else { None }, Some(base_store), new_snap, keep_base_watched))
    }

    /// Lumo-ov "Nastavi gledanje" u Stremio stavku (kao player.rs u stremio-core).
    fn cw_to_item(item: &mut Value, cw: Option<&Cw>, is_movie: bool, meta: Option<&Meta>, now: i64, off: i64) {
        let st = state(item);
        let n = |st: &Map<String, Value>, k: &str| num_v(st.get(k));
        let Some((vid, pos, dur, ts)) = cw else {
            st.insert("timeOffset".into(), json!(0)); // uklonjeno iz "Nastavi gledanje"
            return;
        };
        let (pos, dur, ts) = (*pos, *dur, *ts);
        if dur <= 1 {
            st.insert("timeOffset".into(), json!(0)); // ručno označen film: odgledan, nema šta da se nastavi
            return;
        }
        if st.get("video_id").and_then(|v| v.as_str()) != Some(vid.as_str()) {
            let v = n(st, "overallTimeWatched") + n(st, "timeWatched");
            st.insert("overallTimeWatched".into(), json!(v));
            st.insert("timeWatched".into(), json!(0));
            st.insert("flaggedWatched".into(), json!(0));
            st.insert("video_id".into(), json!(vid));
        }
        st.insert("lastWatched".into(), json!(iso(if ts != 0 { ts + off } else { now })));
        st.insert("duration".into(), json!(dur));
        if is_finished(pos, dur) {
            // odgledano do kraja: film izlazi iz "Nastavi gledanje", serija prelazi na sledeću epizodu
            let tw = n(st, "timeWatched").max(dur);
            st.insert("timeWatched".into(), json!(tw));
            st.insert("timeOffset".into(), json!(0));
            let nxt = if !is_movie { meta.and_then(|m| next_video(m, vid, now)) } else { None };
            if let Some(nxt) = nxt {
                let v = n(st, "overallTimeWatched") + n(st, "timeWatched");
                st.insert("overallTimeWatched".into(), json!(v));
                st.insert("timeWatched".into(), json!(0));
                st.insert("flaggedWatched".into(), json!(0));
                st.insert("video_id".into(), json!(nxt.id));
                st.insert("timeOffset".into(), json!(1));
            }
        } else {
            let tw = n(st, "timeWatched").max(pos);
            st.insert("timeWatched".into(), json!(tw));
            st.insert("timeOffset".into(), json!(pos.max(1)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn helpers() {
        assert_eq!(episode_label("tt1", "tt1:2:03").as_deref(), Some("S2 E3"));
        assert_eq!(episode_label("kitsu:5", "kitsu:5:7").as_deref(), Some("E7"));
        assert_eq!(episode_label("tt1", "tt2:1:1"), None);
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(parse_ts(Some(&json!("1970-01-01T00:00:01.500Z"))), 1500);
        let a = json!({"x": 5000.0, "_mtime": "a", "y": [1.0]});
        let b = json!({"y": [1], "x": 5000, "_mtime": "b"});
        assert!(same_item(&a, &b));
        let f = Facts { in_list: true, cw: Some(("v".into(), 1, 2, 3)), watched: ["a".to_string()].into_iter().collect(), movie_watched: false };
        assert_eq!(Facts::from_json(Some(&f.to_json())), f);
        let mut it = json!({"state": {"timeOffset": 5.5, "duration": -3}});
        state(&mut it);
        assert_eq!(it["state"]["timeOffset"], json!(5));
        assert_eq!(it["state"]["duration"], json!(0));
    }
}
