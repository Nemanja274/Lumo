//! Lista instaliranih addona (redosled = prioritet), sačuvana sa manifestima (kao AddonStore.kt).

use super::models::*;
use crate::http::{self, HttpError};
use crate::json::*;
use crate::{durable, paths, pool};
use parking_lot::{Mutex, RwLock};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub const TORRENTIO: &str = "https://torrentio.strem.fun/manifest.json";
pub const TORRENTIO_ID: &str = "com.stremio.torrentio.addon";
pub const DEFAULTS: [&str; 3] = [
    "https://v3-cinemeta.strem.io/manifest.json",
    TORRENTIO,
    "https://opensubtitles-v3.strem.io/manifest.json",
];

pub fn normalize(inp: &str) -> String {
    let mut u = inp.trim().to_string();
    if u.to_lowercase().starts_with("stremio://") {
        u = format!("https://{}", &u["stremio://".len()..]);
    }
    let lu = u.to_lowercase();
    if !lu.starts_with("http://") && !lu.starts_with("https://") {
        u = format!("https://{u}");
    }
    let (path, query) = match u.find('?') {
        Some(q) => (u[..q].to_string(), u[q..].to_string()),
        None => (u.clone(), String::new()),
    };
    if !path.ends_with("manifest.json") {
        u = format!("{}/manifest.json{}", path.trim_end_matches('/'), query);
    }
    u
}

pub struct AddonStore {
    file: PathBuf,
    cache: RwLock<Option<Arc<Vec<AddonRef>>>>,
    write: Mutex<()>,
    /// raste pri svakoj izmeni liste (instalacija, brisanje, redosled)
    pub change_count: AtomicU64,
}

impl AddonStore {
    pub fn open() -> AddonStore {
        Self::open_at(paths::files_dir().join("addons.json"))
    }
    pub fn open_at(file: PathBuf) -> AddonStore {
        AddonStore { file, cache: RwLock::new(None), write: Mutex::new(()), change_count: AtomicU64::new(0) }
    }

    pub fn all(&self) -> Arc<Vec<AddonRef>> {
        if let Some(c) = self.cache.read().as_ref() {
            return c.clone();
        }
        let mut w = self.cache.write();
        if w.is_none() {
            *w = Some(Arc::new(self.load()));
        }
        w.as_ref().unwrap().clone()
    }

    fn load(&self) -> Vec<AddonRef> {
        let Ok(Some(arr)) = durable::read_json(&self.file) else { return vec![] };
        let mut out = vec![];
        for o in arr.as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
            if !o.is_object() {
                continue;
            }
            let (Some(u), Some(m)) = (jstr(o, "transportUrl"), jobjv(o, "manifest")) else { continue };
            out.push(Arc::new(Addon::new(u, Manifest::new(m.clone()))));
        }
        out
    }

    fn save(&self, lst: Vec<AddonRef>, structural: bool) {
        let body = Value::Array(lst.iter().map(|a| a.to_json()).collect());
        *self.cache.write() = Some(Arc::new(lst));
        if structural {
            self.change_count.fetch_add(1, Ordering::SeqCst);
        }
        let _ = durable::write_atomic(&self.file, &body.to_string(), false);
    }

    pub fn fetch_manifest(u: &str, use_cache: bool) -> Result<Manifest, HttpError> {
        Ok(Manifest::new(http::get_json_object(u, 20_000, use_cache)?))
    }

    pub fn install(&self, raw_url: &str) -> Result<AddonRef, HttpError> {
        let u = normalize(raw_url);
        let addon = Arc::new(Addon::new(u.clone(), Self::fetch_manifest(&u, false)?));
        let _g = self.write.lock();
        let mut lst = (*self.all()).clone();
        match lst.iter().position(|a| a.transport_url == u || a.manifest.id == addon.manifest.id) {
            Some(i) => lst[i] = addon.clone(),
            None => lst.push(addon.clone()),
        }
        self.save(lst, true);
        Ok(addon)
    }

    /// Uvoz (npr. iz Stremio naloga): dodaje nove, a postojeće sa istim ID-jem zamenjuje.
    pub fn import_all(&self, entries: Vec<(String, Value)>) -> usize {
        let _g = self.write.lock();
        let mut lst = (*self.all()).clone();
        let mut added = 0;
        for (u, js) in entries {
            let a = Arc::new(Addon::new(u.clone(), Manifest::new(js)));
            match lst.iter().position(|x| x.transport_url == u || x.manifest.id == a.manifest.id) {
                Some(i) => lst[i] = a,
                None => {
                    lst.push(a);
                    added += 1;
                }
            }
        }
        self.save(lst, true);
        added
    }

    pub fn remove(&self, transport_url: &str) {
        let _g = self.write.lock();
        let lst = self.all().iter().filter(|x| x.transport_url != transport_url).cloned().collect();
        self.save(lst, true);
    }

    pub fn move_by(&self, transport_url: &str, delta: i64) {
        let _g = self.write.lock();
        let mut lst = (*self.all()).clone();
        let Some(i) = lst.iter().position(|x| x.transport_url == transport_url) else { return };
        let j = i as i64 + delta;
        if j < 0 || j >= lst.len() as i64 {
            return;
        }
        lst.swap(i, j as usize);
        self.save(lst, true);
    }

    /// Prvi start: Cinemeta (katalozi + meta), Torrentio (izvori) i OpenSubtitles v3 (titlovi).
    pub fn ensure_defaults(&self) {
        if !self.all().is_empty() {
            return;
        }
        let fetched: Vec<AddonRef> = pool::map_ordered(pool::net(), DEFAULTS.to_vec(), |u| {
            Self::fetch_manifest(u, true).ok().map(|m| Arc::new(Addon::new(u.to_string(), m)))
        })
        .into_iter()
        .flatten()
        .collect();
        if !fetched.is_empty() {
            let _g = self.write.lock();
            if self.all().is_empty() {
                self.save(fetched, true);
            }
        }
    }

    /// Torrentio jednom dodaje i postojećim instalacijama. Vraća true ako je lista promenjena.
    pub fn ensure_torrentio_once(&self, prefs: &crate::prefs::Prefs) -> bool {
        if prefs.torrentio_added() {
            return false;
        }
        if self.all().iter().any(|a| a.manifest.id == TORRENTIO_ID || a.transport_url.contains("torrentio")) {
            prefs.set_torrentio_added(true);
            return false;
        }
        let Ok(m) = Self::fetch_manifest(TORRENTIO, true) else { return false };
        let addon = Arc::new(Addon::new(TORRENTIO.to_string(), m));
        {
            let _g = self.write.lock();
            let mut lst = (*self.all()).clone();
            // Odmah posle addona za meta podatke (Cinemeta), da izvori budu pri vrhu.
            let pos = lst.iter().position(|a| a.manifest.resources.iter().any(|r| r.name == "meta"));
            let at = pos.map(|p| p + 1).unwrap_or(lst.len());
            lst.insert(at, addon);
            self.save(lst, true);
        }
        prefs.set_torrentio_added(true);
        true
    }

    /// Osvežava keširane manifeste u pozadini (nove verzije addona).
    pub fn refresh_manifests(&self) -> usize {
        let current = self.all();
        if current.is_empty() {
            return 0;
        }
        let updated: Vec<Option<AddonRef>> = pool::map_ordered(pool::net(), (*current).clone(), |a| {
            let m = Self::fetch_manifest(&a.transport_url, false).ok()?;
            (canon(&m.raw) != canon(&a.manifest.raw)).then(|| Arc::new(Addon::new(a.transport_url.clone(), m)))
        });
        let changed: Vec<AddonRef> = updated.into_iter().flatten().collect();
        if !changed.is_empty() {
            let _g = self.write.lock();
            let lst = self
                .all()
                .iter()
                .map(|a| changed.iter().find(|u| u.transport_url == a.transport_url).cloned().unwrap_or_else(|| a.clone()))
                .collect();
            self.save(lst, false);
        }
        changed.len()
    }
}

/// JSON sa sortiranim ključevima (poređenje manifesta nezavisno od redosleda polja).
fn canon(v: &Value) -> String {
    // serde_json bez "preserve_order" već drži mape sortirane (BTreeMap)
    v.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalize_urls() {
        assert_eq!(normalize("stremio://a.b/x/manifest.json"), "https://a.b/x/manifest.json");
        assert_eq!(normalize("a.b/x/"), "https://a.b/x/manifest.json");
        assert_eq!(normalize("http://a.b/x?k=1"), "http://a.b/x/manifest.json?k=1");
    }
}
