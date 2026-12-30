//! Analiza zvuka za automatsku sinhronizaciju titla i prepoznavanje uvoda (kao analysis.py).
//!
//! libmpv ne daje dekodirani zvuk aplikaciji, pa druga (nevidljiva) mpv instanca dekodira samo
//! audio zapis istog videa i piše PCM (s16, 16 kHz, izvorni raspored kanala) u cev (FIFO na
//! Linuxu/Androidu, imenovana cev na Windowsu):
//! - torrent: čita se lokalni fajl preko servera u režimu "peek" (ne pomera prozor preuzimanja),
//! - HTTP izvor: isti link, druga veza (samo dok je analiza potrebna). Reprodukcija ima prednost:
//!   dok plejer puni bafer, analiza ne čita (hold).
//! Analiza ide ispred reprodukcije (do LOOKAHEAD_MS), pa je uvod poznat i pre nego što počne, a
//! SyncTracker zna pomak titla i za deo koji tek dolazi.

use super::mpv::{self, Mpv};
use lumo_core::subs::intro_service::IntroSession;
use lumo_core::subs::subsync::{SpeechMeter, SpeechTimeline};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

// Analiza ide do 150 s unapred i na 32-bitnom Androidu: SyncTracker traži 90–150 s za proveru
// FPS brzine (SCALE_MIN_S), verifikaciju skokova i samopopravku (SpeechTimeline za 150 s je ~30 KB,
// dok mpv demuxer na Androidu ostaje ograničen na 1 MiB).
pub const LOOKAHEAD_MS: i64 = 150_000;
pub const BEHIND_RESTART_MS: i64 = 12_000;
const RETRY_MS: u64 = 4_000;
const PARK_AFTER_S: f64 = if cfg!(target_os = "android") { 5.0 } else { 10.0 };
const HOLD_POLL_MS: u64 = 250;
pub const RATE: i64 = 16_000;

// ------------------------------------------------------------------------------------------------
// primalac PCM-a: govor (auto-sinhronizacija) + uvod

/// Zajedničko stanje plejera i niti za analizu (kao SpeechTap + SpeechTapSink na Androidu).
pub struct SpeechTap {
    pub timeline: Arc<SpeechTimeline>,
    pub enabled: AtomicBool,
    /// vreme medija (ms) poslednjeg obrađenog zvuka
    pub last_media_ms: AtomicI64,
    meter: Mutex<(SpeechMeter, bool, (i64, usize))>,
    pub intro: Mutex<Option<Arc<IntroSession>>>,
    fmt: Mutex<(i64, usize)>,
}

impl Default for SpeechTap {
    fn default() -> Self {
        SpeechTap {
            timeline: Arc::new(SpeechTimeline::new()),
            enabled: AtomicBool::new(false),
            last_media_ms: AtomicI64::new(-1),
            meter: Mutex::new((SpeechMeter::default(), false, (0, 0))),
            intro: Mutex::new(None),
            fmt: Mutex::new((0, 0)),
        }
    }
}

impl SpeechTap {
    pub fn configure(&self, rate: i64, channels: usize) {
        *self.fmt.lock() = (rate, channels);
        let mut m = self.meter.lock();
        if m.2 != (rate, channels) || !m.1 {
            m.2 = (rate, channels);
            m.1 = m.0.configure(rate, channels);
        }
        if let Some(s) = self.intro.lock().as_ref() {
            s.discontinuity();
        }
    }

    pub fn pcm(&self, samples: &[i16], media_us: i64) {
        if self.enabled.load(Ordering::Relaxed) {
            let mut m = self.meter.lock();
            if m.1 {
                let (meter, _, _) = &mut *m;
                meter.process(samples, media_us, &self.timeline);
                self.last_media_ms.store(media_us / 1000, Ordering::Relaxed);
            }
        }
        let (rate, ch) = *self.fmt.lock();
        let s = self.intro.lock().clone();
        if let Some(s) = s {
            if !s.closed() {
                s.pcm(samples, media_us, rate, ch);
            }
        }
    }

    pub fn discontinuity(&self) {
        {
            let mut m = self.meter.lock();
            if m.1 {
                m.0.reset();
            }
        }
        if let Some(s) = self.intro.lock().as_ref() {
            s.discontinuity();
        }
    }

    /// Novi video ili novi titl: zaboravi snimljen govor.
    pub fn clear(&self) {
        {
            let mut m = self.meter.lock();
            if m.1 {
                m.0.reset();
            }
        }
        self.timeline.clear();
        self.last_media_ms.store(-1, Ordering::Relaxed);
    }
}

// ------------------------------------------------------------------------------------------------
// cev za PCM

#[cfg(unix)]
mod pipe {
    use std::ffi::CString;
    use std::path::PathBuf;

    pub struct Pipe {
        pub path: String,
        fd: i32,
    }

    impl Pipe {
        pub fn create(dir: &std::path::Path, n: u64) -> std::io::Result<Pipe> {
            let p: PathBuf = dir.join(format!("lumo-pcm-{}-{n}", std::process::id()));
            let _ = std::fs::remove_file(&p);
            let c = CString::new(p.to_string_lossy().as_bytes()).map_err(|_| std::io::Error::other("putanja"))?;
            unsafe {
                if libc::mkfifo(c.as_ptr(), 0o600) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // O_RDWR: otvaranje ne čeka pisca, a čitanje nikad ne vraća "kraj" (sami držimo kraj za pisanje)
                let fd = libc::open(c.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC);
                if fd < 0 {
                    let e = std::io::Error::last_os_error();
                    let _ = std::fs::remove_file(&p);
                    return Err(e);
                }
                Ok(Pipe { path: p.to_string_lossy().into_owned(), fd })
            }
        }

        /// Čita do buf.len() bajtova; Ok(0) = ništa nije stiglo za timeout_ms.
        pub fn read(&mut self, buf: &mut [u8], timeout_ms: i32) -> std::io::Result<usize> {
            unsafe {
                let mut pfd = libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 };
                let r = libc::poll(&mut pfd, 1, timeout_ms);
                if r <= 0 {
                    return Ok(0);
                }
                let n = libc::read(self.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len());
                if n < 0 {
                    let e = std::io::Error::last_os_error();
                    if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::Interrupted {
                        return Ok(0);
                    }
                    return Err(e);
                }
                Ok(n as usize)
            }
        }

        /// Bajtova koji čekaju u cevi.
        pub fn pending(&self) -> usize {
            let mut n: libc::c_int = 0;
            unsafe {
                if libc::ioctl(self.fd, libc::FIONREAD as _, &mut n) == 0 {
                    n.max(0) as usize
                } else {
                    0
                }
            }
        }
    }

    impl Drop for Pipe {
        fn drop(&mut self) {
            unsafe {
                libc::close(self.fd);
            }
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(windows)]
mod pipe {
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::Pipes::*;

    pub struct Pipe {
        pub path: String,
        h: HANDLE,
        connected: bool,
    }

    unsafe impl Send for Pipe {}

    impl Pipe {
        pub fn create(_dir: &std::path::Path, n: u64) -> std::io::Result<Pipe> {
            let path = format!(r"\\.\pipe\lumo-pcm-{}-{n}", std::process::id());
            let w: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
            let h = unsafe { CreateNamedPipeW(w.as_ptr(), PIPE_ACCESS_INBOUND, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT, 1, 0, 1 << 16, 0, std::ptr::null()) };
            if h == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Pipe { path, h, connected: false })
        }

        pub fn read(&mut self, buf: &mut [u8], timeout_ms: i32) -> std::io::Result<usize> {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms.max(0) as u64);
            loop {
                unsafe {
                    if !self.connected {
                        // PIPE_NOWAIT: ConnectNamedPipe odmah javlja da li je pisac (mpv) otvorio cev
                        let ok = ConnectNamedPipe(self.h, std::ptr::null_mut());
                        let err = GetLastError();
                        if ok != 0 || err == ERROR_PIPE_CONNECTED {
                            self.connected = true;
                        }
                    }
                    if self.connected {
                        let mut avail: u32 = 0;
                        if PeekNamedPipe(self.h, std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut avail, std::ptr::null_mut()) == 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        if avail > 0 {
                            let mut got: u32 = 0;
                            let want = (buf.len() as u32).min(avail);
                            if ReadFile(self.h, buf.as_mut_ptr(), want, &mut got, std::ptr::null_mut()) == 0 {
                                return Err(std::io::Error::last_os_error());
                            }
                            return Ok(got as usize);
                        }
                    }
                }
                if std::time::Instant::now() >= end {
                    return Ok(0);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }

        pub fn pending(&self) -> usize {
            let mut avail: u32 = 0;
            unsafe {
                if self.connected && PeekNamedPipe(self.h, std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut avail, std::ptr::null_mut()) != 0 {
                    return avail as usize;
                }
            }
            0
        }
    }

    impl Drop for Pipe {
        fn drop(&mut self) {
            unsafe {
                DisconnectNamedPipe(self.h);
                CloseHandle(self.h);
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------

pub type PosFn = Box<dyn Fn() -> i64 + Send + Sync>;
pub type WantedFn = Box<dyn Fn(i64) -> bool + Send + Sync>;
pub type HoldFn = Box<dyn Fn() -> bool + Send + Sync>;

pub struct Shared {
    stop: AtomicBool,
    jump: Mutex<Option<i64>>,
    /// mpv redni broj audio zapisa (aid), None = prvi
    aid: Mutex<Option<i64>>,
    /// dokle je analiza stigla (vreme medija)
    pub position_ms: AtomicI64,
    /// odakle je krenula u trenutnom prolazu
    pub segment_start_ms: AtomicI64,
    pub failed: AtomicBool,
    pub error: Mutex<Option<String>>,
    /// trenutno čeka zbog hold (za prikaz stanja)
    pub held: AtomicBool,
    alive: AtomicBool,
}

enum Outcome {
    Continue(i64),
    Park,
    End,
}

/// Pozadinska nit: dekodira audio od zadate pozicije i šalje PCM primaocu (SpeechTap).
pub struct AudioAnalyzer {
    pub sh: Arc<Shared>,
}

static PIPE_N: AtomicI64 = AtomicI64::new(0);

impl AudioAnalyzer {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        url: String,
        headers: Vec<(String, String)>,
        user_agent: String,
        play_pos_ms: PosFn,
        tap: Arc<SpeechTap>,
        aid: Option<i64>,
        start_ms: i64,
        wanted: WantedFn,
        hold: Option<HoldFn>,
    ) -> AudioAnalyzer {
        let sh = Arc::new(Shared {
            stop: AtomicBool::new(false),
            jump: Mutex::new(None),
            aid: Mutex::new(aid),
            position_ms: AtomicI64::new(-1),
            segment_start_ms: AtomicI64::new(-1),
            failed: AtomicBool::new(false),
            error: Mutex::new(None),
            held: AtomicBool::new(false),
            alive: AtomicBool::new(true),
        });
        if mpv::api().is_err() {
            sh.failed.store(true, Ordering::SeqCst);
            *sh.error.lock() = Some("libmpv nije dostupan".into());
            sh.alive.store(false, Ordering::SeqCst);
            return AudioAnalyzer { sh };
        }
        let s2 = sh.clone();
        let w = Worker { url, headers, user_agent, play: play_pos_ms, tap, wanted, hold, sh: s2 };
        let stack = if cfg!(target_os = "android") {
            512 * 1024
        } else {
            1 << 20
        };
        let r = std::thread::Builder::new().name("lumo-audio-analysis".into()).stack_size(stack).spawn(move || {
            lower_priority();
            w.run(start_ms.max(0));
            w.sh.alive.store(false, Ordering::SeqCst);
        });
        if r.is_err() {
            sh.alive.store(false, Ordering::SeqCst);
        }
        AudioAnalyzer { sh }
    }

    pub fn stop(&self) {
        self.sh.stop.store(true, Ordering::SeqCst);
    }

    /// Analiza kreće iznova od date pozicije (npr. korisnik je skočio daleko unapred).
    pub fn jump(&self, ms: i64) {
        *self.sh.jump.lock() = Some(ms.max(0));
    }

    /// Drugi audio zapis: analiza kreće iznova sa njim.
    pub fn set_stream(&self, aid: Option<i64>, at_ms: i64) {
        *self.sh.aid.lock() = aid;
        *self.sh.jump.lock() = Some(at_ms.max(0));
    }

    pub fn stream(&self) -> Option<i64> {
        *self.sh.aid.lock()
    }

    pub fn alive(&self) -> bool {
        self.sh.alive.load(Ordering::SeqCst) && !self.sh.stop.load(Ordering::SeqCst)
    }

    pub fn failed(&self) -> bool {
        self.sh.failed.load(Ordering::SeqCst)
    }

    pub fn position_ms(&self) -> i64 {
        self.sh.position_ms.load(Ordering::SeqCst)
    }

    pub fn segment_start_ms(&self) -> i64 {
        self.sh.segment_start_ms.load(Ordering::SeqCst)
    }

    pub fn held(&self) -> bool {
        self.sh.held.load(Ordering::SeqCst)
    }

    pub fn error(&self) -> Option<String> {
        self.sh.error.lock().clone()
    }
}

impl Drop for AudioAnalyzer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn lower_priority() {
    #[cfg(unix)]
    unsafe {
        let _ = libc::nice(10);
    }
}

struct Worker {
    url: String,
    headers: Vec<(String, String)>,
    user_agent: String,
    play: PosFn,
    tap: Arc<SpeechTap>,
    wanted: WantedFn,
    hold: Option<HoldFn>,
    sh: Arc<Shared>,
}

impl Worker {
    fn stopped(&self) -> bool {
        self.sh.stop.load(Ordering::SeqCst)
    }

    /// Spava do ms milisekundi; true ako je zaustavljeno.
    fn wait(&self, ms: u64) -> bool {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            if self.stopped() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50.min(ms)));
        }
        self.stopped()
    }

    fn take_jump(&self) -> Option<i64> {
        self.sh.jump.lock().take()
    }

    fn held(&self) -> bool {
        let h = self.hold.as_ref().map(|f| f()).unwrap_or(false);
        self.sh.held.store(h, Ordering::SeqCst);
        h
    }

    fn run(&self, start: i64) {
        let mut pos = start;
        while !self.stopped() {
            // Reprodukcija ima prednost i pri otvaranju veze (početak videa, premotavanje).
            let mut waited = false;
            while self.hold.is_some() && self.held() {
                waited = true;
                if self.wait(HOLD_POLL_MS) {
                    return;
                }
            }
            if waited {
                let jump = self.take_jump();
                let play = (self.play)();
                if let Some(j) = jump {
                    pos = j;
                } else if play > pos + BEHIND_RESTART_MS {
                    pos = play; // dok se čekalo, gledanje je otišlo dalje
                }
            }
            match self.session(pos) {
                Err(e) => {
                    *self.sh.error.lock() = Some(e);
                    self.tap.discontinuity();
                    if self.wait(RETRY_MS) {
                        return;
                    }
                    let p = self.sh.position_ms.load(Ordering::SeqCst);
                    pos = pos.max(if p >= 0 { p } else { pos });
                }
                Ok(Outcome::End) => return,
                Ok(Outcome::Park) => {
                    // Bez otvorene veze dok analiza ponovo ne zatreba; tada kreće od mesta reprodukcije.
                    match self.wait_until_wanted() {
                        Some(at) => pos = at,
                        None => return,
                    }
                }
                Ok(Outcome::Continue(p)) => pos = p,
            }
        }
    }

    fn wait_until_wanted(&self) -> Option<i64> {
        while !self.stopped() {
            let jump = self.take_jump();
            let at = jump.unwrap_or_else(|| (self.play)().max(0));
            if (self.wanted)(at) {
                return Some(at);
            }
            if self.wait(1000) {
                return None;
            }
        }
        None
    }

    fn make_mpv(&self, fifo: &str, start_ms: i64) -> Result<Mpv, String> {
        let m = Mpv::create()?;
        let aid = (*self.sh.aid.lock()).map(|a| a.to_string()).unwrap_or_else(|| "auto".into());
        let hdrs: Vec<String> = self.headers.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("user-agent")).map(|(k, v)| format!("{k}: {v}")).collect();
        let ua = self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("user-agent")).map(|(_, v)| v.clone()).unwrap_or_else(|| self.user_agent.clone());
        let opts: Vec<(&str, String)> = vec![
            ("config", "no".into()),
            ("terminal", "no".into()),
            ("osc", "no".into()),
            ("load-scripts", "no".into()),
            ("load-stats-overlay", "no".into()),
            ("load-console", "no".into()),
            ("load-commands", "no".into()),
            ("load-positioning", "no".into()),
            ("load-context-menu", "no".into()),
            ("load-select", "no".into()),
            ("load-auto-profiles", "no".into()),
            ("input-default-bindings", "no".into()),
            ("ytdl", "no".into()),
            ("vid", "no".into()),
            ("sid", "no".into()),
            ("aid", aid),
            ("vo", "null".into()),
            ("ao", "pcm".into()),
            ("ao-pcm-file", fifo.to_string()),
            ("ao-pcm-waveheader", "no".into()),
            ("audio-format", "s16".into()),
            ("audio-samplerate", RATE.to_string()),
            ("audio-display", "no".into()),
            ("audio-normalize-downmix", "no".into()),
            ("cache", "no".into()),
            ("demuxer-max-bytes", if cfg!(target_os = "android") { "1MiB" } else { "4MiB" }.into()),
            ("demuxer-max-back-bytes", "0".into()),
            ("demuxer-readahead-secs", if cfg!(target_os = "android") { "1" } else { "2" }.into()),
            ("ad-lavc-threads", "1".into()),
            ("network-timeout", "30".into()),
            ("hr-seek", "yes".into()),
            ("rebase-start-time", "yes".into()),
            ("user-agent", ua),
            ("idle", "no".into()),
            ("keep-open", "no".into()),
            ("pause", "no".into()),
            ("volume", "100".into()),
            ("mute", "no".into()),
            ("replaygain", "no".into()),
            ("start", if start_ms > 0 { format!("{:.3}", start_ms as f64 / 1000.0) } else { "0".into() }),
        ];
        for (k, v) in opts {
            // Neke novije load-* opcije (npr. load-context-menu) ne postoje u starijim libmpv verzijama.
            if let Err(e) = m.set_option(k, &v) {
                if !k.starts_with("load-") {
                    return Err(e);
                }
            }
        }
        if !hdrs.is_empty() {
            m.set_option("http-header-fields", &hdrs.join(","))?;
        }
        m.initialize()?;
        // Bez blokirajućih get_property poziva dok cev može biti puna (mpv bi čekao na nas, mi na mpv):
        // format i pozicija stižu kao događaji.
        m.observe(1, "audio-out-params", mpv::FMT_NODE);
        m.observe(2, "audio-pts", mpv::FMT_DOUBLE);
        m.command(&["loadfile", &self.url, "replace"])?;
        Ok(m)
    }

    /// Jedan prolaz čitanja; vraća poziciju od koje treba nastaviti.
    fn session(&self, start_ms: i64) -> Result<Outcome, String> {
        let dir = lumo_core::paths::cache_dir();
        let _ = std::fs::create_dir_all(&dir);
        let n = PIPE_N.fetch_add(1, Ordering::SeqCst) as u64;
        let mut fifo = pipe::Pipe::create(&dir, n).map_err(|e| format!("cev: {e}"))?;
        let mut m = self.make_mpv(&fifo.path, start_ms)?;
        let res = self.session_loop(&mut m, &mut fifo, start_ms);
        // Gašenje mpv-a čeka njegovu audio nit, a ona možda čeka da se cev isprazni: posebna nit
        // prazni cev dok se mpv gasi.
        let done = Arc::new(AtomicBool::new(false));
        let d2 = done.clone();
        let drain = std::thread::spawn(move || {
            let mut b = vec![0u8; 16 * 1024];
            while !d2.load(Ordering::SeqCst) {
                let _ = fifo.read(&mut b, 50);
            }
            drop(fifo);
        });
        m.destroy();
        done.store(true, Ordering::SeqCst);
        let _ = drain.join();
        if matches!(res, Ok(Outcome::Park | Outcome::End)) {
            crate::platform::purge_allocator();
        }
        res
    }

    fn session_loop(&self, m: &mut Mpv, fifo: &mut pipe::Pipe, start_ms: i64) -> Result<Outcome, String> {
        self.tap.discontinuity();
        self.sh.segment_start_ms.store(start_ms, Ordering::SeqCst);
        self.sh.position_ms.store(start_ms, Ordering::SeqCst);
        let mut channels: usize = 0;
        let mut configured: (i64, usize) = (0, 0);
        let mut buf = vec![0u8; if cfg!(target_os = "android") { 32 * 1024 } else { 64 * 1024 }];
        let mut carry: Vec<u8> = vec![];
        let mut samples: Vec<i16> = vec![];
        let mut samples_done: i64 = 0; // po kanalu, od start_ms
        let mut base_ms = start_ms;
        let mut initial_pts_calibrated = false;
        let mut drift_hits: u32 = 0;
        let mut last_check = Instant::now();
        let mut last_pts: Option<f64> = None;
        let mut idle_since: Option<Instant> = None;
        let mut no_data_since = Instant::now();
        loop {
            if self.stopped() {
                return Ok(Outcome::End);
            }
            if let Some(j) = self.take_jump() {
                return Ok(Outcome::Continue(j));
            }
            // mpv događaji: kraj fajla, greška, broj kanala
            loop {
                let e = m.wait_event(0.0);
                match unsafe { mpv::convert(e) } {
                    None => break,
                    Some(mpv::Event::EndFile { reason, error }) => {
                        if reason == mpv::END_ERROR {
                            return Err(format!("mpv: {}", mpv::err_str(error)));
                        }
                        return self.at_end();
                    }
                    Some(mpv::Event::Shutdown) => return Ok(Outcome::End),
                    Some(mpv::Event::Property(1, _, v)) => {
                        if let Some(c) = v.get("channel-count").and_then(|c| c.as_i64()) {
                            if c > 0 {
                                channels = c as usize;
                            }
                        }
                    }
                    Some(mpv::Event::Property(2, _, v)) => last_pts = v.as_f64(),
                    Some(ev) => {
                        if std::env::var_os("LUMO_DEBUG").is_some() {
                            eprintln!("[analiza] {ev:?}");
                        }
                    }
                }
            }
            // Tempo: analiza ne beži predaleko ispred reprodukcije; reprodukcija pobegla → skok.
            let pos = self.sh.position_ms.load(Ordering::SeqCst);
            let play = (self.play)();
            if !(self.wanted)(pos) {
                let t = idle_since.get_or_insert_with(Instant::now);
                if t.elapsed().as_secs_f64() > PARK_AFTER_S {
                    return Ok(Outcome::Park);
                }
                if self.wait(500) {
                    return Ok(Outcome::End);
                }
                continue;
            }
            idle_since = None;
            if play >= 0 && play > pos + BEHIND_RESTART_MS && play > start_ms + BEHIND_RESTART_MS {
                return Ok(Outcome::Continue(play));
            }
            if self.hold.is_some() && self.held() {
                if self.wait(HOLD_POLL_MS) {
                    return Ok(Outcome::End);
                }
                continue;
            }
            if play >= 0 && pos - play > LOOKAHEAD_MS {
                if self.wait(500) {
                    return Ok(Outcome::End);
                }
                continue;
            }
            let n = fifo.read(&mut buf, 100).map_err(|e| e.to_string())?;
            if n == 0 {
                if no_data_since.elapsed() > Duration::from_secs(60) {
                    return Err("nema podataka iz analize".into());
                }
                continue;
            }
            no_data_since = Instant::now();
            carry.extend_from_slice(&buf[..n]);
            if channels == 0 {
                // format još nije javljen: podaci čekaju (cev se i dalje prazni, mpv ne staje)
                if carry.len() > 16 << 20 {
                    return Err("format zvuka nije poznat".into());
                }
                continue;
            }
            if configured != (RATE, channels) {
                configured = (RATE, channels);
                self.tap.configure(RATE, channels);
            }
            let frame_bytes = 2 * channels;
            let usable = carry.len() / frame_bytes * frame_bytes;
            if usable == 0 {
                continue;
            }
            samples.clear();
            samples.extend(carry[..usable].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
            carry.drain(..usable);
            // Početna kalibracija: posle seek-a mpv može početi na najbližem audio paketu koji se
            // razlikuje od traženog start_ms -> jednom poravnaj base_ms na stvarni audio-pts.
            if !initial_pts_calibrated && samples_done == 0 {
                if let Some(pts) = last_pts {
                    let pending = (fifo.pending() + carry.len()) as i64 / frame_bytes as i64;
                    let actual_ms = ((pts * 1000.0) as i64 - pending * 1000 / RATE).max(0);
                    if (actual_ms - base_ms).abs() > 150 && (actual_ms - base_ms).abs() < 10_000 {
                        base_ms = actual_ms;
                    }
                    initial_pts_calibrated = true;
                }
            }
            let t_us = base_ms * 1000 + samples_done * 1_000_000 / RATE;
            self.tap.pcm(&samples, t_us);
            samples_done += (samples.len() / channels) as i64;
            let now_ms = base_ms + samples_done * 1000 / RATE;
            self.sh.position_ms.store(now_ms.max(self.sh.position_ms.load(Ordering::SeqCst)), Ordering::SeqCst);
            // Provera vremena: pozicija mpv-a (audio-pts) mora da se slaže sa brojem uzoraka; samo
            // stvarna rupa u fajlu (> 3,5 s potvrđeno 2× uzastopno) pomera base_ms — izbegava lažne
            // praznine u SpeechTimeline-u zbog internog mpv PCM bafera.
            if last_check.elapsed() > Duration::from_secs(5) {
                last_check = Instant::now();
                if let Some(pts) = last_pts {
                    let pending = (fifo.pending() + carry.len()) as i64 / frame_bytes as i64;
                    let expect_ms = (pts * 1000.0) as i64 - pending * 1000 / RATE;
                    if (expect_ms - now_ms).abs() > 3500 {
                        drift_hits += 1;
                        if drift_hits >= 2 {
                            base_ms = expect_ms;
                            samples_done = 0;
                            drift_hits = 0;
                            self.tap.discontinuity();
                        }
                    } else {
                        drift_hits = 0;
                    }
                }
            }
        }
    }

    /// Kraj fajla: čeka skok (ili povratak reprodukcije pre početka ovog prolaza).
    fn at_end(&self) -> Result<Outcome, String> {
        let seg = self.sh.segment_start_ms.load(Ordering::SeqCst);
        while !self.stopped() {
            if let Some(j) = self.take_jump() {
                return Ok(Outcome::Continue(j));
            }
            let play = (self.play)();
            if play >= 0 && play < seg - 1000 {
                return Ok(Outcome::Continue(play));
            }
            if self.wait(500) {
                break;
            }
        }
        Ok(Outcome::End)
    }
}
