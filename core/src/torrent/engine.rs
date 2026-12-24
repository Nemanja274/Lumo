//! Torrent za gledanje: klizni prozor preuzimanja ispred pozicije čitanja (kao engine.py).

use super::*;
use crate::torrent::server;
use librqbit::file_info::FileInfo;
use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse, ManagedTorrent, Session, SessionOptions};
pub type ManagedTorrentHandle = Arc<ManagedTorrent>;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

// Koliko se preuzima unapred od pozicije čitanja: ~4 min videa po prosečnom bitrate-u fajla
// (dok plejer ne javi trajanje: 128 MB), najviše 1,5 GB (Android 768 MB) i četvrtina slobodnog mesta.
pub const WINDOW_MIN_BYTES: u64 = 128 * 1024 * 1024;
pub const WINDOW_AHEAD_MS: u64 = 240_000;
pub const PRELOAD_HEAD_BYTES: u64 = 2 * 1024 * 1024;
pub const PRELOAD_TAIL_BYTES: u64 = 2 * 1024 * 1024;
pub const METADATA_TIMEOUT_MS: u64 = 90_000;
/// Početak fajla se ne pomera ovoliko dugo (nijedan bajt): torrent je praktično mrtav.
pub const PRELOAD_STALL_MS: u64 = 120_000;
pub const LINGER_MS: u64 = if cfg!(all(target_os = "android", target_pointer_width = "32")) {
    20_000
} else if cfg!(target_os = "android") {
    45_000
} else {
    90_000
};
pub const SESSION_IDLE_MS: u64 = if cfg!(all(target_os = "android", target_pointer_width = "32")) {
    30_000
} else if cfg!(target_os = "android") {
    60_000
} else {
    180_000
};

fn window_max_bytes() -> u64 {
    if crate::prefs::is_low_ram_android() {
        256 * 1024 * 1024
    } else if crate::paths::is_android() {
        768 * 1024 * 1024
    } else {
        1536 * 1024 * 1024
    }
}

fn peer_limit_for_device(android_cap: usize, desktop_cap: usize) -> usize {
    if crate::prefs::is_low_ram_android() {
        40
    } else if crate::paths::is_android() {
        android_cap
    } else {
        desktop_cap
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Starting,
    Metadata,
    Buffering,
    Ready,
}

/// Stanje pripreme torrenta (za prikaz u plejeru).
#[derive(Debug, Clone)]
pub struct TorrentStatus {
    pub stage: Stage,
    pub peers: usize,
    pub seeds: usize,
    /// bajtova u sekundi
    pub download_rate: u64,
    pub buffer_progress: f64,
    pub file_name: Option<String>,
    pub file_size: u64,
}

#[derive(Debug, Clone)]
pub struct PreparedFile {
    pub hash: String,
    pub file_index: usize,
    pub name: String,
    pub size: u64,
    /// slobodan prostor na disku u trenutku pokretanja
    pub free_bytes: u64,
}

#[derive(Debug)]
pub enum TorrentError {
    Cancelled,
    Msg(String),
}

impl std::fmt::Display for TorrentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TorrentError::Cancelled => f.write_str(crate::i18n::tr("Cancelled", "Otkazano")),
            TorrentError::Msg(m) => write!(f, "{m}"),
        }
    }
}

fn err(m: impl Into<String>) -> TorrentError {
    TorrentError::Msg(m.into())
}

/// Izabrani fajl i klizni prozor (pod bravom).
#[derive(Debug, Clone, Default)]
pub struct Sel {
    pub file_index: i64,
    pub file_size: u64,
    pub path: Option<PathBuf>,
    pub abs_offset: u64,
    pub piece_len: u64,
    pub first: u32,
    pub last: u32,
    /// Prvi deo indeksa na kraju fajla (preuzet pre starta); čitanje odatle ne pomera prozor.
    pub tail_first: u32,
    pub window_pieces: u32,
    pub last_cur: i64,
    pub last_end: i64,
    pub duration_ms: i64,
}

pub struct Active {
    pub hash: String,
    pub handle: ManagedTorrentHandle,
    pub sel: Mutex<Sel>,
    refs: Mutex<usize>,
    remove_token: AtomicU64,
    /// Svaki novi HTTP zahtev dobija novu generaciju; samo najnoviji čitač pomera prozor.
    gen: AtomicU64,
    pub removed: AtomicBool,
}

impl Active {
    pub fn next_gen(&self) -> u64 {
        self.gen.fetch_add(1, Ordering::SeqCst) + 1
    }
    pub fn gen(&self) -> u64 {
        self.gen.load(Ordering::SeqCst)
    }
    pub fn have(&self, piece: u32) -> bool {
        self.handle.has_piece(piece)
    }
    pub fn valid(&self) -> bool {
        !self.removed.load(Ordering::SeqCst)
    }
    /// Deo je u planu preuzimanja (prozor ili kraj fajla).
    pub fn planned(&self, piece: u32) -> bool {
        let s = self.sel.lock();
        let end = if s.last_end >= 0 { s.last_end as u32 } else { s.first };
        let cur = if s.last_cur >= 0 { s.last_cur as u32 } else { s.first };
        (piece >= cur && piece <= end) || (piece >= s.tail_first.min(s.last) && piece <= s.last)
    }
    pub fn error(&self) -> Option<String> {
        if !self.valid() {
            return Some("torrent uklonjen".into());
        }
        self.handle.stats().error
    }
}

struct St {
    session: Option<Arc<Session>>,
    session_privacy_gen: u64,
    torrents: HashMap<String, Arc<Active>>,
    idle_token: u64,
}

pub struct TorrentEngine {
    st: Mutex<St>,
    save_dir: Mutex<Option<PathBuf>>,
    state_file: Mutex<Option<PathBuf>>,
}

pub fn engine() -> &'static TorrentEngine {
    static E: std::sync::OnceLock<TorrentEngine> = std::sync::OnceLock::new();
    E.get_or_init(|| TorrentEngine {
        st: Mutex::new(St { session: None, session_privacy_gen: 0, torrents: HashMap::new(), idle_token: 0 }),
        save_dir: Mutex::new(None),
        state_file: Mutex::new(None),
    })
}

pub fn listen_opts(port: u16) -> librqbit::ListenerOptions {
    librqbit::ListenerOptions {
        mode: librqbit::ListenerMode::TcpAndUtp,
        listen_addr: (std::net::Ipv6Addr::UNSPECIFIED, port).into(),
        enable_upnp_port_forwarding: true,
        ..Default::default()
    }
}

pub fn session_opts(dht_file: Option<PathBuf>, port: u16) -> SessionOptions {
    SessionOptions {
        dht: Some(librqbit::DhtSessionConfig {
            bootstrap_addrs: None,
            port: None,
            persistence: dht_file.map(|f| librqbit::dht::DhtPersistenceConfig { dump_interval: Some(Duration::from_secs(120)), config_filename: Some(f) }),
        }),
        persistence: None,
        fastresume: false,
        listen: Some(listen_opts(port)),
        peer_limit: Some(peer_limit_for_device(120, 200)),
        ..Default::default()
    }
}

/// Pokreće librqbit sesiju, od punog podešavanja ka skromnijem: IPv6+IPv4 → samo IPv4 (sistem bez
/// IPv6, npr. kernel sa `ipv6.disable=1`) → bez sačuvanog DHT stanja, slučajan port (oštećen fajl,
/// zauzet port) → bez dolaznih veza → bez DHT-a (samo trackeri iz izvora). Za strim su dovoljne
/// odlazne veze ka seederima, pa sesija radi i kad port ili DHT ne mogu da se otvore.
pub fn start_session(dir: &std::path::Path, dht_file: Option<PathBuf>, port: u16) -> Result<Arc<Session>, String> {
    if crate::privacy::is_enabled() {
        // Režim privatnosti: bez seedovanja (disable_upload), bez LSD multicast-a na LAN-u,
        // bez dolaznog porta i UPnP-a, nasumičan peer_id, sakriven naziv klijenta, bez čuvanja DHT-a na disk.
        let socks = crate::privacy::active_socks_proxy();
        if let Some(proxy_url) = socks {
            // Sa SOCKS5 proxijem: striktno bez DHT-a (UDP bi zaobišao proxy) i bez fallback-a na direktnu vezu!
            let mut o = SessionOptions {
                dht: None,
                persistence: None,
                fastresume: false,
                listen: None,
                connect: Some(librqbit::ConnectionOptions { proxy_url: Some(proxy_url), enable_tcp: true, peer_opts: None }),
                peer_id: Some(librqbit_core::Id20::new(crate::privacy::random_peer_id())),
                peer_limit: Some(peer_limit_for_device(100, 160)),
                disable_upload: true,
                disable_local_service_discovery: true,
                client_name_and_version: Some(String::new()),
                ..Default::default()
            };
            o.ipv4_only = true;
            return rt().block_on(Session::new_with_opts(dir.to_path_buf(), o)).map_err(|e| format!("{e:#}"));
        }
        // Režim privatnosti bez SOCKS5 proxija: ojačan torrent bez seedovanja, UPnP, LSD i otvorenog porta.
        let attempts = [(false, true), (true, true), (true, false)];
        let mut first_err = None;
        for (v4, dht) in attempts {
            let o = SessionOptions {
                dht: if dht {
                    Some(librqbit::DhtSessionConfig { bootstrap_addrs: None, port: None, persistence: None })
                } else {
                    None
                },
                persistence: None,
                fastresume: false,
                listen: None,
                peer_id: Some(librqbit_core::Id20::new(crate::privacy::random_peer_id())),
                peer_limit: Some(peer_limit_for_device(100, 180)),
                disable_upload: true,
                disable_local_service_discovery: true,
                ipv4_only: v4,
                client_name_and_version: Some(String::new()),
                ..Default::default()
            };
            match rt().block_on(Session::new_with_opts(dir.to_path_buf(), o)) {
                Ok(s) => return Ok(s),
                Err(e) => {
                    first_err.get_or_insert_with(|| format!("{e:#}"));
                }
            }
        }
        return Err(first_err.unwrap_or_default());
    }

    // (samo IPv4, dolazne veze, DHT, sačuvan DHT, port)
    let attempts = [
        (false, true, true, true, port),
        (true, true, true, true, port),
        (true, true, true, false, 0),
        (true, false, true, false, 0),
        (true, false, false, false, 0),
    ];
    let mut first_err = None;
    for (v4, listen, dht, persist, p) in attempts {
        let mut o = session_opts(if persist { dht_file.clone() } else { None }, p);
        o.ipv4_only = v4;
        o.listen = if listen {
            o.listen.map(|mut l| {
                l.ipv4_only = v4;
                l
            })
        } else {
            None
        };
        if !dht {
            o.dht = None;
        }
        match rt().block_on(Session::new_with_opts(dir.to_path_buf(), o)) {
            Ok(s) => return Ok(s),
            Err(e) => {
                first_err.get_or_insert_with(|| format!("{e:#}"));
            }
        }
    }
    Err(first_err.unwrap_or_default())
}

impl TorrentEngine {
    /// Samo postavlja folder i čisti ostatke prethodnog rada.
    pub fn init(&self, cache_dir: PathBuf) {
        let d = cache_dir.join("torrents");
        let dht_file = cache_dir.join("torrent-dht.json");
        *self.save_dir.lock() = Some(d.clone());
        *self.state_file.lock() = Some(dht_file.clone());
        if crate::privacy::is_enabled() {
            let _ = std::fs::remove_file(&dht_file);
        }
        let _ = std::thread::Builder::new().name("torrent-clean".into()).spawn(move || {
            if engine().st.lock().torrents.is_empty() {
                let _ = std::fs::remove_dir_all(&d);
            }
            let _ = std::fs::create_dir_all(&d);
        });
    }

    /// Primenjuje izmenu režima privatnosti / proxija: briše sačuvano DHT stanje i zatvara neaktivnu sesiju.
    pub fn reload_privacy(&self) {
        if crate::privacy::is_enabled() {
            if let Some(f) = self.state_file.lock().clone() {
                let _ = std::fs::remove_file(f);
            }
        }
        let old = {
            let mut st = self.st.lock();
            if st.torrents.is_empty() {
                st.session.take()
            } else {
                None
            }
        };
        if let Some(s) = old {
            let _ = std::thread::Builder::new().name("torrent-privacy-stop".into()).spawn(move || {
                rt().block_on(s.stop());
            });
        }
    }

    pub fn is_available(&self) -> bool {
        true
    }

    fn ensure_session(&self) -> Result<Arc<Session>, TorrentError> {
        use crate::i18n::tr;
        let gen = crate::privacy::generation();
        let stale = {
            let mut st = self.st.lock();
            if let Some(s) = st.session.clone() {
                if st.session_privacy_gen == gen || !st.torrents.is_empty() {
                    return Ok(s);
                }
                st.session.take()
            } else {
                None
            }
        };
        if let Some(old) = stale {
            let _ = std::thread::Builder::new().name("torrent-privacy-stop".into()).spawn(move || {
                rt().block_on(old.stop());
            });
        }
        let dir = self.save_dir.lock().clone().ok_or_else(|| err(tr("Engine is not initialized.", "Engine nije inicijalizovan.")))?;
        let _ = std::fs::create_dir_all(&dir);
        let dht = self.state_file.lock().clone();
        let s = start_session(&dir, dht, 0).map_err(|e| err(format!("{}: {e}", tr("Torrent session failed to start", "Torrent sesija nije pokrenuta"))))?;
        let mut st = self.st.lock();
        if let Some(existing) = st.session.clone() {
            return Ok(existing);
        }
        st.session = Some(s.clone());
        st.session_privacy_gen = gen;
        Ok(s)
    }

    /// Pokreće sesiju unapred (DHT, mapiranje porta) dok korisnik bira izvor.
    pub fn warm_up(&self) {
        if self.save_dir.lock().is_none() || self.st.lock().session.is_some() {
            return;
        }
        let _ = std::thread::Builder::new().name("torrent-warmup".into()).spawn(|| {
            let e = engine();
            if e.ensure_session().is_ok() && e.st.lock().torrents.is_empty() {
                e.schedule_idle_stop();
            }
        });
    }

    /// Dodaje torrent, čeka metadata, bira fajl i preuzima početak i kraj fajla. Blokirajuće.
    pub fn prepare(
        &self,
        raw_hash: &str,
        file_idx: Option<i64>,
        trackers: &[String],
        hint: Option<&str>,
        on_status: &mut dyn FnMut(TorrentStatus),
        cancel: &AtomicBool,
    ) -> Result<PreparedFile, TorrentError> {
        let h = normalize_hash(raw_hash);
        let check = || if cancel.load(Ordering::SeqCst) { Err(TorrentError::Cancelled) } else { Ok(()) };
        let status = |stage, a: Option<&Active>, prog: f64, name: Option<String>, size: u64| {
            let (peers, rate) = a.map(|a| peers_and_rate(&a.handle)).unwrap_or((0, 0));
            TorrentStatus { stage, peers, seeds: 0, download_rate: rate, buffer_progress: prog, file_name: name, file_size: size }
        };
        on_status(status(Stage::Starting, None, 0.0, None, 0));
        check()?;
        let a = self.acquire(&h, trackers, hint, on_status, cancel)?;
        let res = (|| -> Result<PreparedFile, TorrentError> {
            use crate::i18n::tr;
            let files: Vec<FileInfo> = a.handle.with_metadata(|m| m.file_infos.clone()).map_err(|_| err(tr("Metadata is not available.", "Metadata nije dostupna.")))?;
            let entries: Vec<FileEntry> = files
                .iter()
                .map(|f| FileEntry { name: f.relative_filename.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), size: f.len, pad: f.attrs.padding })
                .collect();
            let idx = choose_file(&entries, file_idx, hint).ok_or_else(|| err(tr("Torrent has no playable file.", "Torrent nema fajl za reprodukciju.")))?;
            let size = entries[idx].size;
            let name = entries[idx].name.clone();
            let free = free_space(&a.handle.output_folder().to_path_buf());
            if free > 0 && free < size.min(300 * 1024 * 1024) {
                return Err(err(format!("{} ({} MB).", tr("Not enough free disk space", "Nema dovoljno slobodnog prostora"), free / (1024 * 1024))));
            }
            self.select_file(&a, idx, &files)?;
            // Početak i kraj fajla (MKV/MP4 zaglavlja) pre starta plejera
            let needed = preload_pieces(&a.sel.lock());
            let started = Instant::now();
            let mut last_done = 0u64;
            let mut last_progress = Instant::now();
            loop {
                check()?;
                let have = needed.iter().filter(|p| a.have(**p)).count();
                if have == needed.len() {
                    break;
                }
                let st = a.handle.stats();
                if let Some(e) = st.error {
                    return Err(err(format!("{}: {e}", tr("Torrent error", "Greška torrenta"))));
                }
                if st.progress_bytes != last_done {
                    last_done = st.progress_bytes;
                    last_progress = Instant::now();
                } else if last_progress.elapsed() > Duration::from_millis(PRELOAD_STALL_MS) {
                    return Err(err(tr(
                        "Download is not progressing (no active peers). Try another source.",
                        "Preuzimanje ne napreduje (nema aktivnih peer-ova). Probaj drugi izvor.",
                    )));
                }
                let _ = started;
                on_status(status(Stage::Buffering, Some(&a), have as f64 / needed.len().max(1) as f64, Some(name.clone()), size));
                std::thread::sleep(Duration::from_millis(300));
            }
            on_status(TorrentStatus { stage: Stage::Ready, peers: 0, seeds: 0, download_rate: 0, buffer_progress: 1.0, file_name: Some(name.clone()), file_size: size });
            Ok(PreparedFile { hash: h.clone(), file_index: idx, name, size, free_bytes: free })
        })();
        if res.is_err() {
            self.release(&h);
        }
        res
    }

    fn acquire(&self, h: &str, trackers: &[String], name: Option<&str>, on_status: &mut dyn FnMut(TorrentStatus), cancel: &AtomicBool) -> Result<Arc<Active>, TorrentError> {
        {
            let mut st = self.st.lock();
            st.idle_token += 1; // otkazuje gašenje sesije
            if let Some(a) = st.torrents.get(h).cloned() {
                if a.valid() {
                    a.remove_token.fetch_add(1, Ordering::SeqCst);
                    *a.refs.lock() += 1;
                    return Ok(a);
                }
                st.torrents.remove(h);
            }
        }
        let ses = self.ensure_session()?;
        let dir = self.save_dir.lock().clone().ok_or_else(|| err(crate::i18n::tr("Engine is not initialized.", "Engine nije inicijalizovan.")))?.join(h);
        let m = magnet(h, trackers, name);
        let opts = AddTorrentOptions { paused: true, overwrite: true, output_folder: Some(dir.to_string_lossy().into_owned()), ..Default::default() };
        let ses2 = ses.clone();
        let jh = rt().spawn(async move { ses2.add_torrent(AddTorrent::from_url(m), Some(opts)).await });
        let started = Instant::now();
        while !jh.is_finished() {
            if cancel.load(Ordering::SeqCst) {
                jh.abort();
                self.maybe_idle();
                return Err(TorrentError::Cancelled);
            }
            if started.elapsed() > Duration::from_millis(METADATA_TIMEOUT_MS) {
                jh.abort();
                self.maybe_idle();
                return Err(err(crate::i18n::tr(
                    "Not enough peers (torrent may be dead). Try another source.",
                    "Nema dovoljno peer-ova (torrent je možda mrtav). Probaj drugi izvor.",
                )));
            }
            on_status(TorrentStatus { stage: Stage::Metadata, peers: 0, seeds: 0, download_rate: 0, buffer_progress: 0.0, file_name: None, file_size: 0 });
            std::thread::sleep(Duration::from_millis(300));
        }
        let add_fail = crate::i18n::tr("Could not add torrent.", "Torrent nije moguće dodati.");
        let resp = rt().block_on(jh).map_err(|_| err(add_fail))?;
        let handle = match resp {
            Ok(AddTorrentResponse::Added(_, h)) | Ok(AddTorrentResponse::AlreadyManaged(_, h)) => h,
            Ok(_) => return Err(err(add_fail)),
            Err(e) => {
                self.maybe_idle();
                return Err(err(format!("{}: {e}", crate::i18n::tr("Could not add torrent", "Torrent nije moguće dodati"))));
            }
        };
        let a = Arc::new(Active {
            hash: h.to_string(),
            handle,
            sel: Mutex::new(Sel { file_index: -1, last_cur: -1, last_end: -1, ..Default::default() }),
            refs: Mutex::new(1),
            remove_token: AtomicU64::new(0),
            gen: AtomicU64::new(0),
            removed: AtomicBool::new(false),
        });
        self.st.lock().torrents.insert(h.to_string(), a.clone());
        Ok(a)
    }

    fn maybe_idle(&self) {
        if self.st.lock().torrents.is_empty() {
            self.schedule_idle_stop();
        }
    }

    /// Postavlja izabrani fajl: ostali se ne preuzimaju, od izabranog samo prozor na početku.
    fn select_file(&self, a: &Arc<Active>, idx: usize, files: &[FileInfo]) -> Result<(), TorrentError> {
        use crate::i18n::tr;
        let ses = self.st.lock().session.clone().ok_or_else(|| err(tr("Session is not started.", "Sesija nije pokrenuta.")))?;
        let f = &files[idx];
        let piece_len = a.handle.with_metadata(|m| m.info.lengths().default_piece_length() as u64).unwrap_or(16384);
        {
            let mut s = a.sel.lock();
            s.file_index = idx as i64;
            s.file_size = f.len;
            s.path = Some(a.handle.output_folder().join(&f.relative_filename));
            s.abs_offset = f.offset_in_torrent;
            s.piece_len = piece_len;
            s.first = (f.offset_in_torrent / piece_len) as u32;
            s.last = ((f.offset_in_torrent + f.len.max(1) - 1) / piece_len) as u32;
            s.tail_first = ((f.offset_in_torrent + f.len.saturating_sub(PRELOAD_TAIL_BYTES)) / piece_len) as u32;
            s.duration_ms = 0;
            s.window_pieces = window_pieces_for(&s, self.save_dir.lock().as_deref());
            s.last_cur = -1;
            s.last_end = -1;
        }
        // Stari HTTP čitači (prethodna epizoda iz istog paketa) više ne smeju da pomeraju prozor.
        a.next_gen();
        let only: HashSet<usize> = [idx].into_iter().collect();
        let first = a.sel.lock().first;
        apply_window(a, first, true);
        rt().block_on(ses.update_only_files(&a.handle, &only)).map_err(|e| err(format!("{}: {e}", crate::i18n::tr("File selection failed", "Izbor fajla nije uspeo"))))?;
        if a.handle.is_paused() {
            rt().block_on(ses.unpause(&a.handle)).map_err(|e| err(format!("{}: {e}", crate::i18n::tr("Torrent failed to start", "Torrent nije pokrenut"))))?;
        }
        Ok(())
    }

    /// Pomeranje prozora prema poziciji čitanja (poziva HTTP server).
    pub fn on_read(&self, a: &Active, piece: u32) {
        // Plejer čita indeks sa kraja fajla (već preuzet pri pripremi): prozor ostaje gde je.
        let tail = a.sel.lock().tail_first;
        if piece >= tail && a.have(piece) {
            return;
        }
        apply_window(a, piece, false);
    }

    /// Plejer javlja trajanje videa: prozor unapred se tada meri vremenom (~4 min).
    pub fn set_duration(&self, raw_hash: &str, file_size: u64, duration_ms: i64) {
        if duration_ms <= 0 {
            return;
        }
        let Some(a) = self.find(raw_hash) else { return };
        let save = self.save_dir.lock().clone();
        let mut s = a.sel.lock();
        if s.file_size != file_size || s.duration_ms == duration_ms {
            return;
        }
        s.duration_ms = duration_ms;
        s.window_pieces = window_pieces_for(&s, save.as_deref());
        // Veći prozor odmah važi; manji od sledećeg skoka.
        if s.last_cur >= 0 {
            let end = (s.last + 0).min((s.last_cur as u32).saturating_add(s.window_pieces)) as i64;
            if end > s.last_end {
                s.last_end = end;
                let w = window_ranges(&s);
                drop(s);
                a.handle.set_piece_window(Some(w));
            }
        }
    }

    pub fn find(&self, h: &str) -> Option<Arc<Active>> {
        self.st.lock().torrents.get(&normalize_hash(h)).cloned()
    }

    pub fn status(&self, h: &str) -> Option<TorrentStatus> {
        let a = self.find(h)?;
        let (peers, rate) = peers_and_rate(&a.handle);
        let s = a.sel.lock();
        Some(TorrentStatus {
            stage: Stage::Ready,
            peers,
            seeds: 0,
            download_rate: rate,
            buffer_progress: 1.0,
            file_name: s.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()),
            file_size: s.file_size,
        })
    }

    pub fn url(&self, hash: &str, file_index: usize, peek: bool) -> String {
        server::server().url(hash, file_index, peek)
    }

    /// Plejer više ne koristi torrent: briše se posle kratkog čekanja (sledeća epizoda iz istog paketa).
    pub fn release(&self, raw_hash: &str) {
        let h = normalize_hash(raw_hash);
        let Some(a) = self.st.lock().torrents.get(&h).cloned() else { return };
        {
            let mut r = a.refs.lock();
            *r = r.saturating_sub(1);
            if *r > 0 {
                return;
            }
        }
        let token = a.remove_token.fetch_add(1, Ordering::SeqCst) + 1;
        rt().spawn(async move {
            tokio::time::sleep(Duration::from_millis(LINGER_MS)).await;
            if a.remove_token.load(Ordering::SeqCst) == token && *a.refs.lock() == 0 {
                engine().remove(&a.hash).await;
            }
        });
    }

    async fn remove(&self, h: &str) {
        let (a, ses) = {
            let mut st = self.st.lock();
            let Some(a) = st.torrents.get(h).cloned() else { return };
            if *a.refs.lock() > 0 {
                return;
            }
            st.torrents.remove(h);
            (a, st.session.clone())
        };
        a.removed.store(true, Ordering::SeqCst);
        if let Some(s) = ses {
            let _ = s.delete(a.handle.id().into(), true).await;
        }
        let dir = a.handle.output_folder().to_path_buf();
        let _ = tokio::fs::remove_dir_all(dir).await;
        self.maybe_idle();
    }

    /// Bez torrenta nekoliko minuta: gasi se cela sesija (oslobađa memoriju i mrežu).
    fn schedule_idle_stop(&self) {
        let token = {
            let mut st = self.st.lock();
            st.idle_token += 1;
            st.idle_token
        };
        rt().spawn(async move {
            tokio::time::sleep(Duration::from_millis(SESSION_IDLE_MS)).await;
            let e = engine();
            let ses = {
                let mut st = e.st.lock();
                if st.idle_token != token || !st.torrents.is_empty() {
                    return;
                }
                st.session.take()
            };
            if let Some(s) = ses {
                s.stop().await;
            }
            let d = e.save_dir.lock().clone();
            if let Some(d) = d {
                if let Ok(rd) = std::fs::read_dir(&d) {
                    for en in rd.flatten() {
                        let p = en.path();
                        let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
                    }
                }
            }
        });
    }

    /// Odmah gasi sesiju ako nema nijednog aktivnog ili nedavnog torrenta (manjak memorije na Androidu).
    pub fn trim_idle(&self) {
        let ses = {
            let mut st = self.st.lock();
            if !st.torrents.is_empty() {
                return;
            }
            st.idle_token += 1;
            st.session.take()
        };
        if let Some(s) = ses {
            rt().spawn(async move {
                s.stop().await;
            });
        }
    }

    /// Pri izlasku iz aplikacije: brišu se svi torrenti i preuzeti delovi.
    pub fn shutdown(&self) {
        let (ses, all) = {
            let mut st = self.st.lock();
            st.idle_token += 1;
            let all: Vec<Arc<Active>> = st.torrents.drain().map(|(_, a)| a).collect();
            (st.session.take(), all)
        };
        for a in &all {
            a.removed.store(true, Ordering::SeqCst);
        }
        if let Some(s) = ses {
            let _ = rt().block_on(async {
                tokio::time::timeout(Duration::from_secs(3), async {
                    for a in &all {
                        let _ = s.delete(a.handle.id().into(), true).await;
                    }
                    s.stop().await;
                })
                .await
            });
        }
        if let Some(d) = self.save_dir.lock().clone() {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

fn peers_and_rate(h: &ManagedTorrentHandle) -> (usize, u64) {
    let st = h.stats();
    match st.live {
        Some(l) => (l.snapshot.peer_stats.live as usize, (l.download_speed.mbps * 1024.0 * 1024.0) as u64),
        None => (0, 0),
    }
}

fn preload_pieces(s: &Sel) -> Vec<u32> {
    let mut out: Vec<u32> = vec![];
    if s.piece_len == 0 {
        return out;
    }
    let head_end = s.file_size.saturating_sub(1).min(PRELOAD_HEAD_BYTES);
    let head_last = ((s.abs_offset + head_end) / s.piece_len) as u32;
    for p in s.first..=head_last {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    for p in s.tail_first.min(s.last)..=s.last {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Broj delova prozora unapred: ~4 min videa (kad je trajanje poznato), u granicama bajtova i diska.
fn window_pieces_for(s: &Sel, save_dir: Option<&std::path::Path>) -> u32 {
    let mut b = WINDOW_MIN_BYTES;
    if s.duration_ms > 0 && s.file_size > 0 {
        b = (s.file_size as f64 / s.duration_ms as f64 * WINDOW_AHEAD_MS as f64) as u64;
        b = b.clamp(WINDOW_MIN_BYTES, window_max_bytes());
        let free = save_dir.map(free_space).unwrap_or(0);
        if free > 0 {
            b = b.min((free / 4).max(WINDOW_MIN_BYTES));
        }
    }
    (b / s.piece_len.max(1)).clamp(4, 8000) as u32
}

fn window_ranges(s: &Sel) -> Vec<std::ops::Range<u32>> {
    let cur = if s.last_cur >= 0 { s.last_cur as u32 } else { s.first };
    let end = if s.last_end >= 0 { s.last_end as u32 } else { cur };
    // Kraj fajla (indeks/metadata kontejnera) uvek ostaje dostupan.
    let tail = s.tail_first.min(s.last.saturating_sub(1)).max(s.first);
    vec![cur..end + 1, tail..s.last + 1]
}

/// Klizni prozor: [pozicija čitanja, + window_pieces] i kraj fajla.
fn apply_window(a: &Active, cur: u32, force: bool) {
    let w = {
        let mut s = a.sel.lock();
        let c = cur.clamp(s.first, s.last.max(s.first));
        if !force && c as i64 == s.last_cur {
            return;
        }
        let end = s.last.min(c.saturating_add(s.window_pieces));
        // Vraćanje unazad kroz već preuzet deo: prozor ispred ostaje važeći.
        let back_through_have = !force && s.last_cur >= 0 && (c as i64) < s.last_cur && (c..s.last_cur as u32).all(|p| a.have(p));
        let jump = force || s.last_cur < 0 || c as i64 > s.last_end || ((c as i64) < s.last_cur && !back_through_have) || (c as i64 > s.last_cur + 1 && !a.have(c));
        s.last_end = if jump { end as i64 } else { (end as i64).max(s.last_end) };
        s.last_cur = c as i64;
        window_ranges(&s)
    };
    a.handle.set_piece_window(Some(w));
}
