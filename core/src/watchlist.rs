//! "Moja lista": serije i filmovi koje je korisnik sačuvao (isto kao Watchlist.kt).

use crate::durable::{self, jlong, keep_bad_copy, now_ms, SerialIo};
use crate::json::*;
use crate::paths;
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

/// pamti se kada je korisnik uklonio naslov (sukobi pri sinhronizaciji: novija promena važi)
pub const REMOVED_CAP: usize = 2000;

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub id: String,
    pub type_: String,
    pub name: String,
    pub poster: Option<String>,
    pub background: Option<String>,
    /// addon iz kog je naslov došao (prednost pri učitavanju detalja)
    pub source: Option<String>,
    pub added: i64,
}

impl Item {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id, "t": self.type_, "n": self.name, "p": self.poster.clone().unwrap_or_default(),
            "b": self.background.clone().unwrap_or_default(), "s": self.source.clone().unwrap_or_default(), "a": self.added,
        })
    }
    pub fn from_json(o: &Value) -> Option<Item> {
        let i = jstr(o, "id")?;
        Some(Item {
            type_: jstr(o, "t").unwrap_or_else(|| "series".into()),
            name: jstr(o, "n").unwrap_or_else(|| i.clone()),
            poster: jstr(o, "p"),
            background: jstr(o, "b"),
            source: jstr(o, "s"),
            added: jlong(o, "a"),
            id: i,
        })
    }
}

#[derive(Default)]
struct St {
    loaded: bool,
    items: IndexMap<String, Item>,
    removed: IndexMap<String, i64>,
    batch: u32,
    batch_dirty: bool,
}

type Listener = Box<dyn Fn(bool) + Send + Sync>;

pub struct Watchlist {
    file: PathBuf,
    removed_file: PathBuf,
    st: Mutex<St>,
    io: SerialIo,
    listeners: Mutex<Vec<Arc<Listener>>>,
    /// raste pri svakoj promeni (početni ekran zna kada da osveži red)
    pub change_count: AtomicU64,
    // stanje fajla pri učitavanju (sinhronizacija tada ne veruje "nestalim" stavkama)
    pub load_failed: AtomicBool,
    pub file_missing: AtomicBool,
    pub write_error: Arc<AtomicBool>,
}

impl Watchlist {
    pub fn open() -> Arc<Watchlist> {
        Self::open_at(paths::files_dir().join("watchlist.json"))
    }
    pub fn open_at(file: PathBuf) -> Arc<Watchlist> {
        let removed_file = file.with_file_name("watchlist_removed.json");
        let w = Arc::new(Watchlist {
            file,
            removed_file,
            st: Mutex::new(St::default()),
            io: SerialIo::new("watchlist-io"),
            listeners: Mutex::new(vec![]),
            change_count: AtomicU64::new(0),
            load_failed: AtomicBool::new(false),
            file_missing: AtomicBool::new(false),
            write_error: Arc::new(AtomicBool::new(false)),
        });
        let w2 = Arc::downgrade(&w);
        w.io.submit(move || {
            if let Some(w) = w2.upgrade() {
                let mut st = w.st.lock();
                w.ensure(&mut st);
            }
        });
        w
    }

    /// fn(soon) posle svake promene koju napravi korisnik (za sinhronizaciju sa Stremio nalogom).
    pub fn add_listener(&self, f: impl Fn(bool) + Send + Sync + 'static) {
        self.listeners.lock().push(Arc::new(Box::new(f)));
    }
    fn notify(&self) {
        let ls: Vec<_> = self.listeners.lock().clone();
        for f in ls {
            f(true);
        }
    }

    fn ensure(&self, st: &mut St) {
        if st.loaded {
            return;
        }
        st.loaded = true;
        match durable::read_json(&self.file) {
            Ok(None) => self.file_missing.store(true, Ordering::SeqCst),
            Ok(Some(Value::Array(arr))) => {
                for it in map_objects(Some(&arr), Item::from_json) {
                    st.items.insert(it.id.clone(), it);
                }
            }
            _ => {
                self.load_failed.store(true, Ordering::SeqCst);
                keep_bad_copy(&self.file);
            }
        }
        if let Ok(Some(Value::Object(o))) = durable::read_json(&self.removed_file) {
            for (k, t) in o {
                if let Some(t) = t.as_f64() {
                    st.removed.insert(k, t as i64);
                }
            }
        }
    }

    /// Najnovije dodato prvo.
    pub fn all(&self) -> Vec<Item> {
        let mut lst: Vec<Item> = {
            let mut st = self.st.lock();
            self.ensure(&mut st);
            st.items.values().cloned().collect()
        };
        lst.sort_by(|a, b| b.added.cmp(&a.added));
        lst
    }

    pub fn get(&self, id: &str) -> Option<Item> {
        let mut st = self.st.lock();
        self.ensure(&mut st);
        st.items.get(id).cloned()
    }

    pub fn contains(&self, id: &str) -> bool {
        let mut st = self.st.lock();
        self.ensure(&mut st);
        st.items.contains_key(id)
    }

    /// Kada je korisnik uklonio naslov iz liste (ms), 0 ako nije zapamćeno.
    pub fn removed_at(&self, id: &str) -> i64 {
        let mut st = self.st.lock();
        self.ensure(&mut st);
        st.removed.get(id).copied().unwrap_or(0)
    }

    /// notify=false: promena stiže sa Stremio naloga (ne vraća se nazad).
    #[allow(clippy::too_many_arguments)]
    pub fn add(&self, id: &str, type_: &str, name: &str, poster: Option<String>, background: Option<String>, source: Option<String>, added: Option<i64>, notify: bool) {
        {
            let mut st = self.st.lock();
            self.ensure(&mut st);
            let old = st.items.get(id).cloned();
            if old.is_some() && !notify {
                // već je u listi: zadržava se ono što Lumo zna (pozadina, addon izvor, vreme dodavanja)
                return;
            }
            let ts = added.filter(|a| *a != 0).unwrap_or_else(now_ms);
            let it = Item {
                id: id.to_string(),
                type_: type_.to_string(),
                name: name.to_string(),
                poster,
                background: background.or_else(|| old.as_ref().and_then(|o| o.background.clone())),
                source: source.or_else(|| old.as_ref().and_then(|o| o.source.clone())),
                added: ts,
            };
            st.items.insert(id.to_string(), it);
            st.removed.shift_remove(id);
            self.commit(&mut st);
        }
        if notify {
            self.notify();
        }
    }

    pub fn remove(&self, id: &str, notify: bool) {
        {
            let mut st = self.st.lock();
            self.ensure(&mut st);
            if st.items.shift_remove(id).is_none() {
                return;
            }
            if notify {
                // izričita radnja korisnika: vreme za razrešavanje sukoba sa Stremio-om
                st.removed.shift_remove(id);
                st.removed.insert(id.to_string(), now_ms());
                while st.removed.len() > REMOVED_CAP {
                    st.removed.shift_remove_index(0);
                }
            }
            self.commit(&mut st);
        }
        if notify {
            self.notify();
        }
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
            self.submit_write(&st);
        }
    }

    fn commit(&self, st: &mut St) {
        self.change_count.fetch_add(1, Ordering::SeqCst);
        if st.batch > 0 {
            st.batch_dirty = true;
            return;
        }
        self.submit_write(st);
    }

    fn submit_write(&self, st: &St) {
        let snap = Value::Array(st.items.values().map(|i| i.to_json()).collect()).to_string();
        let removed = Value::Object(st.removed.iter().map(|(k, v)| (k.clone(), json!(v))).collect()).to_string();
        let (f, rf, err) = (self.file.clone(), self.removed_file.clone(), self.write_error.clone());
        self.io.submit(move || {
            let ok = durable::write_atomic(&f, &snap, false);
            durable::write_atomic(&rf, &removed, false);
            err.store(!ok, Ordering::SeqCst);
        });
    }

    /// Sačeka da se upiše sve; false ako upis nije uspeo ili nije stigao.
    pub fn flush(&self, timeout_s: f64) -> bool {
        self.io.flush(std::time::Duration::from_secs_f64(timeout_s)) && !self.write_error.load(Ordering::SeqCst)
    }
}
