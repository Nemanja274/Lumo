//! Preuzimanje videa (isto kao Downloads.kt / downloads.py): direktni linkovi (HTTP, i debrid) i
//! torrenti. Preuzeto ide u folder za preuzimanja (podrazumevano Video/Lumo):
//!     Serije/<Serija>/Sezona N/<Serija> - S01E02 - <naslov>.mkv
//!     Filmovi/<Film>.mkv
//! Spisak (downloads.json, 0600 — linkovi mogu da sadrže debrid ključ) čuva i nedovršena preuzimanja:
//! posle ponovnog pokretanja nastavljaju se tamo gde su stala. Torrenti se preuzimaju u posebnoj
//! librqbit sesiji (ne smetaju gledanju) u skriveni folder ".lumo-preuzimanje".

use crate::durable::{self, keep_bad_copy, now_ms};
use crate::http::{self, HttpError};
use crate::torrent::{self, normalize_hash, rt, FileEntry};
use crate::{paths, prefs};
use indexmap::IndexMap;
use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse, ManagedTorrent, Session};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub const QUEUED: &str = "queued";
pub const RUNNING: &str = "running";
pub const PAUSED: &str = "paused";
pub const DONE: &str = "done";
pub const FAILED: &str = "failed";
pub const MAX_ACTIVE: usize = 2;
pub const RETRIES: u32 = 6;
const CHUNK: usize = 256 * 1024;
/// da disk ne ostane potpuno pun
pub const RESERVE_BYTES: u64 = 64 * 1024 * 1024;
const RETRY_DELAY_S: f64 = 4.0;
pub const STAGING: &str = ".lumo-preuzimanje";
/// gledanje koristi nasumičan port
pub const TORRENT_PORT: u16 = 6891;

#[derive(Debug)]
enum Fail {
    /// Greška zbog koje preuzimanje staje (poruka je za korisnika).
    User(String),
    Stopped,
    /// Preuzeti deo ne pripada fajlu koji server sada daje: kreće se ispočetka.
    Restart,
    Http(HttpError),
    Io(String),
}

impl From<HttpError> for Fail {
    fn from(e: HttpError) -> Self {
        Fail::Http(e)
    }
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        Fail::Io(e.to_string())
    }
}

/// Ime fajla/foldera koje važi i na Windows-u.
pub fn safe_name(s: &str, limit: usize) -> String {
    let mut out: String = s.chars().map(|c| if "<>:\"/\\|?*".contains(c) || (c as u32) < 0x20 { ' ' } else { c }).collect();
    out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    out = out.trim_end_matches(['.', ' ']).to_string();
    out = out.chars().take(limit).collect::<String>().trim_end_matches(['.', ' ']).to_string();
    let up = out.to_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&up.as_str())
        || (up.len() == 4 && (up.starts_with("COM") || up.starts_with("LPT")) && up.as_bytes()[3].is_ascii_digit());
    if out.is_empty() || reserved {
        out = if out.is_empty() { "Video".into() } else { format!("{out} video") };
    }
    out
}

pub fn human_size(n: u64) -> String {
    if n == 0 {
        return "0 B".into();
    }
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    let s = if u < 2 || v >= 100.0 { format!("{v:.0}") } else { format!("{v:.1}") };
    format!("{} {}", s.replace('.', ","), units[u])
}

fn part_of(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

fn unique(p: &Path) -> PathBuf {
    if !p.exists() && !part_of(p).exists() {
        return p.to_path_buf();
    }
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    for k in 2..1000 {
        let q = p.with_file_name(format!("{stem} ({k}){ext}"));
        if !q.exists() && !part_of(&q).exists() {
            return q;
        }
    }
    p.with_file_name(format!("{stem} ({}){ext}", &format!("{:x}", now_ms())[..6.min(format!("{:x}", now_ms()).len())]))
}

fn url_unquote(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn ext_of(name: Option<&str>) -> Option<String> {
    let n = url_unquote(name?);
    let e = Path::new(&n).extension()?.to_string_lossy().to_lowercase();
    torrent::VIDEO_EXT.contains(&e.as_str()).then(|| format!(".{e}"))
}

fn url_path(u: &str) -> String {
    let rest = u.split_once("://").map(|x| x.1).unwrap_or(u);
    let path = rest.find('/').map(|i| &rest[i..]).unwrap_or("");
    path.split(['?', '#']).next().unwrap_or("").to_string()
}

fn disposition_name(v: Option<&str>) -> Option<String> {
    let v = v?;
    let lower = v.to_lowercase();
    if let Some(i) = lower.find("filename*") {
        let rest = &v[i + 9..];
        let rest = rest.trim_start().strip_prefix('=')?;
        let after = rest.splitn(3, '\'').nth(2)?;
        let val = after.split(';').next()?.trim().trim_matches('"');
        return Some(url_unquote(val));
    }
    if let Some(i) = lower.find("filename") {
        let rest = v[i + 8..].trim_start().strip_prefix('=')?.trim_start();
        let rest = rest.strip_prefix('"').unwrap_or(rest);
        let val: String = rest.chars().take_while(|c| *c != '"' && *c != ';').collect();
        let val = val.trim().to_string();
        return (!val.is_empty()).then_some(val);
    }
    None
}

fn err_text(e: &Fail) -> String {
    use crate::i18n::tr;
    match e {
        Fail::Http(HttpError::Status(c)) => {
            if crate::i18n::is_sr() {
                format!("server je odgovorio greškom (HTTP {c})")
            } else {
                format!("server returned an error (HTTP {c})")
            }
        }
        Fail::Http(HttpError::Timeout) => tr("server is not responding", "server ne odgovara").into(),
        Fail::Http(e) => e.to_string(),
        Fail::Io(s) | Fail::User(s) => s.clone(),
        Fail::Stopped => tr("stopped", "zaustavljeno").into(),
        Fail::Restart => tr("retry", "ponovo").into(),
    }
}

#[derive(Debug, Clone, Default)]
pub struct Item {
    pub id: String,
    pub meta_id: String,
    pub type_: String,
    pub video_id: String,
    /// serija ili film
    pub name: String,
    /// "S1 E3 · Naslov" (prazno za film)
    pub label: String,
    pub season: i64,
    pub episode: i64,
    /// naslov epizode
    pub title: String,
    pub poster: String,
    pub background: String,
    /// addon za detalje
    pub source: String,
    /// "http" | "torrent"
    pub kind: String,
    pub url: String,
    pub headers: Map<String, Value>,
    pub info_hash: String,
    pub file_idx: i64,
    pub file_hint: String,
    pub trackers: Vec<Value>,
    pub stream_name: String,
    /// konačni fajl
    pub path: String,
    /// torrent: folder sa delovima
    pub tmp: String,
    pub size: i64,
    pub done: i64,
    /// HTTP: bajtova sigurno upisanih na disk (fsync) — odatle nastavak posle nestanka struje
    pub safe: i64,
    /// veličina koju je addon najavio (behaviorHints.videoSize), 0 = nepoznata
    pub expected: i64,
    pub state: String,
    pub error: String,
    pub added: i64,
    pub finished: i64,
    // samo dok traje (ne čuva se)
    pub speed: i64,
    pub peers: i64,
    pub phase: String,
}

impl Item {
    pub fn new() -> Item {
        Item { type_: "movie".into(), season: -1, episode: -1, kind: "http".into(), file_idx: -1, state: QUEUED.into(), ..Default::default() }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id, "meta_id": self.meta_id, "type": self.type_, "video_id": self.video_id, "name": self.name,
            "label": self.label, "season": self.season, "episode": self.episode, "title": self.title, "poster": self.poster,
            "background": self.background, "source": self.source, "kind": self.kind, "url": self.url,
            "headers": Value::Object(self.headers.clone()), "info_hash": self.info_hash, "file_idx": self.file_idx,
            "file_hint": self.file_hint, "trackers": Value::Array(self.trackers.clone()), "stream_name": self.stream_name,
            "path": self.path, "tmp": self.tmp, "size": self.size, "done": self.done, "safe": self.safe,
            "expected": self.expected, "state": self.state, "error": self.error, "added": self.added, "finished": self.finished,
        })
    }

    pub fn from_json(o: &Value) -> Option<Item> {
        if !o.get("id").map(|v| v.is_string()).unwrap_or(false) || !o.get("video_id").map(|v| v.is_string()).unwrap_or(false) {
            return None;
        }
        let mut it = Item::new();
        let s = |k: &str, cur: &mut String| {
            if let Some(Value::String(v)) = o.get(k) {
                *cur = v.clone();
            }
        };
        let n = |k: &str, cur: &mut i64| {
            if let Some(Value::Number(v)) = o.get(k) {
                *cur = v.as_i64().unwrap_or_else(|| v.as_f64().unwrap_or(0.0) as i64);
            }
        };
        s("id", &mut it.id);
        s("meta_id", &mut it.meta_id);
        s("type", &mut it.type_);
        s("video_id", &mut it.video_id);
        s("name", &mut it.name);
        s("label", &mut it.label);
        n("season", &mut it.season);
        n("episode", &mut it.episode);
        s("title", &mut it.title);
        s("poster", &mut it.poster);
        s("background", &mut it.background);
        s("source", &mut it.source);
        s("kind", &mut it.kind);
        s("url", &mut it.url);
        if let Some(Value::Object(h)) = o.get("headers") {
            it.headers = h.clone();
        }
        s("info_hash", &mut it.info_hash);
        n("file_idx", &mut it.file_idx);
        s("file_hint", &mut it.file_hint);
        if let Some(Value::Array(t)) = o.get("trackers") {
            it.trackers = t.clone();
        }
        s("stream_name", &mut it.stream_name);
        s("path", &mut it.path);
        s("tmp", &mut it.tmp);
        n("size", &mut it.size);
        n("done", &mut it.done);
        n("safe", &mut it.safe);
        n("expected", &mut it.expected);
        s("state", &mut it.state);
        s("error", &mut it.error);
        n("added", &mut it.added);
        n("finished", &mut it.finished);
        if ![QUEUED, RUNNING, PAUSED, DONE, FAILED].contains(&it.state.as_str()) {
            it.state = FAILED.into();
        }
        Some(it)
    }

    pub fn progress(&self) -> f64 {
        if self.state == DONE {
            return 1.0;
        }
        if self.size > 0 {
            (self.done as f64 / self.size as f64).min(1.0)
        } else {
            -1.0
        }
    }

    fn tracker_list(&self) -> Vec<String> {
        self.trackers.iter().filter_map(|t| t.as_str().map(String::from)).collect()
    }
}

/// infoHash kao 40 hex znakova (base32 se pretvara); sve ostalo se odbija (ide i u putanje).
pub fn valid_hash(raw: &str) -> Option<String> {
    let h = normalize_hash(raw);
    (h.len() == 40 && h.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())).then_some(h)
}

// ---------------------------------------------------------------------------------------------
// torrenti

/// Posebna librqbit sesija samo za preuzimanje celih fajlova. Više epizoda iz istog sezonskog paketa
/// deli jedan torrent: preuzimaju se svi traženi fajlovi.
pub struct TorrentFetcher {
    ses: Mutex<Option<Arc<Session>>>,
    ses_gen: std::sync::atomic::AtomicU64,
    handles: Mutex<HashMap<String, Arc<ManagedTorrent>>>,
    /// hash -> {id preuzimanja: indeks fajla (-1 = još nepoznat)}
    wanted: Mutex<HashMap<String, HashMap<String, i64>>>,
}

impl TorrentFetcher {
    fn new() -> TorrentFetcher {
        TorrentFetcher {
            ses: Mutex::new(None),
            ses_gen: std::sync::atomic::AtomicU64::new(0),
            handles: Mutex::new(HashMap::new()),
            wanted: Mutex::new(HashMap::new()),
        }
    }

    fn session(&self, dir: &Path) -> Result<Arc<Session>, Fail> {
        let cur_gen = crate::privacy::generation();
        let mut g = self.ses.lock();
        if let Some(s) = g.clone() {
            if self.ses_gen.load(Ordering::Relaxed) == cur_gen || !self.handles.lock().is_empty() {
                return Ok(s);
            }
            if let Some(old) = g.take() {
                let _ = std::thread::Builder::new().name("dl-privacy-stop".into()).spawn(move || {
                    rt().block_on(old.stop());
                });
            }
        }
        let dht = paths::cache_dir().join("download-dht.json");
        if crate::privacy::is_enabled() {
            let _ = std::fs::remove_file(&dht);
        }
        let s = torrent::engine::start_session(dir, Some(dht), TORRENT_PORT)
            .map_err(|e| Fail::User(format!("{}: {e}", crate::i18n::tr("Torrent session failed to start", "Torrent sesija nije pokrenuta"))))?;
        self.ses_gen.store(cur_gen, Ordering::Relaxed);
        *g = Some(s.clone());
        Ok(s)
    }

    fn apply(&self, h: &str) {
        let Some(handle) = self.handles.lock().get(h).cloned() else { return };
        let Some(ses) = self.ses.lock().clone() else { return };
        let wanted: HashSet<usize> = self.wanted.lock().get(h).map(|m| m.values().filter(|i| **i >= 0).map(|i| *i as usize).collect()).unwrap_or_default();
        let any = self.wanted.lock().get(h).map(|m| !m.is_empty()).unwrap_or(false);
        rt().block_on(async {
            if !any {
                let _ = ses.pause(&handle).await;
                return;
            }
            if !wanted.is_empty() {
                let _ = ses.update_only_files(&handle, &wanted).await;
            }
            if handle.is_paused() {
                let _ = ses.unpause(&handle).await;
            }
        });
    }

    fn release(&self, h: &str, item_id: &str, remove: bool) {
        let empty = {
            let mut w = self.wanted.lock();
            if let Some(m) = w.get_mut(h) {
                m.remove(item_id);
                if m.is_empty() {
                    w.remove(h);
                }
            }
            !w.contains_key(h)
        };
        if !empty {
            self.apply(h);
        } else if remove {
            self.remove(h, false);
        } else {
            self.apply(h); // niko: pauza
        }
    }

    fn remove(&self, h: &str, delete: bool) {
        let handle = self.handles.lock().remove(h);
        self.wanted.lock().remove(h);
        let ses = self.ses.lock().clone(); // brava se ne drži dok sesija briše torrent
        if let (Some(handle), Some(ses)) = (handle, ses) {
            let _ = rt().block_on(ses.delete(handle.id().into(), delete));
        }
    }

    pub fn in_use(&self, raw_hash: &str) -> bool {
        valid_hash(raw_hash).map(|h| self.wanted.lock().get(&h).map(|m| !m.is_empty()).unwrap_or(false)).unwrap_or(false)
    }

    pub fn drop_torrent(&self, raw_hash: &str, delete: bool) {
        if let Some(h) = valid_hash(raw_hash) {
            self.remove(&h, delete);
        }
    }

    fn shutdown(&self) {
        let ses = self.ses.lock().take();
        self.handles.lock().clear();
        self.wanted.lock().clear();
        if let Some(s) = ses {
            let _ = rt().block_on(async { tokio::time::timeout(Duration::from_secs(3), s.stop()).await });
        }
    }

    /// Preuzima izabrani fajl torrenta i premešta ga na dest_for(ime fajla). Vraća konačnu putanju.
    fn fetch(
        &self,
        it: &Item,
        staging: &Path,
        stop: &AtomicBool,
        on_status: &mut dyn FnMut(&str, i64, i64, i64, i64),
        dest_for: &mut dyn FnMut(&str) -> PathBuf,
    ) -> Result<String, Fail> {
        let h = valid_hash(&it.info_hash)
            .ok_or_else(|| Fail::User(crate::i18n::tr("Source does not have a valid torrent (infoHash).", "Izvor nema ispravan torrent (infoHash).").into()))?;
        let d = staging.join(&h);
        std::fs::create_dir_all(&d)?;
        self.wanted.lock().entry(h.clone()).or_default().insert(it.id.clone(), -1);
        let mut ok = false;
        let res = (|| -> Result<String, Fail> {
            let ses = self.session(staging)?;
            // zaključavanje se završava pre match-a: grana None ponovo zaključava `handles`
            // (privremena brava u match izrazu bi živela do kraja match-a → zastoj zauvek)
            let existing = self.handles.lock().get(&h).cloned();
            let handle = match existing {
                Some(x) => x,
                None => {
                    let tf = staging.join(format!("{h}.torrent"));
                    let add = match std::fs::read(&tf) {
                        Ok(b) if !b.is_empty() => AddTorrent::from_bytes(b),
                        _ => AddTorrent::from_url(torrent::magnet(&h, &it.tracker_list(), Some(&it.name))),
                    };
                    let opts = AddTorrentOptions { paused: true, overwrite: true, output_folder: Some(d.to_string_lossy().into_owned()), ..Default::default() };
                    let s2 = ses.clone();
                    let jh = rt().spawn(async move { s2.add_torrent(add, Some(opts)).await });
                    while !jh.is_finished() {
                        if stop.load(Ordering::SeqCst) {
                            jh.abort();
                            return Err(Fail::Stopped);
                        }
                        on_status(crate::i18n::tr("Searching for peers… (0)", "Traženje peer-ova… (0)"), it.done, it.size, 0, 0);
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    let handle = match rt().block_on(jh) {
                        Ok(Ok(AddTorrentResponse::Added(_, x))) | Ok(Ok(AddTorrentResponse::AlreadyManaged(_, x))) => x,
                        Ok(Err(e)) => return Err(Fail::User(format!("{}: {e}", crate::i18n::tr("Could not add torrent", "Torrent nije moguće dodati")))),
                        _ => return Err(Fail::User(crate::i18n::tr("Could not add torrent.", "Torrent nije moguće dodati.").into())),
                    };
                    // lista fajlova sačuvana: nastavak posle ponovnog pokretanja ne čeka peer-ove za nju
                    if !tf.exists() {
                        if let Ok(b) = handle.with_metadata(|m| m.torrent_bytes.clone()) {
                            durable::write_atomic_bytes(&tf, &b, false);
                        }
                    }
                    self.handles.lock().insert(h.clone(), handle.clone());
                    handle
                }
            };
            let files = handle
                .with_metadata(|m| m.file_infos.clone())
                .map_err(|_| Fail::User(crate::i18n::tr("Torrent file list is not available.", "Lista fajlova torrenta nije dostupna.").into()))?;
            let entries: Vec<FileEntry> = files
                .iter()
                .map(|f| FileEntry { name: f.relative_filename.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), size: f.len, pad: f.attrs.padding })
                .collect();
            let idx = torrent::choose_file(&entries, Some(it.file_idx), Some(&it.file_hint))
                .ok_or_else(|| Fail::User(crate::i18n::tr("Torrent has no playable file.", "Torrent nema fajl za reprodukciju.").into()))?;
            self.wanted.lock().entry(h.clone()).or_default().insert(it.id.clone(), idx as i64);
            self.apply(&h);
            let size = entries[idx].size as i64;
            // posle ponovnog dodavanja librqbit prvo proverava već preuzete delove
            loop {
                let st = handle.stats();
                if !matches!(st.state, librqbit::TorrentStatsState::Initializing { .. }) {
                    break;
                }
                on_status(crate::i18n::tr("Checking existing data…", "Provera već preuzetih delova…"), it.done, size, 0, 0);
                if stop.load(Ordering::SeqCst) {
                    return Err(Fail::Stopped);
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            let done0 = handle.stats().file_progress.get(idx).copied().unwrap_or(0) as i64;
            let free = torrent::free_space(&d);
            if free > 0 && (free as i64) < size - done0 + RESERVE_BYTES as i64 {
                let need = human_size((size - done0).max(0) as u64);
                let avail = human_size(free);
                return Err(Fail::User(if crate::i18n::is_sr() {
                    format!("Nema dovoljno prostora na disku (treba {need}, slobodno {avail}).")
                } else {
                    format!("Not enough disk space (need {need}, free {avail}).")
                }));
            }
            loop {
                let st = handle.stats();
                if let Some(e) = &st.error {
                    return Err(Fail::User(format!("{}: {e}", crate::i18n::tr("Torrent error", "Greška torrenta"))));
                }
                let done = st.file_progress.get(idx).copied().unwrap_or(0) as i64;
                let (peers, rate) = match &st.live {
                    Some(l) => (l.snapshot.peer_stats.live as i64, (l.download_speed.mbps * 1024.0 * 1024.0) as i64),
                    None => (0, 0),
                };
                on_status(if peers > 0 { "" } else { crate::i18n::tr("Waiting for peers…", "Čekanje na peer-ove…") }, done, size, rate, peers);
                if done >= size {
                    break;
                }
                for _ in 0..10 {
                    if stop.load(Ordering::SeqCst) {
                        return Err(Fail::Stopped);
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            let src = d.join(&files[idx].relative_filename);
            let final_ = dest_for(&entries[idx].name);
            if let Some(p) = final_.parent() {
                std::fs::create_dir_all(p)?;
            }
            self.move_out(&h, &src, &final_, stop)?;
            Ok(final_.to_string_lossy().into_owned())
        })();
        if res.is_ok() {
            ok = true;
        }
        let stopped = stop.load(Ordering::SeqCst);
        self.release(&h, &it.id, ok || !stopped);
        res
    }

    /// Završen fajl na konačno mesto: kopija ako ga paket i dalje koristi, inače premeštanje.
    fn move_out(&self, h: &str, src: &Path, final_: &Path, stop: &AtomicBool) -> Result<(), Fail> {
        let shared = self.wanted.lock().get(h).map(|m| m.len() > 1).unwrap_or(false);
        if shared {
            std::fs::copy(src, final_)?; // torrent ga i dalje koristi za ostale epizode
            return Ok(());
        }
        self.remove(h, false);
        let mut last = String::new();
        for _ in 0..40 {
            // Windows: fajl je otvoren dok librqbit ne zatvori torrent
            match std::fs::rename(src, final_) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    // drugi disk: kopija pa brisanje
                    if std::fs::copy(src, final_).is_ok() {
                        let _ = std::fs::remove_file(src);
                        return Ok(());
                    }
                    last = e.to_string();
                }
            }
            if stop.load(Ordering::SeqCst) {
                return Err(Fail::Stopped);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Err(Fail::User(format!("{}: {last}", crate::i18n::tr("Could not move downloaded file", "Preuzeti fajl nije moguće premestiti"))))
    }
}

// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct DState {
    loaded: bool,
    items: IndexMap<String, Item>,
    stops: HashMap<String, Arc<AtomicBool>>,
    threads: HashSet<String>,
    /// uklonjeno dok je preuzimanje radilo
    discard_after: HashMap<String, (Item, bool)>,
    closed: bool,
    last_save: Option<Instant>,
    save_seq: u64,
}

pub type RootFn = Box<dyn Fn() -> PathBuf + Send + Sync>;

pub struct Downloads {
    file: PathBuf,
    root_fn: RootFn,
    on_change: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    st: Mutex<DState>,
    written_seq: Mutex<u64>,
    pub change_count: AtomicU64,
    pub torrents: TorrentFetcher,
}

impl Downloads {
    pub fn open(root_fn: RootFn) -> Arc<Downloads> {
        Arc::new(Downloads {
            file: paths::files_dir().join("downloads.json"),
            root_fn,
            on_change: Mutex::new(None),
            st: Mutex::new(DState::default()),
            written_seq: Mutex::new(0),
            change_count: AtomicU64::new(0),
            torrents: TorrentFetcher::new(),
        })
    }

    /// Folder za preuzimanja iz podešavanja (ili podrazumevani).
    pub fn root_from_prefs(p: Arc<prefs::Prefs>) -> RootFn {
        Box::new(move || {
            let d = p.downloads_dir();
            if d.trim().is_empty() {
                paths::default_downloads_dir()
            } else {
                PathBuf::from(d)
            }
        })
    }

    pub fn set_on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.on_change.lock() = Some(Arc::new(f));
    }

    fn ensure(&self, st: &mut DState) {
        if st.loaded {
            return;
        }
        st.loaded = true;
        match durable::read_json(&self.file) {
            Ok(None) => {}
            Ok(Some(o)) => {
                for raw in o.get("items").and_then(|v| v.as_array()).map(|a| a.as_slice()).unwrap_or(&[]) {
                    if let Some(mut it) = Item::from_json(raw) {
                        if it.state == RUNNING {
                            it.state = QUEUED.into(); // prekinuto zatvaranjem aplikacije: nastavlja se
                        }
                        st.items.insert(it.id.clone(), it);
                    }
                }
            }
            Err(()) => keep_bad_copy(&self.file),
        }
    }

    /// Pod bravom: sadržaj za upis (sam upis ide van brave).
    fn snapshot(st: &mut DState) -> (u64, String) {
        st.last_save = Some(Instant::now());
        st.save_seq += 1;
        let data = json!({"v": 1, "items": st.items.values().map(|i| i.to_json()).collect::<Vec<_>>()}).to_string();
        (st.save_seq, data)
    }

    fn write(&self, snap: (u64, String)) {
        let mut w = self.written_seq.lock();
        if snap.0 <= *w {
            return; // u međuvremenu je upisano novije stanje
        }
        if let Some(p) = self.file.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        durable::write_atomic(&self.file, &snap.1, true); // linkovi izvora mogu da sadrže debrid ključ
        *w = snap.0;
    }

    fn changed(&self, save: bool) {
        let snap = {
            let mut st = self.st.lock();
            self.change_count.fetch_add(1, Ordering::SeqCst);
            // spisak koji nije ni učitan se ne prepisuje (inače bi upis praznog obrisao preuzimanja)
            (save && st.loaded).then(|| Self::snapshot(&mut st))
        };
        if let Some(s) = snap {
            self.write(s);
        }
        let cb = self.on_change.lock().clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    pub fn root(&self) -> PathBuf {
        (self.root_fn)()
    }

    /// Sva preuzimanja. Preuzet fajl obrisan van aplikacije nestaje sa spiska; ako nema ni njegovog
    /// foldera (npr. spoljni disk nije povezan), stavka ostaje.
    pub fn items(&self) -> Vec<Item> {
        let (out, snap) = {
            let mut st = self.st.lock();
            self.ensure(&mut st);
            let gone: Vec<String> = st
                .items
                .iter()
                .filter(|(_, i)| i.state == DONE && !Path::new(&i.path).exists() && Path::new(&i.path).parent().map(|d| d.is_dir()).unwrap_or(false))
                .map(|(k, _)| k.clone())
                .collect();
            for k in &gone {
                st.items.shift_remove(k);
            }
            let snap = if gone.is_empty() {
                None
            } else {
                self.change_count.fetch_add(1, Ordering::SeqCst);
                Some(Self::snapshot(&mut st))
            };
            (st.items.values().cloned().collect::<Vec<_>>(), snap)
        };
        if let Some(s) = snap {
            self.write(s);
        }
        out
    }

    pub fn get(&self, id: &str) -> Option<Item> {
        let mut st = self.st.lock();
        self.ensure(&mut st);
        st.items.get(id).cloned()
    }

    pub fn by_video(&self, video_id: &str) -> Option<Item> {
        let mut st = self.st.lock();
        self.ensure(&mut st);
        st.items.values().find(|i| i.video_id == video_id).cloned()
    }

    pub fn local_path(&self, video_id: &str) -> Option<String> {
        let it = self.by_video(video_id)?;
        (it.state == DONE && Path::new(&it.path).exists()).then_some(it.path)
    }

    pub fn active_count(&self) -> usize {
        let mut st = self.st.lock();
        self.ensure(&mut st);
        st.items.values().filter(|i| i.state == QUEUED || i.state == RUNNING).count()
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut Item)) {
        if let Some(it) = self.st.lock().items.get_mut(id) {
            f(it);
        }
    }

    /// Novo preuzimanje (ili nastavak postojećeg za istu epizodu/film).
    pub fn add(self: &Arc<Self>, mut item: Item) -> (bool, String) {
        if item.kind == "torrent" {
            match valid_hash(&item.info_hash) {
                Some(h) => item.info_hash = h,
                None => return (false, crate::i18n::tr("Source does not have a valid torrent (infoHash).", "Izvor nema ispravan torrent (infoHash).").into()),
            }
        }
        let mut discard: Option<Item> = None;
        let running = {
            let mut st = self.st.lock();
            self.ensure(&mut st);
            let cur_id = st.items.values().find(|i| i.video_id == item.video_id).map(|i| i.id.clone());
            if let Some(cid) = cur_id {
                let cur = st.items.get_mut(&cid).unwrap();
                if cur.state == DONE && Path::new(&cur.path).exists() {
                    return (false, crate::i18n::tr("Already downloaded.", "Već je preuzeto.").into());
                }
                if cur.state == QUEUED || cur.state == RUNNING {
                    return (false, crate::i18n::tr("Already downloading.", "Već se preuzima.").into());
                }
                // HTTP: i drugi link čuva preuzeti deo — pri nastavku se proverava da server daje fajl
                // iste veličine, inače kreće ispočetka
                let same = cur.kind == item.kind
                    && ((item.kind == "torrent" && cur.info_hash.to_lowercase() == item.info_hash.to_lowercase() && (cur.file_idx == item.file_idx || item.file_idx < 0))
                        || item.kind == "http");
                if !same || cur.state == DONE {
                    discard = Some(cur.clone());
                    cur.path.clear();
                    cur.tmp.clear();
                    cur.size = 0;
                    cur.done = 0;
                }
                cur.kind = item.kind.clone();
                cur.url = item.url.clone();
                cur.headers = item.headers.clone();
                cur.info_hash = item.info_hash.clone();
                cur.file_idx = item.file_idx;
                cur.file_hint = item.file_hint.clone();
                cur.trackers = item.trackers.clone();
                cur.stream_name = item.stream_name.clone();
                cur.poster = item.poster.clone();
                cur.background = item.background.clone();
                cur.source = item.source.clone();
                cur.expected = item.expected;
                cur.state = QUEUED.into();
                cur.error.clear();
            } else {
                item.id = format!("dl-{:012x}", rand_u64() & 0xFFFF_FFFF_FFFF);
                item.added = now_ms();
                item.state = QUEUED.into();
                st.items.insert(item.id.clone(), item);
            }
            st.items.values().filter(|i| i.state == RUNNING).count()
        };
        if let Some(d) = discard {
            self.discard_files(&d, false);
        }
        self.changed(true);
        self.kick();
        (
            true,
            if running < MAX_ACTIVE {
                crate::i18n::tr("Download started.", "Preuzimanje je počelo.")
            } else {
                crate::i18n::tr("Added to download queue.", "Dodato u red za preuzimanje.")
            }
            .into(),
        )
    }

    pub fn pause(self: &Arc<Self>, id: &str) {
        let ev = {
            let mut st = self.st.lock();
            self.ensure(&mut st);
            let Some(it) = st.items.get_mut(id) else { return };
            if it.state != QUEUED && it.state != RUNNING {
                return;
            }
            it.state = PAUSED.into();
            st.stops.get(id).cloned()
        };
        if let Some(e) = ev {
            e.store(true, Ordering::SeqCst);
        }
        self.changed(true);
        self.kick();
    }

    pub fn resume(self: &Arc<Self>, id: &str) {
        {
            let mut st = self.st.lock();
            self.ensure(&mut st);
            let Some(it) = st.items.get_mut(id) else { return };
            if it.state != PAUSED && it.state != FAILED {
                return;
            }
            it.state = QUEUED.into();
            it.error.clear();
        }
        self.changed(true);
        self.kick();
    }

    /// Uklanja sa spiska; nedovršeni delovi se uvek brišu, preuzeti fajl samo uz delete_file.
    pub fn remove(self: &Arc<Self>, id: &str, delete_file: bool) {
        let (it, ev, running) = {
            let mut st = self.st.lock();
            self.ensure(&mut st);
            let Some(it) = st.items.shift_remove(id) else { return };
            let ev = st.stops.get(id).cloned();
            let running = st.threads.contains(id);
            if running {
                // fajlovi se brišu kad nit stane
                st.discard_after.insert(id.to_string(), (it.clone(), !delete_file));
            }
            (it, ev, running)
        };
        if let Some(e) = ev {
            e.store(true, Ordering::SeqCst);
        }
        if !running {
            self.discard_files(&it, !delete_file);
        }
        self.changed(true);
        self.kick();
    }

    /// Isti torrent (sezonski paket) koristi i neko drugo nedovršeno preuzimanje.
    fn hash_shared(&self, it: &Item) -> bool {
        let h = valid_hash(&it.info_hash);
        self.st.lock().items.values().any(|o| o.id != it.id && o.kind == "torrent" && o.state != DONE && valid_hash(&o.info_hash) == h)
    }

    /// Delovi torrenta se brišu tek kad ih ne koristi nijedno drugo preuzimanje iz istog paketa.
    fn discard_torrent_data(&self, it: &Item) {
        let Some(h) = valid_hash(&it.info_hash) else { return };
        if self.hash_shared(it) || self.torrents.in_use(&h) {
            return;
        }
        let staging = if it.tmp.is_empty() { self.root().join(STAGING) } else { PathBuf::from(&it.tmp) };
        self.torrents.drop_torrent(&h, false);
        let _ = std::thread::Builder::new().name("lumo-download-clean".into()).spawn(move || {
            let target = staging.join(&h);
            for _ in 0..40 {
                if !target.exists() || std::fs::remove_dir_all(&target).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            let _ = std::fs::remove_file(staging.join(format!("{h}.torrent")));
            if std::fs::read_dir(&staging).map(|mut r| r.next().is_none()).unwrap_or(false) {
                let _ = std::fs::remove_dir(&staging);
            }
        });
    }

    fn discard_files(&self, it: &Item, keep_final: bool) {
        if it.kind == "torrent" && !it.info_hash.is_empty() {
            self.discard_torrent_data(it);
        }
        if !it.path.is_empty() {
            let p = PathBuf::from(&it.path);
            let _ = std::fs::remove_file(part_of(&p));
            if !keep_final {
                let _ = std::fs::remove_file(&p);
            }
            if let Some(d) = p.parent() {
                self.prune_dirs(d);
            }
        }
    }

    /// Prazni folderi sezone/serije se brišu (ne i sam folder za preuzimanja).
    fn prune_dirs(&self, d: &Path) {
        let Ok(root) = self.root().canonicalize() else { return };
        let Ok(mut d) = d.canonicalize() else { return };
        while d != root && d.starts_with(&root) && d.exists() && std::fs::read_dir(&d).map(|mut r| r.next().is_none()).unwrap_or(false) {
            if std::fs::remove_dir(&d).is_err() {
                break;
            }
            if !d.pop() {
                break;
            }
        }
    }

    /// Pri pokretanju aplikacije: nastavljaju se preuzimanja prekinuta zatvaranjem.
    pub fn start_pending(self: &Arc<Self>) {
        self.kick();
    }

    pub fn shutdown(&self) {
        let (stops, snap) = {
            let mut st = self.st.lock();
            st.closed = true;
            for it in st.items.values_mut() {
                if it.state == RUNNING {
                    it.state = QUEUED.into();
                }
            }
            let stops: Vec<_> = st.stops.values().cloned().collect();
            // neučitan spisak (preuzimanja nisu ni otvarana): nema šta da se upiše
            (stops, st.loaded.then(|| Self::snapshot(&mut st)))
        };
        if let Some(snap) = snap {
            self.write(snap);
        }
        for e in stops {
            e.store(true, Ordering::SeqCst);
        }
        self.torrents.shutdown();
    }

    // --- izvršavanje ----------------------------------------------------------------------------

    fn kick(self: &Arc<Self>) {
        let mut started = false;
        {
            let mut st = self.st.lock();
            self.ensure(&mut st);
            if st.closed {
                return;
            }
            let mut running = st.items.values().filter(|i| i.state == RUNNING).count();
            let ids: Vec<String> = st.items.keys().cloned().collect();
            for id in ids {
                if running >= MAX_ACTIVE {
                    break;
                }
                let state = st.items[&id].state.clone();
                if state != QUEUED || st.threads.contains(&id) {
                    continue;
                }
                let it = st.items.get_mut(&id).unwrap();
                it.state = RUNNING.into();
                it.error.clear();
                it.phase = crate::i18n::tr("Starting…", "Pokretanje…").into();
                let item = it.clone();
                let ev = Arc::new(AtomicBool::new(false));
                st.stops.insert(id.clone(), ev.clone());
                st.threads.insert(id.clone());
                running += 1;
                started = true;
                let me = self.clone();
                let _ = std::thread::Builder::new().name("lumo-download".into()).spawn(move || me.run(item, ev));
            }
        }
        if started {
            self.changed(true);
        }
    }

    fn progress(&self, force_save: bool) {
        let save = force_save || self.st.lock().last_save.map(|t| t.elapsed() > Duration::from_secs(5)).unwrap_or(true);
        self.changed(save);
    }

    fn run(self: Arc<Self>, it: Item, stop: Arc<AtomicBool>) {
        let id = it.id.clone();
        let r = if it.kind == "torrent" { self.run_torrent(it, &stop) } else { self.run_http(it, &stop) };
        {
            let mut st = self.st.lock();
            let stopped = stop.load(Ordering::SeqCst);
            if let Some(cur) = st.items.get_mut(&id) {
                match &r {
                    Ok(()) if !stopped => {
                        cur.state = DONE.into();
                        cur.finished = now_ms();
                        if cur.size <= 0 {
                            cur.size = cur.done;
                        }
                        cur.done = cur.size;
                    }
                    Err(Fail::Stopped) | Ok(()) => {}
                    Err(Fail::User(m)) if !stopped => {
                        cur.state = FAILED.into();
                        cur.error = m.clone();
                    }
                    Err(e) if !stopped => {
                        cur.state = FAILED.into();
                        cur.error = format!("{}: {}", crate::i18n::tr("Error", "Greška"), err_text(e));
                    }
                    _ => {}
                }
            }
        }
        let (alive, discard) = {
            let mut st = self.st.lock();
            st.threads.remove(&id);
            st.stops.remove(&id);
            let stopped = stop.load(Ordering::SeqCst);
            if let Some(cur) = st.items.get_mut(&id) {
                if stopped && cur.state == RUNNING {
                    cur.state = PAUSED.into();
                }
                cur.speed = 0;
                cur.peers = 0;
                cur.phase.clear();
            }
            (st.items.contains_key(&id), st.discard_after.remove(&id))
        };
        if let Some((d, keep)) = discard {
            self.discard_files(&d, keep);
        }
        if alive {
            self.changed(true);
        }
        self.kick();
    }

    // --- HTTP -----------------------------------------------------------------------------------

    fn run_http(&self, mut it: Item, stop: &AtomicBool) -> Result<(), Fail> {
        let mut attempt = 0u32;
        let mut restarts = 0;
        loop {
            match self.http_once(&mut it, stop) {
                Ok(()) => return Ok(()),
                Err(Fail::Restart) => {
                    restarts += 1;
                    if restarts > 2 {
                        return Err(Fail::User(crate::i18n::tr("Server keeps returning a different file. Try another source.", "Server stalno vraća drugačiji fajl. Probaj drugi izvor.").into()));
                    }
                }
                Err(e @ (Fail::Stopped | Fail::User(_))) => return Err(e),
                Err(e) => {
                    let part = if it.path.is_empty() { None } else { Some(part_of(Path::new(&it.path))) };
                    if let (Fail::Http(HttpError::Status(416)), Some(part)) = (&e, &part) {
                        if part.exists() {
                            let have = std::fs::metadata(part).map(|m| m.len() as i64).unwrap_or(0).min(it.safe.max(0));
                            if it.size > 0 && have >= it.size {
                                // ceo fajl je već stigao (prekid pre preimenovanja)
                                it.done = it.size;
                                self.finish_part(&mut it, part)?;
                                return Ok(());
                            }
                            // server sada ima manji/drugi fajl: ispočetka
                            self.reset_part(&mut it, part);
                            restarts += 1;
                            if restarts > 2 {
                                return Err(Fail::User(crate::i18n::tr("Server does not provide the requested file range. Try another source.", "Server ne daje traženi deo fajla. Probaj drugi izvor.").into()));
                            }
                            continue;
                        }
                    }
                    if let Fail::Http(HttpError::Status(c @ (401 | 403 | 404 | 410))) = &e {
                        if it.done > 0 || attempt > 0 {
                            return Err(Fail::User(if crate::i18n::is_sr() {
                                format!("Link više ne važi (HTTP {c}). Pokreni preuzimanje ponovo iz liste izvora — nastaviće se gde je stalo.")
                            } else {
                                format!("Link expired (HTTP {c}). Start the download again from the sources list — it will resume where it left off.")
                            }));
                        }
                    }
                    attempt += 1;
                    if attempt > RETRIES {
                        return Err(Fail::User(format!("{}: {}", crate::i18n::tr("Download failed", "Preuzimanje nije uspelo"), err_text(&e))));
                    }
                    let phase = if crate::i18n::is_sr() {
                        format!("Veza je prekinuta, ponovni pokušaj {attempt}/{RETRIES}…")
                    } else {
                        format!("Connection lost, retrying {attempt}/{RETRIES}…")
                    };
                    self.update(&it.id, |x| {
                        x.phase = phase;
                        x.speed = 0;
                    });
                    self.changed(false);
                    let wait = (RETRY_DELAY_S * attempt as f64).min(60.0);
                    let t = Instant::now();
                    while t.elapsed().as_secs_f64() < wait {
                        if stop.load(Ordering::SeqCst) {
                            return Err(Fail::Stopped);
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
    }

    fn reset_part(&self, it: &mut Item, part: &Path) {
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(part) {
            let _ = f.set_len(0);
        }
        it.safe = 0;
        it.done = 0;
        it.size = 0;
        let (s, d, z) = (it.safe, it.done, it.size);
        self.update(&it.id, |x| {
            x.safe = s;
            x.done = d;
            x.size = z;
        });
    }

    fn finish_part(&self, it: &mut Item, part: &Path) -> Result<(), Fail> {
        let mut final_ = PathBuf::from(&it.path);
        if final_.exists() {
            final_ = unique(&final_);
            it.path = final_.to_string_lossy().into_owned();
        }
        std::fs::rename(part, &final_)?;
        let p = it.path.clone();
        self.update(&it.id, |x| x.path = p);
        Ok(())
    }

    fn http_once(&self, it: &mut Item, stop: &AtomicBool) -> Result<(), Fail> {
        let mut part = if it.path.is_empty() { None } else { Some(part_of(Path::new(&it.path))) };
        // nastavak samo od dela za koji je sigurno da je na disku
        let mut offset: i64 = match &part {
            Some(p) if p.exists() => std::fs::metadata(p).map(|m| m.len() as i64).unwrap_or(0).min(it.safe.max(0)),
            _ => 0,
        };
        let mut headers: Vec<(String, String)> = it.headers.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect();
        if offset > 0 {
            headers.push(("Range".into(), format!("bytes={offset}-")));
        }
        self.update(&it.id, |x| x.phase = crate::i18n::tr("Connecting…", "Povezivanje…").into());
        self.changed(false);
        let hv: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let resp = http::open_stream(&it.url, &hv)?;
        let status = resp.status;
        let cl = resp.header("content-length");
        let cr = resp.header("content-range");
        let ctype = resp.header("content-type").unwrap_or_default().to_lowercase();
        let cd = resp.header("content-disposition");
        let final_url = resp.url.clone();
        // stranica sa greškom ili porukom (HTTP 200) nije video
        if ctype.starts_with("text/") || ctype.contains("json") || ctype.contains("html") || ctype.contains("xml") {
            return Err(Fail::User(crate::i18n::tr(
                "Server did not return a video (debrid may still be preparing the file). Try again later or pick another source.",
                "Server nije vratio video (možda debrid još priprema fajl). Probaj kasnije ili drugi izvor.",
            ).into()));
        }
        let total: i64;
        if status == 206 && cr.is_some() {
            let bad = crate::i18n::tr("invalid server response", "neispravan odgovor servera");
            let c = cr.unwrap();
            let c = c.trim();
            let rest = c.strip_prefix("bytes").map(|r| r.trim_start()).ok_or_else(|| Fail::Io(bad.into()))?;
            let (range, tot) = rest.split_once('/').ok_or_else(|| Fail::Io(bad.into()))?;
            let start: i64 = range.split('-').next().and_then(|s| s.trim().parse().ok()).ok_or_else(|| Fail::Io(bad.into()))?;
            if start > offset {
                return Err(Fail::Io(crate::i18n::tr("server returned wrong file range", "server je vratio pogrešan deo fajla").into()));
            }
            offset = start;
            total = if tot.trim() == "*" { 0 } else { tot.trim().parse().unwrap_or(0) };
        } else {
            offset = 0; // server ne podržava nastavak: ispočetka
            total = cl.and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        }
        if offset > 0 && total > 0 && it.size > 0 && total != it.size {
            // novi link vodi do drugog fajla: preuzeti deo ne pripada njemu
            if let Some(p) = &part {
                self.reset_part(it, p);
            }
            return Err(Fail::Restart);
        }
        if total > 0 && it.expected > 0 && ((total - it.expected).abs() as f64) > it.expected as f64 * 0.1 {
            let got = human_size(total as u64);
            let exp = human_size(it.expected as u64);
            return Err(Fail::User(if crate::i18n::is_sr() {
                format!("Server je vratio drugi fajl ({got} umesto {exp}) — debrid možda još priprema video. Probaj kasnije.")
            } else {
                format!("Server returned a different file ({got} instead of {exp}) — debrid may still be preparing the video. Try again later.")
            }));
        }
        if it.path.is_empty() {
            let ext = ext_of(Some(&it.file_hint))
                .or_else(|| ext_of(disposition_name(cd.as_deref()).as_deref()))
                .or_else(|| ext_of(Some(&url_path(&final_url))))
                .or_else(|| ext_of(Some(&url_path(&it.url))))
                .unwrap_or_else(|| {
                    if ctype.contains("mp4") {
                        ".mp4"
                    } else if ctype.contains("webm") {
                        ".webm"
                    } else if ctype.contains("avi") {
                        ".avi"
                    } else {
                        ".mkv"
                    }
                    .to_string()
                });
            it.path = self.final_path(it, &ext).to_string_lossy().into_owned();
            part = Some(part_of(Path::new(&it.path)));
        }
        let part = part.unwrap();
        if total > 0 {
            it.size = total;
        }
        if let Some(p) = part.parent() {
            std::fs::create_dir_all(p)?;
        }
        if total > 0 {
            let free = torrent::free_space(part.parent().unwrap_or(Path::new(".")));
            if free > 0 && (free as i64) < total - offset + RESERVE_BYTES as i64 {
                let need = human_size((total - offset) as u64);
                let avail = human_size(free);
                return Err(Fail::User(if crate::i18n::is_sr() {
                    format!("Nema dovoljno prostora na disku (treba {need}, slobodno {avail}).")
                } else {
                    format!("Not enough disk space (need {need}, free {avail}).")
                }));
            }
        }
        let (p2, s2) = (it.path.clone(), it.size);
        self.update(&it.id, |x| {
            x.path = p2;
            x.size = s2;
        });
        let resume = offset > 0 && part.exists();
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(!resume).open(&part)?;
        if resume {
            f.seek(SeekFrom::Start(offset as u64))?;
            f.set_len(offset as u64)?;
        }
        let mut done = offset;
        it.safe = offset;
        it.done = done;
        let id = it.id.clone();
        self.update(&id, |x| {
            x.safe = offset;
            x.done = offset;
            x.phase.clear();
        });
        let mut reader = resp.reader();
        let mut buf = vec![0u8; CHUNK];
        let mut last_note = Instant::now();
        let mut last_sync = last_note;
        let (mut win_t, mut win_b) = (last_note, done);
        let res = (|| -> Result<(), Fail> {
            loop {
                if stop.load(Ordering::SeqCst) {
                    return Err(Fail::Stopped);
                }
                let n = reader.read(&mut buf).map_err(|e| Fail::Io(e.to_string()))?;
                if n == 0 {
                    break;
                }
                f.write_all(&buf[..n])?;
                done += n as i64;
                let now = Instant::now();
                let mut speed = None;
                if now.duration_since(win_t).as_secs_f64() >= 1.5 {
                    speed = Some(((done - win_b) as f64 / now.duration_since(win_t).as_secs_f64()) as i64);
                    win_t = now;
                    win_b = done;
                }
                let do_sync = now.duration_since(last_sync).as_secs_f64() >= 3.0;
                if do_sync && f.sync_data().is_ok() {
                    it.safe = done;
                }
                let safe = it.safe;
                self.update(&id, |x| {
                    x.done = done;
                    x.safe = safe;
                    if let Some(s) = speed {
                        x.speed = s;
                    }
                });
                if do_sync {
                    last_sync = now;
                    self.progress(true);
                } else if now.duration_since(last_note).as_secs_f64() >= 0.5 {
                    last_note = now;
                    self.progress(false);
                }
            }
            Ok(())
        })();
        // i pri prekidu/pauzi: preuzeti deo ostaje upotrebljiv za nastavak
        if f.sync_data().is_ok() {
            it.safe = done;
            let s = done;
            self.update(&id, |x| x.safe = s);
        }
        it.done = done;
        res?;
        if total > 0 && done < total {
            return Err(Fail::Io(crate::i18n::tr("connection dropped before end of file", "veza je prekinuta pre kraja fajla").into()));
        }
        if total == 0 {
            // bez najavljene dužine kraj veze izgleda isto kao kraj fajla
            if it.expected > 0 && (done as f64) < it.expected as f64 * 0.98 {
                return Err(Fail::Io(crate::i18n::tr("connection dropped before end of file", "veza je prekinuta pre kraja fajla").into()));
            }
            it.size = done;
            self.update(&id, |x| x.size = done);
        }
        drop(f);
        self.finish_part(it, &part)
    }

    // --- torrent --------------------------------------------------------------------------------

    fn run_torrent(&self, mut it: Item, stop: &AtomicBool) -> Result<(), Fail> {
        let staging = if it.tmp.is_empty() { self.root().join(STAGING) } else { PathBuf::from(&it.tmp) };
        if it.tmp.is_empty() {
            it.tmp = staging.to_string_lossy().into_owned();
            let t = it.tmp.clone();
            self.update(&it.id, |x| x.tmp = t);
        }
        std::fs::create_dir_all(&staging)?;
        let id = it.id.clone();
        let mut win = Instant::now();
        let mut on_status = |phase: &str, done: i64, size: i64, speed: i64, peers: i64| {
            self.update(&id, |x| {
                x.phase = phase.to_string();
                x.done = done;
                x.size = size;
                x.speed = speed;
                x.peers = peers;
            });
            if win.elapsed().as_secs_f64() >= 0.5 {
                win = Instant::now();
                self.progress(false);
            }
        };
        let it2 = it.clone();
        let mut path_now = it.path.clone();
        let mut dest_for = |name: &str| -> PathBuf {
            if path_now.is_empty() {
                let ext = ext_of(Some(name)).or_else(|| Path::new(name).extension().map(|e| format!(".{}", e.to_string_lossy()))).unwrap_or_else(|| ".mkv".into());
                path_now = self.final_path(&it2, &ext).to_string_lossy().into_owned();
            }
            let mut final_ = PathBuf::from(&path_now);
            if final_.exists() {
                final_ = unique(&final_);
                path_now = final_.to_string_lossy().into_owned();
            }
            let p = path_now.clone();
            self.update(&it2.id, |x| x.path = p);
            final_
        };
        let path = self.torrents.fetch(&it, &staging, stop, &mut on_status, &mut dest_for)?;
        self.update(&it.id, |x| {
            x.path = path.clone();
            x.done = x.size;
        });
        it.path = path;
        // ostaci (drugi fajlovi paketa, delovi) se brišu kad paket više nikome ne treba
        self.discard_torrent_data(&it);
        Ok(())
    }

    // --- putanje --------------------------------------------------------------------------------

    fn final_path(&self, it: &Item, ext: &str) -> PathBuf {
        let root = self.root();
        let (d, base) = if it.type_ == "movie" {
            (root.join("Filmovi"), safe_name(&it.name, 120))
        } else {
            let show = safe_name(&it.name, 120);
            let d = if it.season > 0 {
                root.join("Serije").join(&show).join(format!("Sezona {}", it.season))
            } else if it.season == 0 {
                root.join("Serije").join(&show).join("Specijali")
            } else {
                root.join("Serije").join(&show)
            };
            let code = if it.season >= 0 && it.episode >= 0 {
                format!("S{:02}E{:02}", it.season, it.episode)
            } else if !it.label.is_empty() {
                it.label.split(" · ").next().unwrap_or("").to_string()
            } else {
                it.video_id.clone()
            };
            let t = if it.title.is_empty() { String::new() } else { format!(" - {}", it.title) };
            (d, safe_name(&format!("{} - {code}{t}", it.name), 120))
        };
        unique(&d.join(format!("{base}{ext}")))
    }
}

fn rand_u64() -> u64 {
    static C: OnceLock<AtomicU64> = OnceLock::new();
    let c = C.get_or_init(|| AtomicU64::new(now_ms() as u64 ^ (std::process::id() as u64) << 32));
    let mut x = c.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::SeqCst);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names() {
        assert_eq!(safe_name("A: B/C?", 120), "A B C");
        assert_eq!(safe_name("CON", 120), "CON video");
        assert_eq!(safe_name("...", 120), "Video");
        assert_eq!(human_size(1536), "2 KB"); // kao Python: KB bez decimala
        assert_eq!(human_size(1536 * 1024), "1,5 MB");
        assert_eq!(human_size(10 * 1024 * 1024 * 1024), "10,0 GB");
        assert_eq!(disposition_name(Some("attachment; filename=\"Film.2020.mkv\"")).as_deref(), Some("Film.2020.mkv"));
        assert_eq!(disposition_name(Some("attachment; filename*=UTF-8''Kum%20%C5%A0.mkv")).as_deref(), Some("Kum Š.mkv"));
        assert_eq!(ext_of(Some("/a/b/Film%20x.MKV")).as_deref(), Some(".mkv"));
        assert!(valid_hash("ABCDEF0123456789ABCDEF0123456789ABCDEF01").is_some());
        assert!(valid_hash("../x").is_none());
    }
}
