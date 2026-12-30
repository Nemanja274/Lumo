//! Uvod jedne epizode: zvuk → otisak (posebna nit niskog prioriteta) → prepoznavanje → rezultat.
//! Pri zatvaranju (sledeća epizoda, izlaz) uči i čuva znanje serije (port IntroService.kt /
//! intro_service.py). Sve što dira skladište serije ide redom kroz jednu nit (IntroStore::io).

use super::intro::{params as P, Db, IntroMatcher, IntroPrint, IntroRef, IntroResampler, IntroSeries, SeriesResult};
use crate::durable::{self, now_ms, SerialIo};
use crate::{http, paths};
use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub type OnAudio = Box<dyn Fn(Option<(i64, i64)>) + Send + Sync>;
pub type OnReady = Box<dyn Fn(Option<SeriesResult>, Option<Db>) + Send + Sync>;

enum Msg {
    Chunk(i64, Vec<f32>, bool),
    End,
}

const QUEUE: usize = if cfg!(target_os = "android") { 64 } else { 512 };
/// Posle 10,5 min se više ne sluša (uvod je ranije).
pub const LIMIT_US: i64 = (P::REC_FRAMES as i64 * P::HOP * 1_000_000 / P::FS) + 30_000_000;

struct Work {
    series: IntroSeries,
    matcher: Arc<Mutex<IntroMatcher>>,
    done_rx: Receiver<()>,
}

pub struct IntroSession {
    pub meta_id: String,
    pub video_id: String,
    on_audio: Arc<OnAudio>,
    on_ready: Arc<OnReady>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ready: AtomicBool,
    closed: AtomicBool,
    /// Online baza ili sačuvani rezultat već znaju tačan uvod za ovu epizodu.
    known_intro: AtomicBool,
    work: Mutex<Option<Work>>,
    /// Rezultat online baze za učenje.
    pub db_range: Mutex<Option<(i64, i64)>>,
    pub db_fetched: Mutex<Option<Db>>,
    pub duration_ms: AtomicI64,
    resampler: Mutex<(Option<IntroResampler>, i64, usize, bool)>,
}

impl IntroSession {
    pub fn new(meta_id: &str, video_id: &str, on_audio: OnAudio, on_ready: OnReady) -> Arc<IntroSession> {
        let (tx, rx) = bounded(QUEUE);
        Arc::new(IntroSession {
            meta_id: meta_id.to_string(),
            video_id: video_id.to_string(),
            on_audio: Arc::new(on_audio),
            on_ready: Arc::new(on_ready),
            tx,
            rx,
            ready: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            known_intro: AtomicBool::new(false),
            work: Mutex::new(None),
            db_range: Mutex::new(None),
            db_fetched: Mutex::new(None),
            duration_ms: AtomicI64::new(0),
            resampler: Mutex::new((None, 0, 0, false)),
        })
    }

    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn set_known_intro(&self, known: bool) {
        let was = self.known_intro.swap(known, Ordering::Relaxed);
        if known && !was {
            // Uvod je upravo pronađen (online baza / sačuvan rezultat): odmah zaustavi `lumo-intro`
            // radnu nit i oslobodi resampler umesto da čeka kraj epizode.
            self.resampler.lock().0 = None;
            if let Err(TrySendError::Full(_)) = self.tx.try_send(Msg::End) {
                while self.rx.try_recv().is_ok() {}
                let _ = self.tx.try_send(Msg::End);
            }
        }
    }

    /// Sesija još sluša (uvod je u prvih ~10 min epizode).
    /// Kada je uvod već poznat iz online baze ili ranijeg gledanja, ne pokreće se lokalni otisak
    /// i druga libmpv instanca može mirno da se parkira čim se titl sinhronizuje.
    pub fn needs_audio(&self, media_ms: Option<i64>) -> bool {
        if self.closed() || self.known_intro.load(Ordering::Relaxed) {
            return false;
        }
        match media_ms {
            Some(ms) if ms >= 0 => ms * 1000 < LIMIT_US,
            _ => true,
        }
    }

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        IntroStore::io().submit(move || {
            if me.closed() {
                return;
            }
            let s = IntroStore::load(&me.meta_id);
            let stored = s.results.get(&me.video_id).copied();
            let cached = s.db.get(&me.video_id).copied();
            if stored.is_some() || cached.is_some_and(|d| db_fresh(&d, now_ms()) && db_range(&d).is_some()) {
                me.known_intro.store(true, Ordering::Relaxed);
                if !me.closed() {
                    (me.on_ready)(stored, cached);
                }
                // Uvod za ovu epizodu je već poznat: ne pokreći `lumo-intro` nit ni IntroMatcher tabele.
                return;
            }
            // Ova epizoda se ne poredi sama sa sobom (ponovno gledanje), ali njen raniji snimak se nastavlja.
            let refs: Vec<_> = s.sigs.iter().cloned().chain(s.recs.iter().filter(|r| r.tag != me.video_id).cloned()).collect();
            let mut m = IntroMatcher::new(refs);
            if let Some(r) = s.recs.iter().find(|r| r.tag == me.video_id) {
                m.preload(&r.codes, &r.valid);
            }
            if !me.closed() {
                (me.on_ready)(stored, cached);
            }
            let matcher = Arc::new(Mutex::new(m));
            let (done_tx, done_rx) = bounded(1);
            let (rx, mm, w) = (me.rx.clone(), matcher.clone(), Arc::downgrade(&me));
            let stack = if crate::prefs::is_low_ram_android() { 256 * 1024 } else { 512 * 1024 };
            let spawned = std::thread::Builder::new().name("lumo-intro".into()).stack_size(stack).spawn(move || {
                lower_priority();
                Self::run_loop(rx, mm, w);
                let _ = done_tx.send(());
            });
            if spawned.is_ok() {
                *me.work.lock() = Some(Work { series: s, matcher, done_rx });
                me.ready.store(true, Ordering::SeqCst);
            }
        });
    }

    fn run_loop(rx: Receiver<Msg>, m: Arc<Mutex<IntroMatcher>>, me: std::sync::Weak<IntroSession>) {
        let mut print = IntroPrint::new();
        let mut version = m.lock().version;
        while let Ok(msg) = rx.recv() {
            let Msg::Chunk(start, data, reset) = msg else { break };
            let mut g = m.lock();
            print.feed(start, &data, reset, &mut |f, c, v| g.push(f, c, v));
            if g.version != version {
                version = g.version;
                let ms = g.current().map(|(a, b)| (P::frame_to_ms(a), P::frame_to_ms(b)));
                drop(g);
                if let Some(s) = me.upgrade() {
                    if !s.closed() {
                        (s.on_audio)(ms);
                    }
                }
            }
        }
    }

    /// PCM (s16 isprepleteno) iz niti za analizu zvuka.
    pub fn pcm(&self, samples: &[i16], media_us: i64, sample_rate: i64, channels: usize) {
        if !self.ready.load(Ordering::SeqCst) || self.closed() || self.known_intro.load(Ordering::Relaxed) || media_us < 0 || media_us > LIMIT_US {
            return;
        }
        let mut g = self.resampler.lock();
        let same = sample_rate == g.1 && channels == g.2;
        if g.0.is_none() || !same {
            // format koji ne ume: ne pokušava ponovo za svaki bafer
            if g.0.is_none() && same && g.3 {
                return;
            }
            g.1 = sample_rate;
            g.2 = channels;
            let mut r = IntroResampler::default();
            let ok = r.configure(sample_rate, channels);
            g.0 = ok.then_some(r);
            g.3 = !ok;
            if !ok {
                return;
            }
        }
        let tx = &self.tx;
        if let Some(r) = g.0.as_mut() {
            // pun red (radna nit kasni): komad se preskače — otisak to vidi kao rupu
            r.process(samples, media_us, &mut |(start, data, reset)| {
                let _ = tx.try_send(Msg::Chunk(start, data, reset));
            });
        }
    }

    pub fn discontinuity(&self) {
        if let Some(r) = self.resampler.lock().0.as_mut() {
            r.reset();
        }
    }

    /// Kraj epizode za ovu sesiju: dovrši obradu, nauči, sačuvaj (u pozadini).
    pub fn close(self: &Arc<Self>) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.clone();
        IntroStore::io().submit(move || {
            let Some(mut w) = me.work.lock().take() else { return };
            // Nikad blokirajuće: ako je radna nit stala, pun red bi zauvek zaključao skladište.
            if let Err(TrySendError::Full(_)) = me.tx.try_send(Msg::End) {
                while me.rx.try_recv().is_ok() {}
                let _ = me.tx.try_send(Msg::End);
            }
            // Radna nit još radi (zaostatak): bez učenja, da se podaci ne bi menjali istovremeno.
            if w.done_rx.recv_timeout(Duration::from_secs(10)).is_err() {
                return;
            }
            if let Some(db) = *me.db_fetched.lock() {
                w.series.db.insert(me.video_id.clone(), db);
            }
            let range = *me.db_range.lock();
            {
                let mut m = w.matcher.lock();
                w.series.learn(&me.video_id, &mut m, range, now_ms(), me.duration_ms.load(Ordering::SeqCst));
            }
            IntroStore::save(&w.series);
        });
    }
}

fn lower_priority() {
    #[cfg(unix)]
    unsafe {
        extern "C" {
            fn nice(inc: i32) -> i32;
        }
        let _ = nice(10);
    }
}

/// Znanje o uvodima po seriji (fajl po seriji: <podešavanja>/intro/<serija>.bin).
pub struct IntroStore;

pub const MAX_FILES: usize = 40;

impl IntroStore {
    /// Jedna nit za sve što čita/piše skladište: učenje prethodne epizode ide pre učitavanja sledeće.
    pub fn io() -> &'static SerialIo {
        static IO: OnceLock<SerialIo> = OnceLock::new();
        IO.get_or_init(|| SerialIo::new("lumo-intro-io"))
    }

    fn dir() -> PathBuf {
        paths::files_dir().join("intro")
    }

    fn file(meta_id: &str) -> PathBuf {
        let name: String = meta_id.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' }).take(80).collect();
        Self::dir().join(format!("{name}.bin"))
    }

    pub fn load(meta_id: &str) -> IntroSeries {
        if let Ok(b) = std::fs::read(Self::file(meta_id)) {
            if let Some(s) = IntroSeries::decode(&b) {
                if s.meta_id == meta_id {
                    return s;
                }
            }
        }
        IntroSeries::new(meta_id)
    }

    pub fn save(s: &IntroSeries) {
        let d = Self::dir();
        let _ = std::fs::create_dir_all(&d);
        durable::write_atomic_bytes(&Self::file(&s.meta_id), &s.encode(), false);
        if let Ok(rd) = std::fs::read_dir(&d) {
            let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".bin"))
                .map(|e| (e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), e.path()))
                .collect();
            if files.len() > MAX_FILES {
                files.sort();
                let n = files.len() - MAX_FILES;
                for (_, p) in files.into_iter().take(n) {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Javne baze uvoda koje održava zajednica: TheIntroDB (bira i verziju izdanja po trajanju) i IntroDB.

const THE_INTRO_DB: &str = "https://api.theintrodb.org/v4/media";
const INTRO_DB: &str = "https://api.introdb.app/segments";
const TIMEOUT: u64 = 8_000;

/// Nađen uvod se pamti 30 dana, "nema podataka" 3 dana (baze rastu).
pub fn db_fresh(d: &Db, now: i64) -> bool {
    now - d.time < if d.start_ms >= 0 { 30 * 86_400_000 } else { 3 * 86_400_000 }
}

pub fn episode_of(video_id: &str) -> Option<(String, i32, i32)> {
    let p: Vec<&str> = video_id.split(':').collect();
    if p.len() != 3 || !p[0].starts_with("tt") {
        return None;
    }
    Some((p[0].to_string(), p[1].parse().ok()?, p[2].parse().ok()?))
}

/// Kao JSONObject.optLong: broj (skraćen) ili string sa brojem, inače fallback.
fn opt_long(o: &serde_json::Value, name: &str, fallback: i64) -> i64 {
    match o.get(name) {
        Some(serde_json::Value::Number(n)) => n.as_i64().unwrap_or_else(|| n.as_f64().map(|f| f as i64).unwrap_or(fallback)),
        Some(serde_json::Value::String(s)) => s.trim().parse::<f64>().map(|f| f as i64).unwrap_or(fallback),
        _ => fallback,
    }
}

fn is_null(o: &serde_json::Value, name: &str) -> bool {
    matches!(o.get(name), None | Some(serde_json::Value::Null))
}

fn valid(st: i64, en: i64) -> Option<(i64, i64)> {
    (st >= 0 && en > st + 4_000 && en - st <= 300_000).then_some((st, en))
}

fn ms(o: &serde_json::Value, name: &str) -> i64 {
    let a = format!("{name}_ms");
    let b = format!("{name}_sec");
    if !is_null(o, &a) {
        opt_long(o, &a, -1)
    } else if !is_null(o, &b) {
        let v = match o.get(&b) {
            Some(serde_json::Value::Number(n)) => n.as_f64().unwrap_or(-1.0),
            Some(serde_json::Value::String(s)) => s.trim().parse().unwrap_or(-1.0),
            _ => -1.0,
        };
        (v * 1000.0) as i64
    } else {
        -1
    }
}

/// Ok(Some/None) = odgovor (i "nema podataka"); Err = greška mreže / ograničenje.
fn ask(f: impl FnOnce() -> Result<Option<(i64, i64)>, http::HttpError>) -> Result<Option<(i64, i64)>, ()> {
    match f() {
        Ok(v) => Ok(v),
        Err(e) if matches!(e.code(), Some(404) | Some(400)) => Ok(None),
        Err(_) => Err(()),
    }
}

fn the_intro_db(imdb: &str, season: i32, episode: i32, duration_ms: i64) -> Result<Option<(i64, i64)>, http::HttpError> {
    let mut url = format!("{THE_INTRO_DB}?imdb_id={imdb}&season={season}&episode={episode}");
    if duration_ms > 0 {
        url.push_str(&format!("&duration_ms={duration_ms}"));
    }
    let o = http::get_json_object(&url, TIMEOUT, false)?;
    let Some(arr) = o.get("intro").and_then(|a| a.as_array()) else { return Ok(None) };
    for seg in arr.iter().filter(|s| s.is_object()) {
        let st = if is_null(seg, "start_ms") { 0 } else { opt_long(seg, "start_ms", -1) };
        let en = if is_null(seg, "end_ms") { -1 } else { opt_long(seg, "end_ms", -1) };
        if let Some(v) = valid(st, en) {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

fn intro_db(imdb: &str, season: i32, episode: i32) -> Result<Option<(i64, i64)>, http::HttpError> {
    let o = http::get_json_object(&format!("{INTRO_DB}?imdb_id={imdb}&season={season}&episode={episode}"), TIMEOUT, false)?;
    let Some(seg) = o.get("intro").filter(|s| s.is_object()) else { return Ok(None) };
    Ok(valid(ms(seg, "start"), ms(seg, "end")))
}

/// Obe baze: presek kad se slažu; kad se ne slažu, TheIntroDB (vremena su za izdanje istog trajanja).
pub fn merge(a: Option<(i64, i64)>, b: Option<(i64, i64)>) -> Option<(i64, i64)> {
    let (Some(a), Some(b)) = (a, b) else { return a.or(b) };
    let s = a.0.max(b.0);
    let e = a.1.min(b.1);
    let shorter = (a.1 - a.0).min(b.1 - b.0);
    Some(if e - s >= shorter / 2 { (s, e) } else { a })
}

/// Obe baze paralelno. None = mreža ne radi (ne pamti se); Db.start_ms < 0 = baze nemaju uvod.
pub fn db_lookup(video_id: &str, duration_ms: i64) -> Option<Db> {
    let (imdb, season, episode) = episode_of(video_id)?;
    let now = now_ms();
    let (i2, s2, e2) = (imdb.clone(), season, episode);
    let h = std::thread::spawn(move || ask(|| intro_db(&i2, s2, e2)));
    let ra = ask(|| the_intro_db(&imdb, season, episode, duration_ms));
    let rb = h.join().unwrap_or(Err(()));
    if ra.is_err() && rb.is_err() {
        return None;
    }
    let m = merge(ra.ok().flatten(), rb.ok().flatten());
    Some(Db { start_ms: m.map(|x| x.0).unwrap_or(-1), end_ms: m.map(|x| x.1).unwrap_or(-1), time: now })
}

pub fn db_range(db: &Db) -> Option<(i64, i64)> {
    (db.start_ms >= 0 && db.end_ms > db.start_ms).then_some((db.start_ms, db.end_ms))
}

#[allow(dead_code)]
fn _unused(_: &IntroRef) {}
