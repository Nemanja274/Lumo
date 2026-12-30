//! Plejer nad libmpv-om (controller.py / PlayerActivity): priprema torrenta, mpv, titlovi sa addona
//! (ručna i automatska sinhronizacija), ugrađeni titlovi i audio zapisi, prikaz slike, uvod epizode
//! ("Preskoči uvod" + oznaka na vremenskoj liniji), sledeća epizoda, lista epizoda, napredak.
//! Stranica (page.rs + player.slint) samo crta i prosleđuje tastere/miš.

use super::analysis::{AudioAnalyzer, SpeechTap};
use super::mpv::{self, Event, Mpv};
use super::video::{self, VideoEvent};
use crate::app::{app, on_ui, spawn, Core};
use crate::ui::dialogs::{self, Action};
use crate::ui::format_time;
use crate::ui::playback::{self, display_title, Ctx};
use crate::{MainWindow, Page};
use lumo_core::addon::{Meta, Stream, SubtitleRef, Video};
use lumo_core::awake::ScreenAwake;
use lumo_core::i18n::{is_sr, tr};
use lumo_core::lang;
use lumo_core::library::{is_finished, Entry};
use lumo_core::prefs::{SubColorOpt, SubStyle, INTRO_AUTO, INTRO_OFF, SUB_SIZES};
use lumo_core::subs::intro::{Db, SeriesResult};
use lumo_core::subs::intro_service::{self, IntroSession};
use lumo_core::subs::subtitles::{self as subtitles, SubtitleTrack};
use lumo_core::subs::synctracker::{self, Event as SyncEvent, Published, SyncTracker};
use lumo_core::subs::{subsync, syncstore};
use lumo_core::torrent::{self, engine::Stage, engine::TorrentError, engine::TorrentStatus};
use parking_lot::{Mutex, RwLock};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const SEEK_AFTER_RELEASE_MS: u64 = 300;
pub const SEEK_WHILE_HELD_MS: u64 = 1_500;
pub const SEEK_TAP_MS: u64 = 450;
const AUTO_TICK_MS: u64 = 1_000;
const SYNC_SAVE_EVERY: Duration = Duration::from_secs(30);
const ANALYSIS_MIN_CACHE_MS: i64 = 10_000;

const AUDIO_EQ_FULL_CHAIN: &str = "lavfi=[acompressor=threshold=0.125:ratio=4.5:attack=8:release=200:knee=4,dynaudnorm=f=250:g=15:p=0.90:m=10:c=1:b=1:s=12:threshold=0.01,alimiter=limit=0.92:attack=2:release=50:level=disabled]";
const AUDIO_EQ_FALLBACK_CHAIN: &str = "lavfi=[dynaudnorm=f=250:g=15:p=0.90:m=10:c=1:b=1:s=12]";

pub fn resize_names() -> [&'static str; 3] {
    if is_sr() {
        ["Uklopi", "Uvećaj (bez crnih ivica)", "Razvuci"]
    } else {
        ["Fit", "Zoom (no black bars)", "Stretch"]
    }
}

// id-jevi posmatranih svojstava
const P_TIME: u64 = 1;
const P_DUR: u64 = 2;
const P_PAUSE: u64 = 3;
const P_PFC: u64 = 4;
const P_IDLE: u64 = 5;
const P_EOF: u64 = 6;
const P_SEEKING: u64 = 7;
const P_CACHE: u64 = 8;
const P_SEEKABLE: u64 = 9;
const P_TRACKS: u64 = 10;
const P_AID: u64 = 11;
const P_VOLUME: u64 = 13;
const P_MUTE: u64 = 14;
const P_CACHE_IDLE: u64 = 15;

pub fn format_speed(bps: u64) -> String {
    if bps >= 1024 * 1024 {
        format!("{:.1} MB/s", bps as f64 / 1_048_576.0)
    } else {
        format!("{} KB/s", bps / 1024)
    }
}

pub fn format_size(b: u64) -> String {
    if b >= (1 << 30) {
        format!("{:.2} GB", b as f64 / 1_073_741_824.0)
    } else {
        format!("{} MB", b / (1024 * 1024))
    }
}

/// Stanje koje čitaju niti (analiza zvuka): pozicija, bafer, pauza.
#[derive(Default)]
pub struct Live {
    pub active: AtomicBool,
    pub time_pos_ms: AtomicI64,
    pub restarted: AtomicBool,
    pub buffering: AtomicBool,
    pub paused: AtomicBool,
    pub buffered: AtomicI64,
    pub cache_idle: AtomicBool,
    pub dur: AtomicI64,
    /// sinhronizacija sluša govor (uključena + prikazan titl sa addona)
    pub sync_wanted: AtomicBool,
    /// do kog vremena videa (ms) druga mpv instanca može biti parkirana (0 = mora da radi)
    pub sync_park_until_ms: AtomicI64,
    pub intro: Mutex<Option<Arc<IntroSession>>>,
}

/// Fokus u plejeru (kontrole su virtuelne: Rust zna šta je istaknuto).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Page,
    Back,
    Rew,
    Play,
    Fwd,
    Seek,
    Act(i32),
    Mute,
    Slider,
    Skip,
    Finish,
}

impl Focus {
    pub fn code(self) -> i32 {
        match self {
            Focus::Page => 0,
            Focus::Back => 1,
            Focus::Rew => 2,
            Focus::Play => 3,
            Focus::Fwd => 4,
            Focus::Seek => 5,
            Focus::Act(i) => 10 + i,
            Focus::Mute => 20,
            Focus::Slider => 21,
            Focus::Skip => 30,
            Focus::Finish => 40,
        }
    }
}

pub struct Timers {
    pub sub: slint::Timer,
    pub intro: slint::Timer,
    pub auto: slint::Timer,
    pub save: slint::Timer,
    pub stats: slint::Timer,
    pub tick: slint::Timer,
    pub commit: slint::Timer,
    pub hint: slint::Timer,
    pub pos: slint::Timer,
    pub analysis: slint::Timer,
    pub volume_save: slint::Timer,
    pub hide: slint::Timer,
    pub ready: slint::Timer,
    pub tick_delay: slint::Timer,
    pub next_ep: slint::Timer,
    pub stats_overlay: slint::Timer,
}

impl Default for Timers {
    fn default() -> Self {
        Timers {
            sub: Default::default(),
            intro: Default::default(),
            auto: Default::default(),
            save: Default::default(),
            stats: Default::default(),
            tick: Default::default(),
            commit: Default::default(),
            hint: Default::default(),
            pos: Default::default(),
            analysis: Default::default(),
            volume_save: Default::default(),
            hide: Default::default(),
            ready: Default::default(),
            tick_delay: Default::default(),
            next_ep: Default::default(),
            stats_overlay: Default::default(),
        }
    }
}

pub struct Player {
    pub core: Arc<Core>,
    pub ui: slint::Weak<MainWindow>,
    pub mpv: Option<Arc<Mpv>>,
    mpv_failed: Option<String>,
    pub live: Arc<Live>,
    pub awake: ScreenAwake,

    // stanje za prikaz
    pub active: bool,
    pub title: String,
    pub subtitle: String,
    pub pos: i64,
    pub dur: i64,
    pub buffered: i64,
    pub paused: bool,
    pub buffering: bool,
    pub seekable: bool,
    pub torrent_status: String,
    pub stats: String,
    pub hint: String,
    pub intro_a: f32,
    pub intro_b: f32,
    pub skip_visible: bool,
    pub sub_lines: Vec<subtitles::Line>,
    pub has_next: bool,
    pub has_episodes: bool,
    pub next_prompt_visible: bool,
    pub next_prompt_title: String,
    pub next_prompt_label: String,
    pub next_prompt_progress: f32,
    next_prompt_dismissed: bool,
    next_prompt_started: Option<(Instant, i64)>,
    pub stats_overlay_open: bool,
    pub stats_overlay_text: String,
    pub pending_seek: i64,
    pub resize_idx: usize,
    pub volume: i64,
    pub muted: bool,
    pub controls_visible: bool,
    pub sub_lift: f64,
    pub external_mode: bool,
    pub external_after_prepare: bool,

    // trenutni video
    pub ctx: Ctx,
    pub stream: Option<Stream>,
    pub meta: Option<Arc<Meta>>,
    loaded_video_id: Option<String>,
    file_loaded: bool,
    restarted: bool,
    eof: bool,
    next_loading: bool,
    pub open_job: u64,
    pub time_pos_ms: i64,
    pfc: bool,
    core_idle: bool,
    seeking: bool,
    cache_idle: bool,

    // torrent
    torrent_hash: Option<String>,
    torrent_name: Option<String>,
    torrent_size: u64,
    torrent_cancel: Option<Arc<AtomicBool>>,
    torrent_job: u64,

    // titlovi sa addona
    ext_subs: Vec<SubtitleRef>,
    subs_loaded: bool,
    tracks_known: bool,
    auto_pick_done: bool,
    current_sub: Option<Arc<SubtitleTrack>>,
    current_sub_ref: Option<SubtitleRef>,
    pub sub_offset: i64,
    last_cue_key: Option<Vec<usize>>,
    sub_job: u64,
    sub_list_job: u64,
    tracks: Vec<Value>,

    // automatska sinhronizacija
    pub tap: Arc<SpeechTap>,
    tracker: Option<Arc<Mutex<SyncTracker>>>,
    tracker_pub: Option<Arc<RwLock<Published>>>,
    tracker_for: Option<usize>,
    tracker_cues: Option<(Arc<Vec<i64>>, Arc<Vec<i64>>)>,
    auto_busy: bool,
    auto_last_filled: Option<(i64, i64)>,
    sync_key: Option<String>,
    sync_saved: Option<String>,
    sync_save_at: Instant,
    lock_hint_pending: bool,
    auto_status: String,
    auto_started_at: Option<Instant>,
    auto_notice_shown: bool,

    // uvod
    intro_session: Option<Arc<IntroSession>>,
    intro_for: Option<String>,
    intro_audio: Option<(i64, i64)>,
    intro_db: Option<(i64, i64)>,
    intro_stored: Option<SeriesResult>,
    intro_cached_db: Option<Db>,
    intro_db_asked: bool,
    intro_ready: bool,
    intro_range: Option<(i64, i64)>,
    intro_auto_done: bool,
    intro_skipped: bool,
    intro_db_job: u64,
    pub episodes_open: bool,
    pub sub_style_open: bool,
    pub sub_style_sub: Option<&'static str>,
    pub sub_style_focus: i32,

    // analiza zvuka
    analyzer: Option<AudioAnalyzer>,

    // stranica
    pub focus: Focus,
    pub repeat_count: i32,
    pub made_fullscreen: bool,
    pub pointer_busy: bool,
    pub timers: Timers,
}

/// Vrednost podešavanja -> mpv hwdec.
/// Na 32-bitnom Androidu (projektori / stariji TV box-ovi sa Mali/Allwinner GPU-om) MediaCodec
/// zero-copy (AImageReader + EGLImage) često izaziva treperenje crnih frejmova i rušenje drajvera,
/// pa podrazumevano koristi `mediacodec-copy` (i dalje puno hardversko dekodiranje, bez EGLImage).
pub fn hwdec_for(pref: &str) -> String {
    if cfg!(target_os = "android") {
        return match pref {
            "no" => "no",
            "auto-copy-safe" => "mediacodec-copy",
            _ if cfg!(target_pointer_width = "32") => "mediacodec-copy",
            _ => "mediacodec,mediacodec-copy",
        }
        .into();
    }
    pref.to_string()
}

/// Rad sa plejerom (UI nit).
pub fn with_player<R>(f: impl FnOnce(&mut Player) -> R) -> R {
    let a = app();
    let mut p = a.player.borrow_mut();
    f(&mut p)
}

/// Odloženo za sledeći krug petlje (navigacija i dijalozi ne smeju usred obrade plejera).
pub fn later(f: impl FnOnce() + 'static) {
    slint::Timer::single_shot(Duration::from_millis(0), f);
}

fn timer_repeat(t: &slint::Timer, ms: u64, f: fn(&mut Player)) {
    t.start(slint::TimerMode::Repeated, Duration::from_millis(ms), move || {
        if let Some(a) = crate::app::try_app() {
            if let Ok(mut p) = a.player.try_borrow_mut() {
                f(&mut p);
            }
        }
    });
}

fn timer_once(t: &slint::Timer, ms: u64, f: fn(&mut Player)) {
    t.start(slint::TimerMode::SingleShot, Duration::from_millis(ms), move || {
        if let Some(a) = crate::app::try_app() {
            if let Ok(mut p) = a.player.try_borrow_mut() {
                f(&mut p);
            }
        }
    });
}

impl Player {
    pub fn new(core: Arc<Core>, ui: slint::Weak<MainWindow>) -> Player {
        let volume = core.prefs.volume();
        Player {
            core,
            ui,
            mpv: None,
            mpv_failed: None,
            live: Arc::new(Live::default()),
            awake: ScreenAwake::new(),
            active: false,
            title: String::new(),
            subtitle: String::new(),
            pos: 0,
            dur: 0,
            buffered: 0,
            paused: true,
            buffering: false,
            seekable: false,
            torrent_status: String::new(),
            stats: String::new(),
            hint: String::new(),
            intro_a: -1.0,
            intro_b: -1.0,
            skip_visible: false,
            sub_lines: vec![],
            has_next: false,
            has_episodes: false,
            next_prompt_visible: false,
            next_prompt_title: String::new(),
            next_prompt_label: String::new(),
            next_prompt_progress: -1.0,
            next_prompt_dismissed: false,
            next_prompt_started: None,
            stats_overlay_open: false,
            stats_overlay_text: String::new(),
            pending_seek: -1,
            resize_idx: 0,
            volume,
            muted: false,
            controls_visible: false,
            sub_lift: 0.0,
            external_mode: false,
            external_after_prepare: false,
            ctx: Ctx::default(),
            stream: None,
            meta: None,
            loaded_video_id: None,
            file_loaded: false,
            restarted: false,
            eof: false,
            next_loading: false,
            open_job: 0,
            time_pos_ms: 0,
            pfc: false,
            core_idle: false,
            seeking: false,
            cache_idle: false,
            torrent_hash: None,
            torrent_name: None,
            torrent_size: 0,
            torrent_cancel: None,
            torrent_job: 0,
            ext_subs: vec![],
            subs_loaded: false,
            tracks_known: false,
            auto_pick_done: false,
            current_sub: None,
            current_sub_ref: None,
            sub_offset: 0,
            last_cue_key: None,
            sub_job: 0,
            sub_list_job: 0,
            tracks: vec![],
            tap: Arc::new(SpeechTap::default()),
            tracker: None,
            tracker_pub: None,
            tracker_for: None,
            tracker_cues: None,
            auto_busy: false,
            auto_last_filled: None,
            sync_key: None,
            sync_saved: None,
            sync_save_at: Instant::now(),
            lock_hint_pending: false,
            auto_status: String::new(),
            auto_started_at: None,
            auto_notice_shown: false,
            intro_session: None,
            intro_for: None,
            intro_audio: None,
            intro_db: None,
            intro_stored: None,
            intro_cached_db: None,
            intro_db_asked: false,
            intro_ready: false,
            intro_range: None,
            intro_auto_done: false,
            intro_skipped: false,
            intro_db_job: 0,
            episodes_open: false,
            sub_style_open: false,
            sub_style_sub: None,
            sub_style_focus: 0,
            analyzer: None,
            focus: Focus::Page,
            repeat_count: 0,
            made_fullscreen: false,
            pointer_busy: false,
            timers: Timers::default(),
        }
    }

    fn changed(&self) {
        super::page::push(self);
    }

    fn position_changed(&self) {
        super::page::push_position(self);
    }

    fn sub_changed(&self) {
        super::page::push_subs(self);
    }

    fn intro_changed(&self) {
        super::page::push_intro(self);
    }

    fn sync_live(&self) {
        let l = &self.live;
        l.active.store(self.active, Ordering::Relaxed);
        l.time_pos_ms.store(self.time_pos_ms, Ordering::Relaxed);
        l.restarted.store(self.restarted, Ordering::Relaxed);
        l.buffering.store(self.buffering, Ordering::Relaxed);
        l.paused.store(self.paused, Ordering::Relaxed);
        l.buffered.store(self.buffered, Ordering::Relaxed);
        l.cache_idle.store(self.cache_idle, Ordering::Relaxed);
        l.dur.store(self.dur, Ordering::Relaxed);
        l.sync_wanted.store(
            self.core.prefs.auto_sub_sync() && self.tap.enabled.load(Ordering::Relaxed) && self.current_sub.is_some(),
            Ordering::Relaxed,
        );
        let park_until = self.tracker_pub.as_ref().map(|p| p.read().park_until_ms).unwrap_or(0);
        l.sync_park_until_ms.store(park_until, Ordering::Relaxed);
        *l.intro.lock() = self.intro_session.clone();
    }

    // =============================================================================================
    // mpv

    fn normal_max_bytes_mib(&self) -> u64 {
        (self.core.prefs.buffer_bytes() >> 20).max(8)
    }

    const fn normal_back_bytes_mib() -> u64 {
        if cfg!(all(target_os = "android", target_pointer_width = "32")) {
            4
        } else if cfg!(target_os = "android") {
            16
        } else {
            64
        }
    }

    /// Oslobađa mpv instancu kada plejer nije aktivan (na Androidu po zatvaranju plejera ili manjku RAM-a).
    pub fn release_mpv(&mut self) {
        if self.active {
            return;
        }
        if let Some(m) = self.mpv.take() {
            video::release_mpv(m);
        }
    }

    /// mpv instanca (na računaru pri pokretanju, na Androidu tek pri prvom otvaranju ugrađenog plejera).
    pub fn ensure_mpv(&mut self) -> bool {
        if self.mpv.is_some() {
            return true;
        }
        if let Some(e) = self.mpv_failed.clone() {
            self.fatal(
                tr("Player (libmpv) is not available", "Plejer (libmpv) nije dostupan"),
                &format!("{e}\n\n{}", super::mpv::missing_help()),
            );
            return false;
        }
        let m = match Mpv::create() {
            Ok(m) => m,
            Err(e) => {
                self.mpv_failed = Some(e.clone());
                self.fatal(
                    tr("Player (libmpv) is not available", "Plejer (libmpv) nije dostupan"),
                    &format!("{e}\n\n{}", super::mpv::missing_help()),
                );
                return false;
            }
        };
        let p = &self.core.prefs;
        let sub_size = SUB_SIZES[p.sub_size().min(SUB_SIZES.len() - 1)];
        let mut opts: Vec<(String, String)> = vec![
            ("vo".into(), "libmpv".into()),
            ("hwdec".into(), hwdec_for(&p.hwdec())),
            ("keep-open".into(), "yes".into()),
            ("idle".into(), "yes".into()),
            ("osc".into(), "no".into()),
            ("load-scripts".into(), "no".into()),
            ("load-stats-overlay".into(), "no".into()),
            ("load-console".into(), "no".into()),
            ("load-commands".into(), "no".into()),
            ("load-positioning".into(), "no".into()),
            ("load-context-menu".into(), "no".into()),
            ("load-select".into(), "no".into()),
            ("load-auto-profiles".into(), "no".into()),
            ("input-default-bindings".into(), "no".into()),
            ("input-vo-keyboard".into(), "no".into()),
            ("config".into(), "no".into()),
            ("terminal".into(), "no".into()),
            ("ytdl".into(), "no".into()),
            ("cache".into(), "yes".into()),
            ("demuxer-max-bytes".into(), format!("{}MiB", self.normal_max_bytes_mib())),
            ("demuxer-max-back-bytes".into(), format!("{}MiB", Self::normal_back_bytes_mib())),
            ("demuxer-readahead-secs".into(), "60".into()),
            ("network-timeout".into(), "30".into()),
            ("user-agent".into(), lumo_core::http::user_agent().into()),
            ("hr-seek".into(), "default".into()),
            ("sub-auto".into(), "no".into()),
            ("sub-font-size".into(), format!("{:.1}", sub_size * 4.0 / 3.0)),
            ("sub-border-size".into(), "2.6".into()),
            ("sub-border-color".into(), "#FF000000".into()),
            ("sub-color".into(), "#FFFFFFFF".into()),
            ("sub-shadow-offset".into(), "0".into()),
            ("sub-margin-y".into(), "50".into()),
            ("sub-ass-override".into(), "scale".into()),
            ("sub-scale".into(), format!("{:.3}", sub_size / 28.0)),
            ("volume".into(), self.volume.to_string()),
            ("audio-display".into(), "no".into()),
            ("screenshot-directory".into(), "~~desktop/".into()),
        ];
        if cfg!(target_os = "android") {
            // Android: jednostavniji (brži) prikaz na slabijim TV/projektor čipovima, AudioTrack
            // izlaz, bez PBO i HDR compute shader-a (često trepere/ruše Mali GLES drajvere),
            // bez mpv OSD-a (interfejs crta Slint -> libass/fontconfig se ne učitava dok zaista nema ugrađenog titla),
            // font za titlove koje crta mpv (libass nema sistemske fontove)
            opts.push(("profile".into(), "fast".into()));
            opts.push(("ao".into(), "audiotrack,opensles".into()));
            opts.push(("osd-level".into(), "0".into()));
            opts.push(("opengl-pbo".into(), "no".into()));
            opts.push(("hdr-compute-peak".into(), "no".into()));
            opts.push(("tone-mapping".into(), "reinhard".into()));
            if lumo_core::prefs::is_low_ram_android() {
                // 32-bit / <= 1.5 GB Android (projektori / TV stick-ovi): 8-bitni FBO, bez shader/LUT
                // keševa i ograničene niti dekodera da 1080p HEVC troši minimalno RAM-a
                opts.push(("fbo-format".into(), "rgba8".into()));
                opts.push(("vd-lavc-dr".into(), "no".into()));
                opts.push(("vd-lavc-threads".into(), "2".into()));
                opts.push(("ad-lavc-threads".into(), "1".into()));
                opts.push(("demuxer-readahead-secs".into(), "20".into()));
                opts.push(("gpu-shader-cache".into(), "no".into()));
                opts.push(("icc-profile-auto".into(), "no".into()));
                opts.push(("deband".into(), "no".into()));
                opts.push(("sigmoid-upscaling".into(), "no".into()));
                opts.push(("correct-downscaling".into(), "no".into()));
                opts.push(("scale".into(), "bilinear".into()));
                opts.push(("dscale".into(), "bilinear".into()));
                opts.push(("cscale".into(), "bilinear".into()));
                opts.push(("dither".into(), "no".into()));
            } else {
                // 64-bit Android: 10-bitni FBO čuva pun HDR10 kvalitet (4× preciznije od 8-bit SDR),
                // a zauzima duplo manje GPU VRAM-a od 16-bit float rgba16f (4 B/px umesto 8 B/px).
                opts.push(("fbo-format".into(), "rgb10_a2".into()));
            }
            opts.retain(|(k, _)| k != "screenshot-directory");
            #[cfg(target_os = "android")]
            opts.extend(crate::android::mpv_options());
        }
        if let Ok(extra) = std::env::var("LUMO_MPV_OPTS") {
            for kv in extra.split(',') {
                if let Some((k, v)) = kv.split_once('=') {
                    opts.push((k.replace('_', "-"), v.to_string()));
                }
            }
        }
        for (k, v) in &opts {
            if let Err(e) = m.set_option(k, v) {
                log::warn!("mpv opcija {e}");
            }
        }
        if std::env::var("LUMO_DEBUG").is_ok() {
            m.request_log(&std::env::var("LUMO_MPV_LOG").unwrap_or_else(|_| "warn".into()));
        }
        if let Err(e) = m.initialize() {
            self.mpv_failed = Some(e.clone());
            self.fatal(tr("Unable to start player (libmpv)", "Plejer (libmpv) nije moguće pokrenuti"), &e);
            return false;
        }
        use mpv::{FMT_DOUBLE, FMT_FLAG, FMT_INT64, FMT_NODE};
        for (id, name, fmt) in [
            (P_TIME, "time-pos", FMT_DOUBLE),
            (P_DUR, "duration", FMT_DOUBLE),
            (P_PAUSE, "pause", FMT_FLAG),
            (P_PFC, "paused-for-cache", FMT_FLAG),
            (P_IDLE, "core-idle", FMT_FLAG),
            (P_EOF, "eof-reached", FMT_FLAG),
            (P_SEEKING, "seeking", FMT_FLAG),
            (P_CACHE, "demuxer-cache-time", FMT_DOUBLE),
            (P_CACHE_IDLE, "demuxer-cache-idle", FMT_FLAG),
            (P_SEEKABLE, "seekable", FMT_FLAG),
            (P_TRACKS, "track-list", FMT_NODE),
            (P_AID, "aid", FMT_INT64),
            (P_VOLUME, "volume", FMT_DOUBLE),
            (P_MUTE, "mute", FMT_FLAG),
        ] {
            m.observe(id, name, fmt);
        }
        let m = Arc::new(m);
        // događaji: mpv nit -> UI nit
        let m2 = m.clone();
        let handle_id = m2.h as usize;
        let _ = std::thread::Builder::new()
            .name("lumo-mpv-events".into())
            .stack_size(if cfg!(target_os = "android") { 256 * 1024 } else { 512 * 1024 })
            .spawn(move || loop {
                if m2.is_closing() {
                    break;
                }
                let e = m2.wait_event(-1.0);
                if m2.is_closing() {
                    break;
                }
                let ev = unsafe { mpv::convert(e) };
                match ev {
                    Some(Event::Shutdown) => break,
                    Some(Event::Log(prefix, level, text)) => {
                        eprintln!("[mpv/{prefix}] {level}: {}", text.trim_end());
                    }
                    Some(ev) => on_ui(move || {
                        if let Some(a) = crate::app::try_app() {
                            if let Ok(mut p) = a.player.try_borrow_mut() {
                                if p.mpv.as_ref().is_some_and(|cur| cur.h as usize == handle_id) {
                                    p.on_mpv(ev);
                                }
                            } else {
                                // retko: plejer je zauzet — pokušaj odmah posle
                                later(move || {
                                    with_player(|p| {
                                        if p.mpv.as_ref().is_some_and(|cur| cur.h as usize == handle_id) {
                                            p.on_mpv(ev);
                                        }
                                    })
                                });
                            }
                        }
                    }),
                    None => {}
                }
            });
        self.mpv = Some(m.clone());
        self.apply_mpv_sub_style();
        self.apply_audio_eq();
        video::set_mpv(Some(m));
        true
    }

    /// Automatski ekvilajzer zvuka (Night Mode / Dynamic Range Compressor):
    /// 1) `acompressor` momentalno (8 ms) spušta preglasne eksplozije/efekte iznad -18 dB (4.5:1),
    /// 2) `dynaudnorm` glatko pojačava tih govor (do +20 dB) uz očuvanje tišine ispod -40 dB,
    /// 3) `alimiter` sprečava bilo kakvo probijanje preko -0.7 dBFS,
    /// + `audio-normalize-downmix` i Dolby `drc_scale=1` za čist dijalog u 5.1/7.1 filmovima.
    pub fn apply_audio_eq(&self) {
        let on = self.core.prefs.auto_sound_eq();
        crate::platform::audio_equalizer(on && self.active);
        let Some(m) = self.m() else { return };
        if on {
            let _ = m.set_str("audio-normalize-downmix", "yes");
            let _ = m.set_str("ad-lavc-o", "drc_scale=1");
            if !cfg!(target_os = "android") {
                if m.set_str("af", AUDIO_EQ_FULL_CHAIN).is_err() {
                    let _ = m.set_str("af", AUDIO_EQ_FALLBACK_CHAIN);
                }
            }
        } else {
            let _ = m.set_str("af", "");
            let _ = m.set_str("audio-normalize-downmix", "no");
            let _ = m.set_str("ad-lavc-o", "");
        }
    }

    pub fn toggle_audio_eq(&mut self) {
        let on = !self.core.prefs.auto_sound_eq();
        self.core.prefs.set_auto_sound_eq(on);
        self.apply_audio_eq();
        let msg = if on {
            tr(
                "Auto sound equalizer: On — boosting quiet dialogue & taming loud effects",
                "Automatski ekvilajzer: Uključen — pojačava tih govor i utišava glasne efekte",
            )
        } else {
            tr("Auto sound equalizer: Off", "Automatski ekvilajzer: Isključen")
        };
        self.show_hint(msg, 3_000, true);
    }

    /// Primenjuje kompletan stil titlova (veličina, boja, providnost, ivica, pozadina) na libmpv za ugrađene titlove.
    pub fn apply_mpv_sub_style(&self) {
        let Some(m) = self.m() else { return };
        let st: SubStyle = self.core.prefs.sub_style();
        let size = st.size_px();
        let _ = m.set_str("sub-font-size", &format!("{:.1}", size * 4.0 / 3.0));
        let _ = m.set_double("sub-scale", size as f64 / 28.0);
        let _ = m.set_str("sub-color", &st.font_color().mpv_hex(st.font_opacity));
        let _ = m.set_str("sub-ass-override", if st.is_default_visual() { "scale" } else { "yes" });

        if st.bg_opacity > 0 {
            let bg_hex = st.bg_color().mpv_hex(st.bg_opacity);
            let _ = m.set_str("sub-back-color", &bg_hex);
            if m.set_str("sub-border-style", "background-box").is_err() {
                let _ = m.set_str("sub-border-style", "opaque-box");
            }
            let _ = m.set_str("sub-border-size", "3.0");
            let _ = m.set_str("sub-shadow-offset", "0");
            let _ = m.set_str("sub-border-color", &bg_hex);
        } else {
            let _ = m.set_str("sub-border-style", "outline-and-shadow");
            let edge_col = st.edge_color();
            let edge_hex = edge_col.mpv_hex(st.font_opacity);
            let soft_pct = ((st.font_opacity as u16 * 75) / 100) as u8;
            let soft_hex = edge_col.mpv_hex(soft_pct);
            let half_pct = ((st.font_opacity as u16 * 50) / 100) as u8;
            let half_hex = edge_col.mpv_hex(half_pct);
            let _ = SubColorOpt::alpha_byte(st.font_opacity);
            match st.edge().code {
                0 => {
                    // None
                    let _ = m.set_str("sub-border-size", "0");
                    let _ = m.set_str("sub-shadow-offset", "0");
                    let _ = m.set_str("sub-back-color", "#00000000");
                    let _ = m.set_str("sub-shadow-color", "#00000000");
                }
                1 => {
                    // Raised
                    let _ = m.set_str("sub-border-size", "1.0");
                    let _ = m.set_str("sub-border-color", &edge_hex);
                    let _ = m.set_str("sub-shadow-offset", "2.2");
                    let _ = m.set_str("sub-back-color", &soft_hex);
                    let _ = m.set_str("sub-shadow-color", &soft_hex);
                }
                2 => {
                    // Depressed
                    let _ = m.set_str("sub-border-size", "1.2");
                    let _ = m.set_str("sub-border-color", &edge_hex);
                    let _ = m.set_str("sub-shadow-offset", "1.4");
                    let _ = m.set_str("sub-back-color", &soft_hex);
                    let _ = m.set_str("sub-shadow-color", &soft_hex);
                }
                4 => {
                    // Drop Shadow
                    let _ = m.set_str("sub-border-size", "0.5");
                    let _ = m.set_str("sub-border-color", &half_hex);
                    let _ = m.set_str("sub-shadow-offset", "2.8");
                    let _ = m.set_str("sub-back-color", &soft_hex);
                    let _ = m.set_str("sub-shadow-color", &soft_hex);
                }
                _ => {
                    // Uniform (3)
                    let _ = m.set_str("sub-border-size", "2.6");
                    let _ = m.set_str("sub-border-color", &edge_hex);
                    let _ = m.set_str("sub-shadow-offset", "0");
                    let _ = m.set_str("sub-back-color", "#00000000");
                    let _ = m.set_str("sub-shadow-color", "#00000000");
                }
            }
        }
    }

    /// Osvežava izgled titlova (i u Slint prikazu i u libmpv-u) posle promene u plejeru ili podešavanjima.
    pub fn refresh_sub_style(&mut self) {
        self.apply_mpv_sub_style();
        self.last_cue_key = None;
        self.sub_changed();
        super::page::push_sub_style(self);
    }

    fn m(&self) -> Option<&Arc<Mpv>> {
        self.mpv.as_ref()
    }

    pub fn video_event(&mut self, e: VideoEvent) {
        match e {
            VideoEvent::Ready => {}
            VideoEvent::SoftwareGl => {}
            VideoEvent::Error(msg) => self.show_hint(&msg, 8_000, true),
        }
    }

    fn on_mpv(&mut self, ev: Event) {
        match ev {
            Event::Property(id, _name, v) => self.on_property(id, v),
            Event::StartFile => {
                self.file_loaded = false;
                self.restarted = false;
                self.eof = false;
                self.cache_idle = false;
                self.update_buffering();
            }
            Event::FileLoaded => {
                self.file_loaded = true;
                if let Some(m) = self.m() {
                    let _ = m.set_str("start", "none");
                }
            }
            Event::PlaybackRestart => {
                let first = !self.restarted;
                self.restarted = true;
                self.update_buffering();
                if first {
                    self.on_ready();
                }
            }
            Event::EndFile { reason, error } => {
                if reason == mpv::END_ERROR {
                    self.on_error(error);
                }
            }
            _ => {}
        }
        self.sync_live();
    }

    fn on_property(&mut self, id: u64, v: Value) {
        match id {
            P_TIME => {
                if let Some(t) = v.as_f64() {
                    let ms = (t * 1000.0) as i64;
                    let changed = ms != self.time_pos_ms;
                    self.time_pos_ms = ms;
                    if self.pending_seek < 0 {
                        self.pos = self.time_pos_ms;
                    }
                    if changed && self.paused && self.current_sub.is_some() {
                        self.sub_tick();
                    }
                }
            }
            P_DUR => {
                self.dur = v.as_f64().map(|d| (d * 1000.0) as i64).unwrap_or(0);
                if self.dur > 0 {
                    if let Some(tr) = &self.tracker {
                        tr.lock().set_duration_ms(self.dur);
                    }
                }
                self.position_changed();
                if self.dur > 0 && self.restarted {
                    self.on_ready();
                }
            }
            P_PAUSE => {
                self.paused = v.as_bool().unwrap_or(false);
                self.changed();
                self.on_playing_changed();
                self.update_awake();
                super::page::playing_changed(self);
            }
            P_PFC => {
                self.pfc = v.as_bool().unwrap_or(false);
                self.update_buffering();
            }
            P_IDLE => {
                self.core_idle = v.as_bool().unwrap_or(false);
                self.update_buffering();
            }
            P_SEEKING => {
                self.seeking = v.as_bool().unwrap_or(false);
                self.update_buffering();
            }
            P_EOF => {
                let on = v.as_bool().unwrap_or(false);
                if on && self.file_loaded && !self.eof {
                    self.eof = true;
                    self.update_awake();
                    self.on_ended();
                } else if !on {
                    self.eof = false;
                    self.update_awake();
                }
            }
            P_CACHE => self.buffered = v.as_f64().map(|d| (d * 1000.0) as i64).unwrap_or(0),
            P_CACHE_IDLE => self.cache_idle = v.as_bool().unwrap_or(false),
            P_SEEKABLE => {
                self.seekable = v.as_bool().unwrap_or(false);
                self.changed();
            }
            P_TRACKS => {
                self.tracks = v.as_array().cloned().unwrap_or_default();
                if !self.tracks.is_empty() {
                    self.tracks_known = true;
                    self.maybe_auto_pick();
                }
            }
            P_AID => self.audio_track_changed(),
            P_VOLUME => {
                if let Some(x) = v.as_f64() {
                    self.volume = x.round() as i64;
                    self.changed();
                }
            }
            P_MUTE => {
                self.muted = v.as_bool().unwrap_or(false);
                self.changed();
            }
            _ => {}
        }
    }

    fn update_buffering(&mut self) {
        let on = if self.mpv.is_none() || !self.active {
            false
        } else {
            let loading = self.loaded_video_id.is_some() && !self.restarted;
            loading || self.pfc || (self.seeking && self.core_idle) || (self.core_idle && !self.paused && !self.eof)
        };
        if on != self.buffering {
            self.buffering = on;
            self.changed();
            self.on_buffering_changed(on);
        }
        self.sync_live();
    }

    // =============================================================================================
    // otvaranje / zatvaranje

    pub fn open(&mut self, ctx: Ctx, stream: Stream, external_after_prepare: bool) {
        self.meta = self.core.cache_get(&format!("{}:{}", ctx.type_, ctx.meta_id));
        self.ctx = ctx;
        self.stream = Some(stream);
        self.external_after_prepare = external_after_prepare;
        self.external_mode = false;
        self.active = true;
        self.resize_idx = 0;
        self.title = self.ctx.name.clone();
        self.subtitle = String::new();
        self.hint = String::new();
        self.focus = Focus::Page;
        self.changed();
        self.sub_changed();
        // Priprema torrenta za eksterni plejer ne koristi ugrađeni mpv ni OpenGL video izlaz.
        if self.external_after_prepare {
            if let Some(s) = self.stream.clone() {
                if s.url.is_none() && s.info_hash.is_some() {
                    self.open_job += 1;
                    self.start_torrent(s, 0, true);
                    self.sync_live();
                    return;
                }
            }
        }
        // Oslobodi RAM keš postera dok plejer zauzima ceo ekran: na Androidu kompletno (18–28 MB),
        // na desktopu na 25% (štedi ~40–100 MB); sve slike se po izlasku odmah vraćaju iz disk keša.
        if cfg!(target_os = "android") {
            crate::ui::images::images().borrow_mut().clear();
            if cfg!(target_pointer_width = "32") || lumo_core::prefs::total_ram_bytes() < (5u64 << 29) {
                self.core.cache_clear();
            }
            crate::platform::purge_allocator();
        } else {
            crate::ui::images::images().borrow_mut().trim_to_fraction(4);
        }
        if !self.ensure_mpv() {
            return;
        }
        self.apply_resize();
        // podešavanja koja su se možda promenila od pokretanja
        let max_mib = self.normal_max_bytes_mib();
        if let Some(m) = self.m() {
            let _ = m.set_str("hwdec", &hwdec_for(&self.core.prefs.hwdec()));
            let _ = m.set_str("demuxer-max-bytes", &format!("{max_mib}MiB"));
            let _ = m.set_str("demuxer-max-back-bytes", &format!("{}MiB", Self::normal_back_bytes_mib()));
        }
        self.tap.enabled.store(self.core.prefs.auto_sub_sync(), Ordering::SeqCst);
        self.open_job += 1;
        video::set_visible(true);
        self.when_video_ready(self.open_job, Instant::now() + Duration::from_secs(3));
        if self.meta.is_none() && self.ctx.type_ != "movie" {
            self.load_meta();
        }
        timer_repeat(&self.timers.save, 15_000, |p| p.save_tick());
        timer_repeat(&self.timers.pos, 250, |p| p.pos_tick());
        timer_repeat(&self.timers.analysis, 2_000, |p| p.check_analysis());
        timer_repeat(&self.timers.next_ep, 1_000, |p| p.check_next_prompt());
        if self.core.prefs.auto_sub_sync() {
            self.start_auto_sync();
        }
        self.sync_live();
    }

    /// mpv otvara video izlaz tek kad postoji render kontekst (pravi ga notifier pri crtanju).
    fn when_video_ready(&mut self, job: u64, deadline: Instant) {
        if job != self.open_job || !self.active {
            return;
        }
        if !video::has_context() && !video::failed() && Instant::now() < deadline {
            video::request_redraw();
            self.timers.ready.start(slint::TimerMode::SingleShot, Duration::from_millis(30), move || {
                with_player(|p| p.when_video_ready(job, deadline));
            });
            return;
        }
        let s = self.stream.clone();
        if let Some(s) = s {
            let start = self.resume_position();
            self.prepare(s, start, true);
        }
    }

    /// Izlazak iz plejera.
    pub fn close(&mut self) {
        if !self.active {
            return;
        }
        self.save_progress(-1);
        self.core.stremio.player_closed();
        self.open_job += 1;
        self.next_loading = false;
        self.cancel_torrent_job();
        self.stop_analysis();
        self.reset_intro();
        for t in [
            &self.timers.sub,
            &self.timers.intro,
            &self.timers.auto,
            &self.timers.save,
            &self.timers.stats,
            &self.timers.tick,
            &self.timers.commit,
            &self.timers.pos,
            &self.timers.analysis,
            &self.timers.hide,
            &self.timers.ready,
            &self.timers.next_ep,
            &self.timers.stats_overlay,
        ] {
            t.stop();
        }
        if let Some(m) = self.m() {
            let _ = m.command(&["stop"]);
        }
        self.release_torrent();
        self.loaded_video_id = None;
        self.active = false;
        self.buffering = false;
        self.torrent_status.clear();
        self.stats.clear();
        self.sub_lines.clear();
        self.ext_subs.clear();
        self.tracks.clear();
        self.tap.clear();
        self.tracker = None;
        self.tracker_pub = None;
        self.tracker_for = None;
        self.tracker_cues = None;
        self.sync_key = None;
        self.sync_saved = None;
        self.meta = None;
        self.stream = None;
        self.pending_seek = -1;
        self.intro_a = -1.0;
        self.intro_b = -1.0;
        self.skip_visible = false;
        self.next_prompt_visible = false;
        self.next_prompt_title.clear();
        self.next_prompt_label.clear();
        self.next_prompt_progress = -1.0;
        self.next_prompt_dismissed = false;
        self.next_prompt_started = None;
        self.stats_overlay_open = false;
        self.stats_overlay_text.clear();
        self.current_sub = None;
        self.current_sub_ref = None;
        self.controls_visible = false;
        self.episodes_open = false;
        self.sub_style_open = false;
        self.sub_style_sub = None;
        self.sub_style_focus = 0;
        self.external_mode = false;
        self.external_after_prepare = false;
        crate::platform::audio_equalizer(false);
        video::set_visible(false);
        self.release_mpv();
        if cfg!(target_os = "android") {
            crate::platform::purge_allocator();
        }
        self.update_awake();
        self.changed();
        self.sub_changed();
        self.intro_changed();
        self.sync_live();
    }

    fn fatal(&mut self, title: &str, message: &str) {
        let (t, m) = (title.to_string(), message.to_string());
        later(move || {
            dialogs::message_buttons(&t, &m, vec![(tr("Back", "Nazad").into(), Some(Box::new(request_close) as Action))]);
        });
    }

    /// Izlazak iz aplikacije: reprodukcija staje.
    pub fn shutdown(&mut self) {
        self.close();
        if let Some(m) = self.m() {
            let _ = m.command(&["stop"]);
        }
        self.awake.close();
    }

    // =============================================================================================
    // priprema videa

    fn resume_position(&self) -> i64 {
        match self.core.library.progress(&self.ctx.video_id) {
            Some(p) if p[0] > 30_000 && !is_finished(p[0], p[1]) => p[0],
            _ => 0,
        }
    }

    fn is_local_torrent(url: &str) -> bool {
        url.starts_with("http://127.0.0.1:") && url.contains("/t/")
    }

    fn prepare(&mut self, s: Stream, start_pos: i64, new_stream: bool) {
        // druga epizoda: prepoznavanje uvoda prethodne se zatvara odmah
        if self.intro_for.is_some() && self.intro_for.as_deref() != Some(self.ctx.video_id.as_str()) {
            self.reset_intro();
        }
        if s.url.is_none() && s.info_hash.is_some() {
            self.start_torrent(s, start_pos, new_stream);
            return;
        }
        let Some(url) = s.url.clone() else {
            request_close();
            return;
        };
        self.stream = Some(s.clone());
        let local_torrent = Self::is_local_torrent(&url);
        if !local_torrent {
            // druga epizoda sa diska ili HTTP izvora: torrent koji se još priprema ne sme da je zameni
            if self.torrent_cancel.is_some() {
                self.cancel_torrent_job();
                self.torrent_status.clear();
            }
            if self.torrent_hash.is_some() {
                self.cancel_torrent_job();
                self.release_torrent();
            }
        }
        let Some(m) = self.mpv.clone() else { return };
        // lokalni torrent server već kešira fajl na disku (klizni prozor), pa mpv ne mora da duplira stotine MB u RAM-u
        let (max_mib, back_mib) = if local_torrent {
            let low = lumo_core::prefs::is_low_ram_android();
            let cap = if low {
                8
            } else if cfg!(target_os = "android") {
                16
            } else {
                32
            };
            let back = if low {
                2
            } else if cfg!(target_os = "android") {
                4
            } else {
                16
            };
            (self.normal_max_bytes_mib().min(cap), back)
        } else {
            (self.normal_max_bytes_mib(), Self::normal_back_bytes_mib())
        };
        let _ = m.set_str("demuxer-max-bytes", &format!("{max_mib}MiB"));
        let _ = m.set_str("demuxer-max-back-bytes", &format!("{back_mib}MiB"));
        // lokalni torrent server čeka delove do 2 min — plejer ne sme ranije da odustane
        let _ = m.set_str("network-timeout", if local_torrent { "150" } else { "30" });
        let hdrs: Vec<String> = s.headers.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("user-agent")).map(|(k, v)| format!("{k}: {v}")).collect();
        // mpv lista stringova: elementi razdvojeni zarezom (zarez u vrednosti se escape-uje)
        let list = hdrs.iter().map(|h| h.replace('\\', "\\\\").replace(',', "\\,")).collect::<Vec<_>>().join(",");
        let _ = m.set_str("http-header-fields", &list);
        let ua = s.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("user-agent")).map(|(_, v)| v.clone()).unwrap_or_else(|| lumo_core::http::user_agent().to_string());
        let _ = m.set_str("user-agent", &ua);
        let http_proxy = if local_torrent {
            String::new()
        } else {
            lumo_core::privacy::active_http_proxy().unwrap_or_default()
        };
        let _ = m.set_str("http-proxy", &http_proxy);
        self.title = self.ctx.name.clone();
        self.subtitle = self.ctx.label.clone().filter(|l| !l.is_empty()).unwrap_or_else(|| s.name.clone().unwrap_or_default().replace('\n', " "));
        if new_stream {
            self.reset_subtitles();
        }
        self.configure_sub_langs();
        self.apply_mpv_sub_style();
        self.apply_audio_eq();
        self.loaded_video_id = Some(self.ctx.video_id.clone());
        self.file_loaded = false;
        self.restarted = false;
        self.eof = false;
        self.cache_idle = false;
        self.next_prompt_visible = false;
        self.next_prompt_progress = -1.0;
        self.next_prompt_dismissed = false;
        self.next_prompt_started = None;
        self.dur = 0;
        self.pos = start_pos;
        self.time_pos_ms = start_pos;
        let _ = m.set_str("start", &if start_pos > 0 { format!("{:.3}", start_pos as f64 / 1000.0) } else { "none".into() });
        let _ = m.set_flag("pause", false);
        if let Err(e) = m.command(&["loadfile", &url, "replace"]) {
            self.fatal(tr("Playback error", "Greška pri reprodukciji"), &e);
            return;
        }
        self.update_buffering();
        self.start_intro();
        if new_stream && start_pos > 0 {
            self.show_hint(&format!("{} {}", tr("Resuming from", "Nastavljam od"), format_time(start_pos)), 2_500, false);
        }
        if new_stream {
            self.load_subtitle_list();
        }
        self.update_episode_buttons();
        self.restart_analysis(start_pos);
        self.update_awake();
        self.changed();
        self.position_changed();
        self.sync_live();
    }

    /// Ugrađeni titl na željenom jeziku se uključuje sam.
    fn configure_sub_langs(&self) {
        let Some(m) = self.m() else { return };
        let mut langs: Vec<String> = vec![];
        if self.core.prefs.auto_subs() {
            for code in self.core.prefs.sub_lang_list() {
                let n = lang::norm(Some(&code));
                for v in [n.clone(), code.clone()] {
                    if !langs.contains(&v) {
                        langs.push(v);
                    }
                }
                if let Some(two) = lang::two_letter(&n) {
                    if !langs.iter().any(|x| x == two) {
                        langs.push(two.to_string());
                    }
                }
            }
        }
        let _ = m.set_str("slang", &langs.join(","));
        let _ = m.set_str("sid", "auto");
    }

    // =============================================================================================
    // torrent

    fn start_torrent(&mut self, s: Stream, start_pos: i64, new_stream: bool) {
        let Some(h) = s.info_hash.clone() else { return };
        self.cancel_torrent_job();
        self.timers.tick.stop();
        // prethodni video ne sme da nastavi da svira dok se ovaj priprema
        if let Some(m) = self.m() {
            let _ = m.command(&["stop"]);
        }
        self.loaded_video_id = None;
        self.stop_analysis();
        // isti torrent (sezonski paket) ostaje još 90 s, pa ga nova priprema odmah preuzima
        self.release_torrent();
        self.stream = Some(s.clone());
        self.title = self.ctx.name.clone();
        self.subtitle = self.ctx.label.clone().filter(|l| !l.is_empty()).unwrap_or_else(|| s.name.clone().unwrap_or_default().replace('\n', " "));
        self.buffering = true;
        self.torrent_status = tr("Starting torrent…", "Pokrećem torrent…").into();
        self.changed();
        let trackers: Vec<String> = s.sources.iter().filter_map(|x| x.strip_prefix("tracker:")).map(String::from).collect();
        let cancel = Arc::new(AtomicBool::new(false));
        self.torrent_cancel = Some(cancel.clone());
        self.torrent_job += 1;
        let job = self.torrent_job;
        let (file_idx, hint) = (s.file_idx, s.filename.clone());
        spawn(
            lumo_core::pool::bg(),
            move || {
                let mut status = |st: TorrentStatus| {
                    on_ui(move || {
                        if let Some(a) = crate::app::try_app() {
                            if let Ok(mut p) = a.player.try_borrow_mut() {
                                p.show_torrent_status(&st, job);
                            }
                        }
                    });
                };
                torrent::engine().prepare(&h, file_idx, &trackers, hint.as_deref(), &mut status, &cancel)
            },
            move |res| {
                with_player(|p| match res {
                    Ok(prepared) => p.torrent_ready(job, prepared, s, start_pos, new_stream),
                    Err(e) => {
                        if job != p.torrent_job || matches!(e, TorrentError::Cancelled) {
                            return;
                        }
                        p.torrent_cancel = None;
                        p.buffering = false;
                        p.torrent_status.clear();
                        p.changed();
                        let msg = e.to_string();
                        later(move || {
                            dialogs::message_buttons(
                                "Torrent",
                                if msg.is_empty() { tr("Unable to start torrent.", "Torrent nije moguće pokrenuti.") } else { &msg },
                                vec![(tr("Back", "Nazad").into(), Some(Box::new(request_close) as Action))],
                            )
                        });
                    }
                })
            },
        );
    }

    fn torrent_ready(&mut self, job: u64, prepared: torrent::engine::PreparedFile, s: Stream, start_pos: i64, new_stream: bool) {
        if job != self.torrent_job || !self.active {
            torrent::engine().release(&prepared.hash);
            return;
        }
        self.torrent_cancel = None;
        self.torrent_hash = Some(prepared.hash.clone());
        self.torrent_name = Some(prepared.name.clone());
        self.torrent_size = prepared.size;
        self.torrent_status.clear();
        self.changed();
        if self.controls_visible {
            timer_repeat(&self.timers.stats, 1_000, |p| p.stats_tick());
            self.stats_tick();
        }
        if prepared.free_bytes > 0 && prepared.free_bytes < prepared.size {
            let warn = if is_sr() {
                format!(
                    "Malo mesta na disku: video ima {}, slobodno {}. Reprodukcija može da stane pre kraja — izaberi manji izvor.",
                    format_size(prepared.size),
                    format_size(prepared.free_bytes)
                )
            } else {
                format!(
                    "Low disk space: video is {}, {} free. Playback may stop before the end — choose a smaller source.",
                    format_size(prepared.size),
                    format_size(prepared.free_bytes)
                )
            };
            self.show_hint(&warn, 9_000, true);
        }
        let url = torrent::server::server().url(&prepared.hash, prepared.file_index, false);
        let playable = s.with_url(&url);
        if self.external_after_prepare {
            self.stream = Some(playable);
            self.buffering = false;
            self.external_mode = true;
            self.focus = Focus::Finish;
            self.changed();
            self.update_awake();
            self.show_hint(tr("Playing in external player", "Pušta se u eksternom plejeru"), 8_000, true);
            if !playback::open_external(&url, &display_title(&self.ctx), &[]) {
                self.show_hint(playback::no_external(), 6_000, true);
            }
            return;
        }
        self.prepare(playable, start_pos, new_stream);
    }

    fn show_torrent_status(&mut self, st: &TorrentStatus, job: u64) {
        if job != self.torrent_job || self.torrent_cancel.is_none() {
            return;
        }
        let speed = format_speed(st.download_rate);
        let t = match st.stage {
            Stage::Starting => tr("Starting torrent…", "Pokrećem torrent…").to_string(),
            Stage::Metadata => {
                if is_sr() {
                    format!("Tražim peer-ove…  {} povezano  ·  {speed}", st.peers)
                } else {
                    format!("Finding peers…  {} connected  ·  {speed}", st.peers)
                }
            }
            Stage::Buffering => {
                let mut t = if is_sr() {
                    format!("Baferujem {}%  ·  {} peer-a  ·  {speed}", (st.buffer_progress * 100.0) as i64, st.peers)
                } else {
                    format!("Buffering {}%  ·  {} peers  ·  {speed}", (st.buffer_progress * 100.0) as i64, st.peers)
                };
                if let Some(n) = &st.file_name {
                    t.push_str(&format!("\n{n}  ({})", format_size(st.file_size)));
                }
                t
            }
            Stage::Ready => tr("Starting playback…", "Pokrećem reprodukciju…").into(),
        };
        self.torrent_status = t;
        self.changed();
    }

    /// Dok plejer čeka podatke torrenta: peer-ovi i brzina.
    fn torrent_tick(&mut self) {
        let Some(h) = self.torrent_hash.clone().filter(|_| self.buffering) else {
            self.timers.tick.stop();
            if self.torrent_cancel.is_none() && !self.torrent_status.is_empty() {
                self.torrent_status.clear();
                self.changed();
            }
            return;
        };
        if let Some(st) = torrent::engine().status(&h) {
            self.torrent_status = if is_sr() {
                format!("Baferujem  ·  {} peer-a  ·  {}", st.peers, format_speed(st.download_rate))
            } else {
                format!("Buffering  ·  {} peers  ·  {}", st.peers, format_speed(st.download_rate))
            };
            self.changed();
        }
    }

    fn on_buffering_changed(&mut self, on: bool) {
        if self.torrent_hash.is_none() {
            return;
        }
        if on {
            if !self.timers.tick.running() {
                timer_once(&self.timers.tick_delay, 700, |p| {
                    if p.buffering {
                        timer_repeat(&p.timers.tick, 1_000, |p| p.torrent_tick());
                    }
                });
            }
        } else {
            self.timers.tick.stop();
            if self.torrent_cancel.is_none() && !self.torrent_status.is_empty() {
                self.torrent_status.clear();
                self.changed();
            }
        }
    }

    /// Gore desno: brzina preuzimanja i broj peer-ova (samo za ugrađeni torrent).
    fn stats_tick(&mut self) {
        let Some(h) = self.torrent_hash.clone().filter(|_| self.controls_visible) else {
            self.timers.stats.stop();
            if !self.stats.is_empty() {
                self.stats.clear();
                self.changed();
            }
            return;
        };
        if let Some(st) = torrent::engine().status(&h) {
            self.stats = if is_sr() {
                format!("{}  ·  {} peer-a", format_speed(st.download_rate), st.peers)
            } else {
                format!("{}  ·  {} peers", format_speed(st.download_rate), st.peers)
            };
            self.changed();
        }
    }

    fn cancel_torrent_job(&mut self) {
        let c = self.torrent_cancel.take();
        self.torrent_job += 1;
        if let Some(c) = c {
            c.store(true, Ordering::SeqCst);
        }
    }

    fn release_torrent(&mut self) {
        self.timers.tick.stop();
        self.timers.stats.stop();
        self.stats.clear();
        if let Some(h) = self.torrent_hash.take() {
            torrent::engine().release(&h);
        }
        self.torrent_name = None;
        self.torrent_size = 0;
    }

    // =============================================================================================
    // stanja reprodukcije

    fn on_ready(&mut self) {
        self.update_buffering();
        self.intro_on_ready();
        // trajanje je poznato: torrent preuzima ~4 min unapred (po bitrate-u)
        if let Some(h) = &self.torrent_hash {
            if self.dur > 0 {
                torrent::engine().set_duration(h, self.torrent_size, self.dur);
            }
        }
        self.position_changed();
    }

    fn on_playing_changed(&mut self) {
        if self.paused {
            self.timers.sub.stop();
            self.save_progress(-1);
        } else if self.current_sub.is_some() {
            timer_repeat(&self.timers.sub, 100, |p| p.sub_tick());
            self.sub_tick();
        }
    }

    /// Ekran budan dok video svira ili se učitava.
    pub fn update_awake(&self) {
        let want = self.active && !self.external_mode && !self.paused && !self.eof && self.loaded_video_id.is_some();
        self.awake.set(want);
    }

    fn ended_early(&self) -> bool {
        let (dur, pos) = (self.dur, self.time_pos_ms);
        dur > 0 && pos < dur - 60_000 && !is_finished(pos, dur)
    }

    fn on_ended(&mut self) {
        let dur = self.dur;
        // prekid pre kraja nije "odgledano": pamti se stvarno mesto i nudi se ponovni pokušaj
        if self.ended_early() {
            self.save_progress(-1);
            self.show_play_error(tr(
                "Connection to the source was lost before the end of the video (the link may have expired or the network dropped).",
                "Veza sa izvorom je prekinuta pre kraja videa (link je možda istekao ili nema mreže).",
            ));
            return;
        }
        if dur > 0 {
            self.save_progress(dur);
        }
        if self.next_video().is_some() {
            self.play_next();
        } else {
            request_close();
        }
    }

    fn on_error(&mut self, err: i32) {
        if !self.active || self.loaded_video_id.is_none() {
            return;
        }
        self.buffering = false;
        self.changed();
        let msg = match err {
            -13 => tr(
                "Unable to load video (the link may have expired or there is no network connection).",
                "Video nije moguće učitati (link je možda istekao ili nema mreže).",
            )
            .to_string(),
            -17 => tr("File format is not supported.", "Format fajla nije podržan.").into(),
            -16 => tr("Nothing playable found in this file.", "U fajlu nema ničeg za reprodukciju.").into(),
            -14 | -15 => tr("Unable to play video or audio on this device.", "Video ili zvuk nije moguće prikazati na ovom uređaju.").into(),
            _ => format!("{} {err}", tr("Error", "Greška")),
        };
        self.show_play_error(&msg);
    }

    fn show_play_error(&mut self, msg: &str) {
        let text = format!(
            "{msg}\n\n{}",
            tr("Try again, pick another source, or use an external player.", "Probaj ponovo, drugi izvor ili eksterni plejer.")
        );
        later(move || {
            dialogs::message_buttons(
                tr("Playback error", "Greška pri reprodukciji"),
                &text,
                vec![
                    (tr("Back", "Nazad").into(), Some(Box::new(request_close) as Action)),
                    (tr("External player", "Eksterni plejer").into(), Some(Box::new(|| with_player(|p| p.open_external())) as Action)),
                    (tr("Retry", "Ponovo").into(), Some(Box::new(|| with_player(|p| p.retry())) as Action)),
                ],
            )
        });
    }

    fn retry(&mut self) {
        if let Some(s) = self.stream.clone() {
            let t = self.time_pos_ms;
            self.prepare(s, t, false);
        }
    }

    // =============================================================================================
    // kontrole

    pub fn toggle_play(&mut self) {
        let Some(m) = self.mpv.clone() else { return };
        if self.loaded_video_id.is_none() {
            return;
        }
        if self.eof {
            if self.ended_early() {
                self.retry();
                return;
            }
            self.seek_fast(0);
        }
        let p = m.get_flag("pause").unwrap_or(false);
        let _ = m.set_flag("pause", !p);
    }

    pub fn play(&mut self) {
        if let Some(m) = self.m() {
            let _ = m.set_flag("pause", false);
        }
    }

    pub fn pause(&mut self) {
        if let Some(m) = self.m() {
            let _ = m.set_flag("pause", true);
        }
    }

    /// Video ide (učitan, nije pauziran ni završen).
    pub fn is_playing(&self) -> bool {
        self.active && self.loaded_video_id.is_some() && !self.paused && !self.eof
    }

    /// Android: aplikacija u pozadini — pauza, napredak na disk i na Stremio nalog.
    pub fn background(&mut self) {
        if !self.active {
            return;
        }
        self.pause();
        self.save_progress(-1);
        self.core.stremio.player_closed();
    }

    /// Pomeranje sa odloženim skokom: više pritisaka = jedan skok (štedi mrežu i bafer).
    pub fn scrub(&mut self, delta: i64, from_key: bool) {
        if self.dur <= 0 || !self.seekable {
            return;
        }
        let base = if self.pending_seek >= 0 { self.pending_seek } else { self.time_pos_ms };
        self.pending_seek = (base + delta).clamp(0, (self.dur - 1_000).max(0));
        self.position_changed();
        super::page::show_controls(self);
        timer_once(&self.timers.commit, if from_key { SEEK_WHILE_HELD_MS } else { SEEK_TAP_MS }, |p| p.commit_seek());
        self.check_intro();
    }

    pub fn scrub_key_released(&mut self) {
        if self.pending_seek < 0 {
            return;
        }
        timer_once(&self.timers.commit, SEEK_AFTER_RELEASE_MS, |p| p.commit_seek());
    }

    fn commit_seek(&mut self) {
        if self.pending_seek >= 0 {
            let t = self.pending_seek;
            self.seek_fast(t);
            self.last_cue_key = None;
        }
        self.pending_seek = -1;
        self.position_changed();
    }

    pub fn seek_fraction(&mut self, f: f32) {
        if self.dur <= 0 || !self.seekable {
            return;
        }
        self.timers.commit.stop();
        self.pending_seek = -1;
        let t = (self.dur as f64 * f.clamp(0.0, 1.0) as f64) as i64;
        self.seek_fast(t);
    }

    /// Skok na ključni frejm (brzo, bez dekodiranja do tačnog mesta — posebno kod torrenta).
    fn seek_fast(&mut self, to: i64) {
        let Some(m) = self.mpv.clone() else { return };
        self.pos = to;
        self.time_pos_ms = to;
        let _ = m.command(&["seek", &format!("{:.3}", to as f64 / 1000.0), "absolute+keyframes"]);
        self.analysis_seeked(to);
        self.last_cue_key = None;
        if self.current_sub.is_some() {
            self.sub_tick();
        }
        self.position_changed();
        self.sync_live();
    }

    fn pos_tick(&mut self) {
        // Dok su kontrole sakrivene preko celog ekrana, traka napretka i sat nisu vidljivi —
        // nema potrebe za formatiranjem stringova i osvežavanjem Slint propertija 4× u sekundi.
        if self.controls_visible || self.pending_seek >= 0 {
            self.position_changed();
        }
    }

    pub fn set_controls_visible(&mut self, v: bool) {
        self.controls_visible = v;
        if v {
            self.position_changed();
            if self.torrent_hash.is_some() && !self.timers.stats.running() {
                timer_repeat(&self.timers.stats, 1_000, |p| p.stats_tick());
                self.stats_tick();
            }
        } else {
            self.timers.stats.stop();
        }
    }

    /// Titl iznad kontrola: frac = deo visine prozora koji zauzima donja traka.
    pub fn set_sub_lift(&mut self, frac: f64) {
        self.sub_lift = frac.max(0.0);
        if let Some(m) = self.m() {
            let _ = m.set_int("sub-margin-y", (50.0 + self.sub_lift * 720.0) as i64);
        }
    }

    pub fn cycle_resize(&mut self) {
        let names = resize_names();
        self.resize_idx = (self.resize_idx + 1) % names.len();
        self.apply_resize();
        self.show_hint(names[self.resize_idx], 2_500, true);
        self.changed();
    }

    fn apply_resize(&self) {
        let Some(m) = self.m() else { return };
        match self.resize_idx {
            0 => {
                let _ = m.set_flag("keepaspect", true);
                let _ = m.set_double("panscan", 0.0);
            }
            1 => {
                let _ = m.set_flag("keepaspect", true);
                let _ = m.set_double("panscan", 1.0);
            }
            _ => {
                let _ = m.set_flag("keepaspect", false);
                let _ = m.set_double("panscan", 0.0);
            }
        }
    }

    /// Klizač jačine zvuka (0–130 %).
    pub fn set_volume(&mut self, value: i64) {
        let v = value.clamp(0, 130);
        if let Some(m) = self.m() {
            let _ = m.set_double("volume", v as f64);
            if v > 0 && self.muted {
                let _ = m.set_flag("mute", false);
            }
        }
        self.volume = v;
        timer_once(&self.timers.volume_save, 600, |p| p.core.prefs.set_volume(p.volume));
        self.changed();
    }

    pub fn change_volume(&mut self, delta: i64) {
        let Some(m) = self.mpv.clone() else { return };
        let v = (self.volume + delta).clamp(0, 130);
        let _ = m.set_double("volume", v as f64);
        if v > 0 && self.muted {
            let _ = m.set_flag("mute", false);
        }
        self.volume = v;
        self.core.prefs.set_volume(v);
        self.show_hint(&format!("{}: {v}%", tr("Volume", "Jačina zvuka")), 1_200, true);
        self.changed();
    }

    pub fn toggle_mute(&mut self) {
        let Some(m) = self.mpv.clone() else { return };
        let now = !m.get_flag("mute").unwrap_or(false);
        let _ = m.set_flag("mute", now);
        let t = if now {
            tr("Muted", "Zvuk isključen").to_string()
        } else {
            format!("{}: {}%", tr("Volume", "Jačina zvuka"), self.volume)
        };
        self.show_hint(&t, 1_200, true);
    }

    pub fn open_external(&mut self) {
        let Some(s) = self.stream.clone() else { return };
        let Some(url) = s.url.clone() else { return };
        self.pause();
        if !playback::open_external(&url, &display_title(&self.ctx), &s.headers) {
            self.show_hint(playback::no_external(), 6_000, true);
        }
    }

    // =============================================================================================
    // poruka u plejeru

    /// Kratka poruka. Obaveštenja samo ako su uključena; important = uvek.
    pub fn show_hint(&mut self, text: &str, ms: u64, important: bool) {
        if !important && !self.core.prefs.notifications() {
            return;
        }
        self.hint = text.to_string();
        super::page::push_hint(self);
        timer_once(&self.timers.hint, ms, |p| {
            p.hint.clear();
            super::page::push_hint(p);
        });
    }

    // =============================================================================================
    // sledeća epizoda / lista epizoda

    fn next_video(&mut self) -> Option<Video> {
        let m = self.meta.clone().or_else(|| self.core.cache_get(&format!("{}:{}", self.ctx.type_, self.ctx.meta_id)))?;
        self.meta = Some(m.clone());
        m.next_after(&self.ctx.video_id).cloned()
    }

    pub fn play_next(&mut self) {
        self.next_prompt_visible = false;
        self.next_prompt_progress = -1.0;
        self.next_prompt_started = None;
        self.next_prompt_dismissed = true;
        super::page::push_next_prompt(self);
        if let Some(n) = self.next_video() {
            self.play_episode(n, tr("Next episode", "Sledeća epizoda"));
        }
    }

    pub fn dismiss_next_prompt(&mut self) {
        self.next_prompt_dismissed = true;
        self.next_prompt_visible = false;
        self.next_prompt_progress = -1.0;
        self.next_prompt_started = None;
        super::page::push_next_prompt(self);
    }

    /// Odbrojavanje za sledeću epizodu u poslednjih 35 s epizode (uz opciju u Podešavanjima).
    fn check_next_prompt(&mut self) {
        if !self.active || !self.has_next || self.external_mode || self.dur < 120_000 || self.next_loading || self.eof {
            if self.next_prompt_visible {
                self.next_prompt_visible = false;
                self.next_prompt_progress = -1.0;
                self.next_prompt_started = None;
                super::page::push_next_prompt(self);
            }
            return;
        }
        let rem_ms = self.dur - self.time_pos_ms;
        if rem_ms > 45_000 {
            self.next_prompt_dismissed = false;
            if self.next_prompt_visible {
                self.next_prompt_visible = false;
                self.next_prompt_progress = -1.0;
                self.next_prompt_started = None;
                super::page::push_next_prompt(self);
            }
            return;
        }
        if self.next_prompt_dismissed || self.buffering || self.episodes_open || self.sub_style_open || self.skip_visible {
            if self.next_prompt_visible {
                self.next_prompt_visible = false;
                self.next_prompt_progress = -1.0;
                self.next_prompt_started = None;
                super::page::push_next_prompt(self);
            }
            return;
        }
        if rem_ms <= 35_000 && rem_ms > 1_500 {
            let Some(nxt) = self.next_video() else { return };
            let auto = self.core.prefs.auto_next_episode();
            let title = nxt.label();
            let (label, progress) = if auto {
                if self.paused {
                    self.next_prompt_started = None;
                    (tr("Play now", "Pusti odmah").to_string(), -1.0)
                } else {
                    let (started, total_wait) = *self
                        .next_prompt_started
                        .get_or_insert_with(|| (Instant::now(), 10i64.min((rem_ms / 1000).max(3))));
                    let elapsed = started.elapsed().as_secs() as i64;
                    let left = total_wait - elapsed;
                    if left <= 0 {
                        self.play_next();
                        return;
                    }
                    let prog = (left as f32 / total_wait.max(1) as f32).clamp(0.0, 1.0);
                    (format!("{} ({left} s)", tr("Play now", "Pusti odmah")), prog)
                }
            } else {
                self.next_prompt_started = None;
                (tr("Next episode", "Sledeća epizoda").to_string(), -1.0)
            };
            let changed = !self.next_prompt_visible
                || self.next_prompt_title != title
                || self.next_prompt_label != label
                || (self.next_prompt_progress - progress).abs() > 0.001;
            self.next_prompt_visible = true;
            self.next_prompt_title = title;
            self.next_prompt_label = label;
            self.next_prompt_progress = progress;
            if changed {
                super::page::push_next_prompt(self);
            }
        }
    }

    pub fn toggle_stats_overlay(&mut self) {
        self.stats_overlay_open = !self.stats_overlay_open;
        if self.stats_overlay_open {
            self.refresh_stats_overlay();
            timer_repeat(&self.timers.stats_overlay, 1_000, |p| p.refresh_stats_overlay());
        } else {
            self.timers.stats_overlay.stop();
            self.stats_overlay_text.clear();
            super::page::push_stats_overlay(self);
        }
    }

    pub fn close_stats_overlay(&mut self) {
        if self.stats_overlay_open {
            self.toggle_stats_overlay();
        }
    }

    fn refresh_stats_overlay(&mut self) {
        if !self.stats_overlay_open || !self.active {
            self.timers.stats_overlay.stop();
            return;
        }
        let mut lines: Vec<String> = Vec::with_capacity(6);
        if let Some(m) = self.m() {
            let vw = m.get_int("video-params/w").unwrap_or(0);
            let vh = m.get_int("video-params/h").unwrap_or(0);
            let vcodec = m
                .get_str("video-format")
                .or_else(|| m.get_str("video-codec-name"))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "?".into());
            let hw = m.get_str("hwdec-current").filter(|s| !s.is_empty()).unwrap_or_else(|| "sw".into());
            let fps = m.get_double("estimated-vf-fps").or_else(|| m.get_double("container-fps")).unwrap_or(0.0);
            let drops = m.get_int("frame-drop-count").unwrap_or(0);
            lines.push(format!("Video: {vw}×{vh} · {vcodec} · hw={hw} · {fps:.1} fps · drop {drops}"));

            let acodec = m.get_str("audio-codec-name").unwrap_or_else(|| "?".into());
            let ach = m.get_int("audio-params/channel-count").unwrap_or(0);
            let asr = m.get_int("audio-params/samplerate").unwrap_or(0);
            let eq = if self.core.prefs.auto_sound_eq() { "EQ ON" } else { "EQ off" };
            lines.push(format!("Audio: {acodec} · {ach} ch · {} kHz · {eq}", asr / 1000));

            let cache_s = m.get_double("demuxer-cache-duration").unwrap_or(0.0);
            let fw_bytes = m
                .get_node("demuxer-cache-state")
                .and_then(|v| v.get("fw-bytes").and_then(|x| x.as_i64()))
                .unwrap_or(0);
            let cache_mb = fw_bytes as f64 / 1_048_576.0;
            let vbr = m.get_double("video-bitrate").unwrap_or(0.0) / 1_000_000.0;
            let idle = if self.cache_idle { "full" } else { "fill" };
            if vbr > 0.05 {
                lines.push(format!("Cache: {cache_s:.1} s ({cache_mb:.1} MB, {idle}) · {vbr:.1} Mbps"));
            } else {
                lines.push(format!("Cache: {cache_s:.1} s ({cache_mb:.1} MB, {idle})"));
            }
        }
        if let Some(h) = &self.torrent_hash {
            if let Some(st) = torrent::engine().status(h) {
                lines.push(format!("Torrent: {} · {} peers", format_speed(st.download_rate), st.peers));
            }
        }
        let sync_line = if !self.core.prefs.auto_sub_sync() {
            "Auto-sync: off".into()
        } else if self.current_sub_ref.is_none() {
            "Auto-sync: embedded / no addon sub".into()
        } else if let Some(pub_st) = &self.tracker_pub {
            let p = pub_st.read();
            let held = self.analyzer.as_ref().is_some_and(|a| a.held());
            if p.locked {
                let parked = p.park_until_ms > self.time_pos_ms;
                let state = if parked {
                    format!("parked → {}", format_time(p.park_until_ms))
                } else if held {
                    "held".into()
                } else {
                    "active".into()
                };
                format!("Auto-sync: {} · {:.3}× · {state}", subsync::label(p.offset_ms), p.scale)
            } else if held {
                "Auto-sync: waiting for buffer".into()
            } else {
                format!("Auto-sync: {}", p.status)
            }
        } else {
            "Auto-sync: listening…".into()
        };
        lines.push(sync_line);

        if let Some(rss_mb) = process_rss_mb() {
            lines.push(format!("RAM (RSS): {rss_mb:.1} MB"));
        }

        let txt = lines.join("\n");
        if txt != self.stats_overlay_text {
            self.stats_overlay_text = txt;
            super::page::push_stats_overlay(self);
        }
    }

    /// Druga epizoda: isti izvor (bingeGroup) ako postoji, inače lista izvora za tu epizodu.
    fn play_episode(&mut self, nxt: Video, what: &str) {
        if self.next_loading {
            return;
        }
        self.next_loading = true;
        self.save_progress(-1);
        let mut nctx = self.ctx.clone();
        nctx.video_id = nxt.id.clone();
        nctx.label = Some(nxt.label());
        self.show_hint(&format!("{what}: {}", nxt.label()), 4_000, false);
        // preuzeta epizoda se pušta sa diska (radi i bez interneta)
        if let Some(local) = self.core.downloads.local_path(&nxt.id) {
            self.next_loading = false;
            self.ctx = nctx;
            let start = self.resume_position();
            self.prepare(playback::local_stream(&local), start, true);
            return;
        }
        self.buffering = true;
        self.changed();
        let group = self.stream.as_ref().and_then(|s| s.binge_group.clone());
        let session = self.open_job;
        let core = self.core.clone();
        let (t, vid) = (nctx.type_.clone(), nctx.video_id.clone());
        spawn(
            lumo_core::pool::bg(),
            move || {
                let group = group?;
                let deadline = Instant::now() + Duration::from_secs(20);
                let addons = lumo_core::addon::api::stream_addons(&core.store, &t, &vid);
                let rx = lumo_core::addon::api::streams(addons, &t, &vid);
                while let Ok(b) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    if let Some(s) = b.streams.into_iter().find(|s| s.binge_group.as_deref() == Some(group.as_str())) {
                        return Some(s);
                    }
                    if Instant::now() > deadline {
                        break;
                    }
                }
                None
            },
            move |picked: Option<Stream>| {
                with_player(|p| {
                    p.next_loading = false;
                    if !p.active || session != p.open_job {
                        return;
                    }
                    let playable = picked.and_then(|s| playback::resolve(&p.core, &s));
                    match playable {
                        None => {
                            p.save_progress(-1);
                            p.buffering = false;
                            p.changed();
                            let c = nctx.clone();
                            later(move || {
                                let a = app();
                                crate::ui::streams::open_replace(&a, c);
                            });
                        }
                        Some(s) => {
                            p.ctx = nctx;
                            let start = p.resume_position();
                            p.prepare(s, start, true);
                        }
                    }
                })
            },
        );
    }

    fn update_episode_buttons(&mut self) {
        self.has_next = self.next_video().is_some();
        self.has_episodes = self.meta.as_ref().is_some_and(|m| m.videos.len() > 1);
        self.changed();
    }

    fn load_meta(&mut self) {
        let c = self.ctx.clone();
        let session = self.open_job;
        let core = self.core.clone();
        spawn(
            lumo_core::pool::net(),
            move || core.meta_any(&c.type_, &c.meta_id, None).map(|m| (m, c)),
            move |r| {
                let Some((m, c)) = r else { return };
                with_player(|p| {
                    if session != p.open_job || !p.active || p.ctx.meta_id != c.meta_id {
                        return;
                    }
                    p.meta = Some(m);
                    p.update_episode_buttons();
                })
            },
        );
    }

    pub fn show_episodes(&mut self) {
        let m = self.meta.clone().or_else(|| self.core.cache_get(&format!("{}:{}", self.ctx.type_, self.ctx.meta_id)));
        let Some(m) = m else {
            self.show_hint(tr("Loading episode list…", "Učitavam listu epizoda…"), 2_500, true);
            self.load_meta();
            return;
        };
        if m.ordered_videos().is_empty() {
            self.show_hint(tr("No episode list", "Nema liste epizoda"), 2_500, true);
            return;
        }
        self.meta = Some(m.clone());
        super::page::open_episodes(self, &m);
    }

    pub fn pick_episode(&mut self, video_id: &str) {
        if video_id == self.ctx.video_id {
            return;
        }
        let Some(m) = self.meta.clone() else { return };
        if let Some(v) = m.videos.iter().find(|x| x.id == video_id).cloned() {
            self.play_episode(v, tr("Playing", "Pušta se"));
        }
    }

    // =============================================================================================
    // napredak

    fn save_tick(&mut self) {
        if !self.paused {
            self.save_progress(-1);
        }
    }

    fn save_progress(&mut self, force_pos: i64) {
        // u plejeru je još prethodni video (sledeća epizoda se priprema): ne upisuj pod pogrešnu epizodu
        if self.loaded_video_id.as_deref() != Some(self.ctx.video_id.as_str()) {
            return;
        }
        let dur = self.dur;
        let pos = if force_pos >= 0 { force_pos } else { self.time_pos_ms };
        if dur <= 0 || pos < 5_000 {
            return;
        }
        let c = &self.ctx;
        let opt = |s: &str| if s.is_empty() { None } else { Some(s.to_string()) };
        self.core.library.update(Entry {
            meta_id: c.meta_id.clone(),
            type_: if c.type_.is_empty() { "movie".into() } else { c.type_.clone() },
            name: c.name.clone(),
            poster: opt(&c.poster),
            video_id: c.video_id.clone(),
            label: c.label.clone().filter(|l| !l.is_empty()),
            pos,
            dur,
            ts: lumo_core::durable::now_ms(),
        });
        // odgledana epizoda: možda je to bila poslednja -> cela serija dobija ✓
        if is_finished(pos, dur) && c.type_ != "movie" {
            if let Some(m) = &self.meta {
                self.core.library.refresh_done(m, true);
            }
        }
    }

    // =============================================================================================
    // titlovi

    fn reset_subtitles(&mut self) {
        self.sub_job += 1;
        self.sub_list_job += 1;
        self.timers.sub.stop();
        self.current_sub = None;
        self.current_sub_ref = None;
        self.sub_offset = 0;
        self.last_cue_key = None;
        // novi video: govor i sinhronizacija prethodnog ne važe
        self.tap.clear();
        self.reset_auto_result();
        self.set_sub_lines(vec![]);
        self.ext_subs.clear();
        self.subs_loaded = false;
        self.tracks_known = false;
        self.auto_pick_done = false;
        self.tracks.clear();
    }

    fn set_sub_lines(&mut self, lines: Vec<subtitles::Line>) {
        if lines != self.sub_lines {
            self.sub_lines = lines;
            self.sub_changed();
        }
    }

    fn load_subtitle_list(&mut self) {
        let s = self.stream.clone();
        self.ext_subs = s.as_ref().map(|s| s.subtitles.clone()).unwrap_or_default();
        let c = self.ctx.clone();
        // svoj brojač: izbor titla (ili "Isključeni") pre nego što lista stigne ne sme da je odbaci
        let job = self.sub_list_job;
        let mut extra = s.as_ref().map(|s| s.subtitle_extra()).unwrap_or_default();
        if extra.is_empty() {
            if self.torrent_size > 0 {
                extra.push(("videoSize".into(), self.torrent_size.to_string()));
            }
            if let Some(n) = &self.torrent_name {
                extra.push(("filename".into(), n.clone()));
            }
        }
        let core = self.core.clone();
        spawn(
            lumo_core::pool::net(),
            move || lumo_core::addon::api::subtitles(&core.store, &c.type_, &c.video_id, &extra),
            move |from_addons| {
                with_player(|p| {
                    if job != p.sub_list_job {
                        return;
                    }
                    let mut seen: std::collections::HashSet<String> = p.ext_subs.iter().map(|r| r.url.clone()).collect();
                    for r in from_addons {
                        if seen.insert(r.url.clone()) {
                            p.ext_subs.push(r);
                        }
                    }
                    let prio: Vec<String> = p.core.prefs.sub_lang_list().iter().map(|x| lang::norm(Some(x))).collect();
                    p.ext_subs.sort_by_key(|r| prio.iter().position(|x| *x == lang::norm(Some(&r.lang))).unwrap_or(usize::MAX));
                    p.subs_loaded = true;
                    p.maybe_auto_pick();
                })
            },
        );
    }

    fn sub_tracks(&self) -> Vec<Value> {
        self.tracks.iter().filter(|t| t.get("type").and_then(|v| v.as_str()) == Some("sub")).cloned().collect()
    }

    /// Ako nema ugrađenog titla na željenom jeziku, uključi prvi spoljni po prioritetu.
    fn maybe_auto_pick(&mut self) {
        if self.auto_pick_done || !self.subs_loaded || !self.tracks_known {
            return;
        }
        self.auto_pick_done = true;
        if !self.core.prefs.auto_subs() {
            return;
        }
        if self.sub_tracks().iter().any(|t| t.get("selected").and_then(|v| v.as_bool()).unwrap_or(false)) {
            return;
        }
        for l in self.core.prefs.sub_lang_list().iter().map(|x| lang::norm(Some(x))) {
            if let Some(r) = self.ext_subs.iter().find(|r| lang::norm(Some(&r.lang)) == l).cloned() {
                self.select_external(r, true);
                return;
            }
        }
    }

    fn select_external(&mut self, r: SubtitleRef, announce: bool) {
        if let Some(m) = self.m() {
            let _ = m.set_str("sid", "no");
        }
        self.current_sub_ref = Some(r.clone());
        self.current_sub = None;
        self.set_sub_lines(vec![]);
        self.sub_job += 1;
        let job = self.sub_job;
        let url = r.url.clone();
        spawn(
            lumo_core::pool::net(),
            move || lumo_core::http::get_bytes(&url, 20_000, 8 << 20, &[], true).map(|d| subtitles::parse(&d)),
            move |res| {
                with_player(|p| {
                    if job != p.sub_job || p.current_sub_ref.as_ref().map(|x| &x.id) != Some(&r.id) {
                        return;
                    }
                    match res {
                        Ok(track) if !track.is_empty() => {
                            p.current_sub = Some(Arc::new(track));
                            p.last_cue_key = None;
                            // drugi titl ima svoja vremena: sinhronizacija kreće od nule (snimljen govor ostaje)
                            p.reset_auto_result();
                            if p.core.prefs.auto_sub_sync() {
                                p.start_auto_sync();
                            }
                            if announce {
                                let auto = if p.core.prefs.auto_sub_sync() {
                                    tr("  ·  auto-sync listening to speech…", "  ·  auto-sinhronizacija sluša govor…")
                                } else {
                                    ""
                                };
                                let t = format!("{}: {} · {}{auto}", tr("Subtitles", "Titl"), lang::display(Some(&r.lang)), r.origin);
                                p.show_hint(&t, if auto.is_empty() { 2_500 } else { 4_000 }, false);
                            }
                            if !p.paused {
                                timer_repeat(&p.timers.sub, 100, |p| p.sub_tick());
                            }
                            p.sub_tick();
                            p.sync_live();
                        }
                        _ => {
                            p.current_sub_ref = None;
                            p.show_hint(tr("Unable to load subtitles — choose another", "Titl nije moguće učitati — izaberi drugi"), 2_500, true);
                        }
                    }
                })
            },
        );
    }

    fn select_embedded(&mut self, track_id: i64) {
        self.clear_external();
        if let Some(m) = self.m() {
            let _ = m.set_int("sid", track_id);
        }
    }

    fn disable_subs(&mut self) {
        self.clear_external();
        if let Some(m) = self.m() {
            let _ = m.set_str("sid", "no");
        }
    }

    fn clear_external(&mut self) {
        self.sub_job += 1;
        self.current_sub = None;
        self.current_sub_ref = None;
        self.timers.sub.stop();
        self.set_sub_lines(vec![]);
        self.sync_live();
    }

    fn sub_tick(&mut self) {
        let Some(track) = self.current_sub.clone() else {
            self.timers.sub.stop();
            return;
        };
        // ručni pomak + automatski (pomak dela epizode u kom smo i razlika u brzini 23,976/25 fps);
        // na granici dva dela svaki natpis se prikazuje jednom
        let now = self.time_pos_ms;
        let mut active: Option<Vec<usize>> = None;
        if self.core.prefs.auto_sub_sync() && self.tracker_for == Some(Arc::as_ptr(&track) as usize) {
            if let (Some(pubs), Some((st, en))) = (&self.tracker_pub, &self.tracker_cues) {
                let p = pubs.read();
                active = synctracker::active_at(&p.segs, st, en, now, self.sub_offset);
            }
        }
        let active = active.unwrap_or_else(|| track.active((now - self.sub_offset) as f64));
        if self.last_cue_key.as_ref() != Some(&active) {
            let lines = if active.is_empty() { vec![] } else { track.lines(&active) };
            self.last_cue_key = Some(active);
            self.set_sub_lines(lines);
        }
    }

    fn wanted_langs(&self) -> std::collections::HashSet<String> {
        self.core.prefs.sub_lang_list().iter().map(|x| lang::norm(Some(x))).collect()
    }

    /// Meni titlova: samo jezici iz podešavanja; ostali u "Ostali jezici".
    pub fn show_subtitle_menu(&mut self) {
        let wanted = self.wanted_langs();
        let is_wanted = |code: Option<&str>| wanted.is_empty() || wanted.contains(&lang::norm(code));
        let mut options: Vec<(String, Action)> = vec![];
        let mut others: Vec<(String, Action)> = vec![];
        let subs = self.sub_tracks();
        let embedded_on = subs.iter().any(|t| t.get("selected").and_then(|v| v.as_bool()).unwrap_or(false));
        options.push((
            format!("{}{}", if self.current_sub_ref.is_none() && !embedded_on { "✓ " } else { "" }, tr("Off", "Isključeni")),
            Box::new(|| with_player(|p| p.disable_subs())),
        ));
        let style_summary = self.core.prefs.sub_style().summary();
        options.push((
            format!("Aa  {} · {style_summary} ›", tr("Subtitle appearance", "Izgled titlova")),
            Box::new(|| with_player(|p| super::page::open_sub_style(p))),
        ));
        options.push((
            format!("{} · {}", tr("Auto-sync", "Auto-sinhronizacija"), self.auto_sync_label()),
            Box::new(|| with_player(|p| p.toggle_auto_sync())),
        ));
        if self.current_sub_ref.is_some() {
            options.push((
                format!("⏱ {} ({})", tr("Sync", "Sinhronizacija"), self.offset_label()),
                Box::new(|| later(open_sync_dialog)),
            ));
        }
        for (i, t) in subs.iter().enumerate() {
            let mut parts: Vec<String> = vec![];
            if let Some(x) = t.get("title").and_then(|v| v.as_str()).filter(|x| !x.is_empty()) {
                parts.push(x.to_string());
            }
            let tl = t.get("lang").and_then(|v| v.as_str());
            if let Some(l) = tl.filter(|x| !x.is_empty()) {
                let d = lang::display(Some(l));
                if !parts.contains(&d) {
                    parts.push(d);
                }
            }
            let label = if parts.is_empty() { format!("{} {}", tr("Subtitle", "Titl"), i + 1) } else { parts.join(" · ") };
            let tid = t.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            let sel = t.get("selected").and_then(|v| v.as_bool()).unwrap_or(false);
            let item: (String, Action) = (
                format!("{}{} · {label}", if sel { "✓ " } else { "" }, tr("Embedded", "Ugrađeni")),
                Box::new(move || with_player(|p| p.select_embedded(tid))),
            );
            let unknown = lang::norm(tl) == "und";
            if unknown || is_wanted(tl) || sel {
                options.push(item);
            } else {
                others.push(item);
            }
        }
        if !self.subs_loaded {
            options.push((
                tr("… loading addon subtitles", "… učitavam titlove sa addona").into(),
                Box::new(|| later(|| with_player(|p| p.show_subtitle_menu()))),
            ));
        }
        let mut counters: std::collections::HashMap<String, usize> = Default::default();
        for r in &self.ext_subs {
            let name = lang::display(Some(&r.lang));
            let c = counters.entry(name.clone()).or_insert(0);
            *c += 1;
            let cur = self.current_sub_ref.as_ref().is_some_and(|x| x.id == r.id && x.url == r.url);
            let r2 = r.clone();
            let item: (String, Action) = (
                format!("{}{name} #{} · {}", if cur { "✓ " } else { "" }, c, r.origin),
                Box::new(move || with_player(|p| p.select_external(r2, true))),
            );
            if is_wanted(Some(&r.lang)) || cur {
                options.push(item);
            } else {
                others.push(item);
            }
        }
        if !others.is_empty() {
            let n = others.len();
            options.push((
                format!("{} ({n}) ›", tr("Other languages", "Ostali jezici")),
                Box::new(move || later(move || dialogs::menu(tr("Other languages", "Ostali jezici"), others))),
            ));
        }
        later(move || dialogs::menu(tr("Subtitles", "Titlovi"), options));
    }

    pub fn offset_label(&self) -> String {
        let sign = if self.sub_offset > 0 {
            "+"
        } else if self.sub_offset < 0 {
            "−"
        } else {
            ""
        };
        let s = format!("{sign}{:.1} s", self.sub_offset.abs() as f64 / 1000.0);
        if is_sr() { s.replace('.', ",") } else { s }
    }

    pub fn sync_text(&self) -> String {
        if is_sr() {
            format!("Pomeraj: {}\n\nTitl kasni za govorom → „Ranije“.\nTitl žuri ispred govora → „Kasnije“.", self.offset_label())
        } else {
            format!("Offset: {}\n\nSubtitles lag behind speech → \"Earlier\".\nSubtitles appear ahead of speech → \"Later\".", self.offset_label())
        }
    }

    pub fn shift_subs(&mut self, delta: i64) {
        self.sub_offset += delta;
        self.last_cue_key = None;
        self.sub_tick();
    }

    pub fn reset_sub_offset(&mut self) {
        self.sub_offset = 0;
        self.last_cue_key = None;
        self.sub_tick();
    }

    // =============================================================================================
    // audio

    pub fn show_audio_menu(&mut self) {
        let eq_on = self.core.prefs.auto_sound_eq();
        let stats_on = self.stats_overlay_open;
        let mut options: Vec<(String, Action)> = vec![
            (
                format!(
                    "{} · {}",
                    tr("Auto sound equalizer", "Automatski ekvilajzer"),
                    if eq_on { tr("On", "Uključen") } else { tr("Off", "Isključen") }
                ),
                Box::new(|| with_player(|p| p.toggle_audio_eq())),
            ),
            (
                format!(
                    "{} · {}",
                    tr("Playback stats", "Statistika plejera"),
                    if stats_on { tr("On", "Uključena") } else { tr("Off", "Isključena") }
                ),
                Box::new(|| with_player(|p| p.toggle_stats_overlay())),
            ),
        ];
        let tracks: Vec<Value> = self.tracks.iter().filter(|t| t.get("type").and_then(|v| v.as_str()) == Some("audio")).cloned().collect();
        for t in tracks {
            let tid = t.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            let sel = t.get("selected").and_then(|v| v.as_bool()).unwrap_or(false);
            options.push((
                format!("{}{}", if sel { "✓ " } else { "" }, describe_audio(&t)),
                Box::new(move || {
                    with_player(|p| {
                        if let Some(m) = p.m() {
                            let _ = m.set_int("aid", tid);
                        }
                    })
                }) as Action,
            ));
        }
        later(move || dialogs::menu("Audio", options));
    }

    fn audio_track_changed(&mut self) {
        let idx = self.current_aid();
        self.live.sync_park_until_ms.store(0, Ordering::Relaxed);
        if let Some(tr) = &self.tracker {
            tr.lock().on_seek();
        }
        if let Some(a) = &self.analyzer {
            if idx != a.stream() {
                a.set_stream(idx, self.time_pos_ms);
            }
        }
    }

    fn current_aid(&self) -> Option<i64> {
        self.tracks
            .iter()
            .find(|t| t.get("type").and_then(|v| v.as_str()) == Some("audio") && t.get("selected").and_then(|v| v.as_bool()).unwrap_or(false))
            .and_then(|t| t.get("id").and_then(|v| v.as_i64()))
    }

    // =============================================================================================
    // automatska sinhronizacija titla

    pub fn auto_sync_label(&self) -> String {
        if !self.core.prefs.auto_sub_sync() {
            return tr("off", "isključena").into();
        }
        if self.current_sub_ref.is_none() {
            return tr("on (works with addon subtitles)", "uključena (radi za titlove sa addona)").into();
        }
        if !self.auto_status.is_empty() {
            return format!("{} · {}", tr("on", "uključena"), self.auto_status);
        }
        if let Some(tr_) = &self.tracker {
            let tr_ = tr_.lock();
            if tr_.locked {
                let shift = tr_.seg_at(self.time_pos_ms).map(|s| shift_at(s.offset_ms, s.scale, self.time_pos_ms)).unwrap_or(0);
                let mut s = format!("{} · {}", tr("on", "uključena"), subsync::label(shift));
                if tr_.scale != 1.0 {
                    s.push_str(&format!(" · {} {}", tr("speed", "brzina"), fps_label(tr_.scale)));
                }
                let n = tr_.segment_count();
                if n > 1 {
                    if is_sr() {
                        s.push_str(&format!(" · {n} dela epizode"));
                    } else {
                        s.push_str(&format!(" · {n} segments"));
                    }
                }
                return s;
            }
            if !tr_.status.is_empty() {
                return format!("{} · {}", tr("on", "uključena"), tr_.status);
            }
        }
        tr("on · listening to speech…", "uključena · slušam govor…").into()
    }

    fn heard_frames(&self) -> i64 {
        self.tap.timeline.count(0, (self.time_pos_ms / 20).max(0)) as i64
    }

    fn toggle_auto_sync(&mut self) {
        let on = !self.core.prefs.auto_sub_sync();
        self.core.prefs.set_auto_sub_sync(on);
        if on {
            self.live.sync_park_until_ms.store(0, Ordering::Relaxed);
            self.tap.enabled.store(true, Ordering::SeqCst);
            self.start_auto_sync();
            // analiza je možda već daleko ispred (radila je zbog uvoda): kreće odavde
            if let Some(a) = &self.analyzer {
                if a.alive() {
                    a.jump(self.time_pos_ms);
                }
            }
            self.show_hint(
                tr(
                    "Auto-sync enabled — subtitles will align within a few seconds and stay synced throughout",
                    "Auto-sinhronizacija uključena — titl se poravna za nekoliko sekundi, pa se prati kroz celu epizodu",
                ),
                5_000,
                false,
            );
        } else {
            self.stop_auto_sync(true);
        }
        self.sync_live();
        self.update_analysis(None);
    }

    fn stop_auto_sync(&mut self, restore: bool) {
        self.tap.enabled.store(false, Ordering::SeqCst);
        self.timers.auto.stop();
        self.tap.timeline.clear();
        let was_applied = self.tracker.as_ref().is_some_and(|t| t.lock().locked);
        self.reset_auto_result();
        if restore && was_applied {
            self.sub_offset = 0;
            self.show_hint(tr("Subtitles restored to original timing", "Titl vraćen na originalno vreme"), 2_500, false);
        }
    }

    fn reset_auto_result(&mut self) {
        self.tracker = None;
        self.tracker_pub = None;
        self.tracker_for = None;
        self.tracker_cues = None;
        self.auto_last_filled = None;
        self.auto_status.clear();
        self.auto_notice_shown = false;
        self.last_cue_key = None;
        self.sync_key = None;
        self.sync_saved = None;
        self.sync_save_at = Instant::now();
        self.lock_hint_pending = false;
    }

    fn start_auto_sync(&mut self) {
        if !self.core.prefs.auto_sub_sync() {
            return;
        }
        self.tap.enabled.store(true, Ordering::SeqCst);
        if self.auto_started_at.is_none() {
            self.auto_started_at = Some(Instant::now());
        }
        timer_repeat(&self.timers.auto, AUTO_TICK_MS, |p| p.auto_tick());
        self.sync_live();
        self.update_analysis(None);
    }

    fn auto_tick(&mut self) {
        // ako se posle 6 min govora titl i dalje nije zaključao (verovatno pogrešan titl): ređe
        let idle = self.tracker.as_ref().is_some_and(|t| !t.lock().locked) && self.heard_frames() > 360 * 50;
        let want = if idle { 5 * AUTO_TICK_MS } else { AUTO_TICK_MS };
        if self.timers.auto.interval() != Duration::from_millis(want) {
            timer_repeat(&self.timers.auto, want, |p| p.auto_tick());
        }
        self.run_auto_sync();
    }

    /// Dokle je zvuk analiziran (vreme medija); merač upisuje okvire u delovima od ~0,7 s.
    fn heard_ms(&self) -> i64 {
        (self.tap.last_media_ms.load(Ordering::Relaxed) - 1_000).max(0)
    }

    fn sync_store_key(&self) -> Option<String> {
        let r = self.current_sub_ref.as_ref()?;
        let vid = if !self.ctx.video_id.is_empty() { &self.ctx.video_id } else { &self.ctx.meta_id };
        if vid.is_empty() {
            return None;
        }
        Some(syncstore::key(vid, self.stream.as_ref()?, &r.id))
    }

    /// Jedna provera SyncTracker-a (na pozadinskoj niti; rezultat se primenjuje ovde).
    fn run_auto_sync(&mut self) {
        if self.auto_busy {
            return;
        }
        let Some(track) = self.current_sub.clone() else { return };
        if self.current_sub_ref.is_none() || !self.core.prefs.auto_sub_sync() {
            return;
        }
        let tl = self.tap.timeline.clone();
        let pos_ms = self.time_pos_ms;
        let filled = tl.filled();
        if filled == 0 && !self.paused && self.auto_started_at.is_some_and(|t| t.elapsed() > Duration::from_secs(60)) {
            let unavailable = match &self.analyzer {
                None => true,
                Some(a) => a.failed() || (a.error().is_some() && a.position_ms() < 0),
            };
            if unavailable {
                self.auto_status = tr("audio unavailable for analysis", "zvuk nije dostupan za analizu").into();
                return;
            }
        }
        self.auto_status.clear();
        if self.analyzer.as_ref().is_some_and(|a| a.held()) && filled == 0 {
            self.auto_status = tr("waiting for video to load", "čeka da se video učita").into();
        }
        let heard_ms = self.heard_ms();
        if Some((pos_ms, heard_ms)) == self.auto_last_filled {
            return;
        }
        // Dok je analiza zvuka parkirana i nije stigao nov zvuk, ne budi pozadinsku nit svake sekunde
        // (sub_tick već čita `tracker_pub.segs` direktno).
        if self.auto_last_filled.is_some_and(|(_, prev_h)| prev_h == heard_ms) {
            if let Some(pub_st) = &self.tracker_pub {
                let p = pub_st.read();
                if p.locked && !p.backlog && p.park_until_ms > 0 && pos_ms < p.park_until_ms {
                    return;
                }
            }
        }
        self.auto_last_filled = Some((pos_ms, heard_ms));
        let total = self.heard_frames();
        let key = Arc::as_ptr(&track) as usize;
        if self.tracker.is_none() || self.tracker_for != Some(key) {
            let (sp_starts, sp_ends) = track.speech_cues();
            let mut tracker = SyncTracker::new_with_speech(track.cue_starts().to_vec(), track.cue_ends().to_vec(), sp_starts, sp_ends);
            tracker.set_duration_ms(self.dur);
            tracker.set_intro_range(self.intro_range);
            self.tracker_pub = Some(tracker.shared());
            self.tracker_cues = Some((tracker.starts(), tracker.ends()));
            // isti video + isti titl kao ranije: mapa od prošli put -> titl je odmah na mestu
            self.sync_key = self.sync_store_key();
            self.sync_saved = self.sync_key.as_deref().and_then(syncstore::get);
            self.sync_save_at = Instant::now() + SYNC_SAVE_EVERY;
            let restored = self.sync_saved.is_some() && tracker.restore(self.sync_saved.as_deref());
            if restored {
                self.last_cue_key = None;
                let shift = tracker.seg_at(pos_ms).map(|s| shift_at(s.offset_ms, s.scale, pos_ms)).unwrap_or(0);
                self.show_hint(
                    &format!("{}: {}", tr("Subtitles synced from previous session", "Titl usklađen kao prošli put"), subsync::label(shift)),
                    3_000,
                    false,
                );
            }
            self.tracker = Some(Arc::new(Mutex::new(tracker)));
            self.tracker_for = Some(key);
        }
        let Some(tracker) = self.tracker.clone() else { return };
        self.auto_busy = true;
        let tr2 = tracker.clone();
        spawn(
            lumo_core::pool::bg(),
            move || tr2.lock().update(&tl, pos_ms, heard_ms),
            move |ev| {
                with_player(|p| {
                    p.auto_busy = false;
                    let same = p.tracker.as_ref().is_some_and(|t| Arc::ptr_eq(t, &tracker));
                    if !same || p.current_sub.as_ref().map(|t| Arc::as_ptr(t) as usize) != Some(key) || !p.core.prefs.auto_sub_sync() {
                        return;
                    }
                    p.save_sync_map(&tracker);
                    p.sync_live();
                    let (backlog, locked, confident, scale, seg) = {
                        let t = tracker.lock();
                        (t.backlog, t.locked, t.confident, t.scale, t.seg_at(pos_ms))
                    };
                    if backlog {
                        // još odslušanog zvuka čeka obradu
                        later(|| with_player(|p| p.run_auto_sync()));
                    }
                    let shift = seg.map(|s| shift_at(s.offset_ms, s.scale, pos_ms)).unwrap_or(0);
                    match ev {
                        Some(SyncEvent::Locked) => {
                            p.last_cue_key = None;
                            p.lock_hint_pending = true;
                        }
                        Some(SyncEvent::Switched) => {
                            p.last_cue_key = None;
                            if confident {
                                p.show_hint(&format!("{}: {}", tr("Subtitles re-synced", "Titl ponovo usklađen"), subsync::label(shift)), 2_500, false);
                            }
                        }
                        None => {
                            if !locked && !p.auto_notice_shown && total >= 240 * 50 {
                                p.auto_notice_shown = true;
                                p.show_hint(
                                    tr(
                                        "Auto-sync is not confident yet — keeping subtitles as loaded",
                                        "Auto-sinhronizacija još nije sigurna — titl ostaje kako je učitan",
                                    ),
                                    5_000,
                                    false,
                                );
                            }
                        }
                    }
                    if p.lock_hint_pending && locked && confident {
                        // poruka tek kad je pomak pouzdan (titl se svejedno pomera odmah)
                        p.lock_hint_pending = false;
                        let mut what = subsync::label(shift);
                        if scale != 1.0 {
                            what.push_str(&format!(" · {} {}", tr("speed", "brzina"), fps_label(scale)));
                        }
                        if shift.abs() < 150 && scale == 1.0 {
                            p.show_hint(tr("Subtitles are already in sync ✓", "Titl je već usklađen sa govorom ✓"), 4_000, false);
                        } else {
                            p.show_hint(&format!("{}: {what}", tr("Subtitles synced", "Titl sinhronizovan")), 4_000, false);
                        }
                    }
                })
            },
        );
    }

    /// Povremeno pamti mapu sinhronizacije.
    fn save_sync_map(&mut self, tr: &Arc<Mutex<SyncTracker>>) {
        let Some(k) = self.sync_key.clone() else { return };
        if Instant::now() < self.sync_save_at {
            return;
        }
        self.sync_save_at = Instant::now() + SYNC_SAVE_EVERY;
        let Some(state) = tr.lock().export_state() else { return };
        if self.sync_saved.as_deref() == Some(state.as_str()) {
            return;
        }
        self.sync_saved = Some(state.clone());
        lumo_core::pool::bg().execute(move || syncstore::put(&k, &state));
    }

    // =============================================================================================
    // uvod (špica)

    fn start_intro(&mut self) {
        let vid = self.ctx.video_id.clone();
        if self.intro_for.as_deref() == Some(vid.as_str()) && self.intro_session.is_some() {
            return;
        }
        let same_episode = self.intro_for.as_deref() == Some(vid.as_str());
        self.stop_intro();
        self.intro_for = Some(vid.clone());
        if !same_episode {
            self.intro_audio = None;
            self.intro_db = None;
            self.intro_stored = None;
            self.intro_auto_done = false;
            self.intro_skipped = false;
        }
        self.intro_cached_db = None;
        self.intro_db_asked = false;
        self.intro_ready = false;
        self.recompute_intro();
        if self.core.prefs.intro_mode() == INTRO_OFF || self.ctx.type_ == "movie" || vid == self.ctx.meta_id {
            return;
        }
        let (v1, v2) = (vid.clone(), vid.clone());
        let on_audio: intro_service::OnAudio = Box::new(move |r| {
            let v = v1.clone();
            on_ui(move || with_player(|p| p.intro_audio_found(&v, r)));
        });
        let on_ready: intro_service::OnReady = Box::new(move |stored, db| {
            let v = v2.clone();
            on_ui(move || with_player(|p| p.intro_ready_cb(&v, stored, db)));
        });
        let session = IntroSession::new(&self.ctx.meta_id, &vid, on_audio, on_ready);
        *self.tap.intro.lock() = Some(session.clone());
        self.intro_session = Some(session.clone());
        session.start();
        timer_repeat(&self.timers.intro, 400, |p| p.check_intro());
        self.sync_live();
        self.update_analysis(None);
    }

    fn intro_audio_found(&mut self, vid: &str, r: Option<(i64, i64)>) {
        if self.intro_for.as_deref() == Some(vid) {
            self.intro_audio = r;
            self.recompute_intro();
        }
    }

    fn intro_ready_cb(&mut self, vid: &str, stored: Option<SeriesResult>, db: Option<Db>) {
        if self.intro_for.as_deref() == Some(vid) {
            self.intro_stored = stored;
            self.intro_cached_db = db;
            self.intro_ready = true;
            self.maybe_ask_intro_db();
            self.recompute_intro();
        }
    }

    fn stop_intro(&mut self) {
        *self.tap.intro.lock() = None;
        self.intro_db_job += 1;
        self.timers.intro.stop();
        if let Some(s) = self.intro_session.take() {
            s.close();
        }
        self.set_skip_visible(false);
        self.sync_live();
    }

    fn reset_intro(&mut self) {
        self.stop_intro();
        self.intro_for = None;
        self.intro_audio = None;
        self.intro_db = None;
        self.intro_stored = None;
        self.intro_cached_db = None;
        self.intro_range = None;
        self.intro_auto_done = false;
        self.intro_skipped = false;
        self.set_mark(-1.0, -1.0);
    }

    fn intro_on_ready(&mut self) {
        if let Some(s) = &self.intro_session {
            if self.dur > 0 {
                s.duration_ms.store(self.dur, Ordering::SeqCst);
            }
        }
        self.maybe_ask_intro_db();
        self.recompute_intro();
    }

    /// Online baze (TheIntroDB, IntroDB): jednom po epizodi, kad je trajanje poznato.
    fn maybe_ask_intro_db(&mut self) {
        let Some(session) = self.intro_session.clone() else { return };
        let dur = self.dur;
        if !self.intro_ready || self.intro_db_asked || dur <= 0 {
            return;
        }
        if intro_service::episode_of(&self.ctx.video_id).is_none() {
            return;
        }
        self.intro_db_asked = true;
        if let Some(cached) = self.intro_cached_db {
            if intro_service::db_fresh(&cached, lumo_core::durable::now_ms()) {
                self.apply_intro_db(&session, &cached);
                return;
            }
        }
        self.intro_db_job += 1;
        let job = self.intro_db_job;
        let vid = self.ctx.video_id.clone();
        spawn(
            lumo_core::pool::net(),
            move || intro_service::db_lookup(&vid, dur),
            move |db| {
                let Some(db) = db else { return };
                *session.db_fetched.lock() = Some(db);
                with_player(|p| {
                    if job == p.intro_db_job && p.intro_session.as_ref().is_some_and(|s| Arc::ptr_eq(s, &session)) {
                        p.apply_intro_db(&session, &db);
                    }
                })
            },
        );
    }

    fn apply_intro_db(&mut self, session: &Arc<IntroSession>, db: &Db) {
        let r = intro_service::db_range(db);
        *session.db_range.lock() = r;
        self.intro_db = r;
        self.recompute_intro();
    }

    /// Izmeren iz zvuka ove epizode > ranije sačuvan (isto trajanje) > online baza.
    fn recompute_intro(&mut self) {
        let dur = self.dur;
        let stored = self.intro_stored.and_then(|st| {
            let sd = st.dur_ms;
            if sd <= 0 || dur <= 0 || (sd - dur).abs() < 2_000 {
                Some((st.start_ms, st.end_ms))
            } else {
                None
            }
        });
        let r = self.intro_audio.or(stored).or(self.intro_db);
        self.intro_range = r.filter(|r| r.1 > r.0);
        if let Some(s) = &self.intro_session {
            s.set_known_intro(self.intro_range.is_some());
        }
        if let Some(tr) = &self.tracker {
            if tr.lock().set_intro_range(self.intro_range) {
                self.last_cue_key = None;
                self.auto_last_filled = None;
                self.lock_hint_pending = false;
                later(|| with_player(|p| p.run_auto_sync()));
            }
        }
        match self.intro_range {
            Some(ir) if dur > 0 => self.set_mark(ir.0 as f32 / dur as f32, ir.1 as f32 / dur as f32),
            _ => self.set_mark(-1.0, -1.0),
        }
        self.check_intro();
        if self.intro_range.is_some() {
            self.update_analysis(None);
        }
    }

    fn set_mark(&mut self, a: f32, b: f32) {
        if a != self.intro_a || b != self.intro_b {
            self.intro_a = a;
            self.intro_b = b;
            self.intro_changed();
        }
    }

    /// Dugme dok traje uvod; u automatskom režimu jedan skok po epizodi.
    pub fn check_intro(&mut self) {
        let mode = self.core.prefs.intro_mode();
        let Some(r) = self.intro_range.filter(|_| self.active && mode != INTRO_OFF && self.pending_seek < 0 && !self.episodes_open && !self.sub_style_open && self.seekable) else {
            self.set_skip_visible(false);
            return;
        };
        let pos = self.time_pos_ms;
        if self.intro_skipped && (pos < r.0 - 500 || pos > r.1) {
            self.intro_skipped = false;
        }
        let inside = !self.intro_skipped && r.0 - 500 <= pos && pos < r.1 - 1_500;
        if inside && mode == INTRO_AUTO && !self.intro_auto_done && !self.paused && self.restarted {
            self.intro_auto_done = true;
            self.skip_intro();
            self.show_hint(tr("Intro skipped", "Uvod preskočen"), 2_000, true);
            return;
        }
        self.set_skip_visible(inside);
    }

    pub fn skip_intro(&mut self) {
        let Some(r) = self.intro_range else { return };
        let Some(m) = self.mpv.clone() else { return };
        if !self.seekable {
            return;
        }
        // tačno na kraj uvoda (ne preskače se deo epizode)
        let _ = m.command(&["seek", &format!("{:.3}", r.1 as f64 / 1000.0), "absolute+exact"]);
        self.time_pos_ms = r.1;
        self.pos = r.1;
        self.analysis_seeked(r.1);
        self.last_cue_key = None;
        if self.current_sub.is_some() {
            self.sub_tick();
        }
        self.intro_auto_done = true;
        self.intro_skipped = true;
        self.set_skip_visible(false);
        self.position_changed();
    }

    fn set_skip_visible(&mut self, v: bool) {
        if v != self.skip_visible {
            self.skip_visible = v;
            if !v && self.focus == Focus::Skip {
                self.focus = Focus::Seek;
            }
            self.intro_changed();
        }
    }

    pub fn set_episodes_open(&mut self, v: bool) {
        self.episodes_open = v;
        self.check_intro();
    }

    // =============================================================================================
    // analiza zvuka (druga mpv instanca)

    fn analysis_needed(&self) -> bool {
        let Some(s) = &self.stream else { return false };
        if !self.active || s.url.is_none() || self.external_mode {
            return false;
        }
        let intro = self.intro_session.as_ref().is_some_and(|s| !s.closed() && s.needs_audio(None));
        // sinhronizacija sluša govor samo dok je uključen titl sa addona
        let sync = self.core.prefs.auto_sub_sync() && self.current_sub.is_some();
        intro || sync
    }

    fn analysis_url(&self) -> (String, Vec<(String, String)>) {
        let s = self.stream.as_ref().unwrap();
        let mut url = s.url.clone().unwrap_or_default();
        if self.torrent_hash.is_some() && Self::is_local_torrent(&url) {
            // čitač za analizu ne pomera prozor torrenta
            url.push_str(if url.contains('?') { "&peek=1" } else { "?peek=1" });
        }
        (url, s.headers.clone())
    }

    fn restart_analysis(&mut self, start_ms: i64) {
        self.stop_analysis();
        self.update_analysis(Some(start_ms));
    }

    fn update_analysis(&mut self, start_ms: Option<i64>) {
        self.sync_live();
        let need = self.analysis_needed();
        if !need {
            if self.analyzer.is_some() {
                self.stop_analysis();
            }
            return;
        }
        if let Some(a) = &self.analyzer {
            if a.alive() || a.failed() {
                return;
            }
        }
        let (url, headers) = self.analysis_url();
        let start = start_ms.unwrap_or(self.time_pos_ms);
        let live = self.live.clone();
        let live2 = self.live.clone();
        let live3 = self.live.clone();
        let play_pos: Box<dyn Fn() -> i64 + Send + Sync> = Box::new(move || {
            if live.restarted.load(Ordering::Relaxed) {
                live.time_pos_ms.load(Ordering::Relaxed)
            } else {
                start
            }
        });
        // uvod: samo dok sesija sluša; sinhronizacija: dok je uključena i prikazan je titl sa addona
        // (parkira se kad SyncTracker potvrdi stabilno sidro i već ima dovoljno analiziranog zvuka unapred)
        let wanted: Box<dyn Fn(i64) -> bool + Send + Sync> = Box::new(move |ms| {
            if live2.sync_wanted.load(Ordering::Relaxed) {
                let park_until = live2.sync_park_until_ms.load(Ordering::Relaxed);
                let play_now = live2.time_pos_ms.load(Ordering::Relaxed);
                if park_until <= 0 || play_now >= park_until {
                    return true;
                }
            }
            let s = live2.intro.lock().clone();
            s.is_some_and(|s| !s.closed() && s.needs_audio(Some(ms)))
        });
        let is_remote_http = url.starts_with("http") && !url.contains("peek=1");
        let low_ram = lumo_core::prefs::is_low_ram_android();
        let min_cache_ms = if low_ram { 2_500 } else { ANALYSIS_MIN_CACHE_MS };
        let use_hold = is_remote_http || cfg!(target_os = "android");
        let hold: Option<Box<dyn Fn() -> bool + Send + Sync>> = if use_hold {
            Some(Box::new(move || {
                // Reprodukcija ima prednost: na Androidu sačekaj da video krene i stabilizuje se (~3 s)
                // pre nego što druga mpv instanca krene da dekodira zvuk, da ne optereti CPU/RAM na startu.
                let l = &live3;
                if !l.active.load(Ordering::SeqCst) {
                    return false;
                }
                if l.buffering.load(Ordering::Relaxed) {
                    return true;
                }
                if cfg!(target_os = "android") && (!l.restarted.load(Ordering::Relaxed) || l.time_pos_ms.load(Ordering::Relaxed) < 3_000) {
                    return true;
                }
                if !is_remote_http {
                    return false;
                }
                if l.paused.load(Ordering::Relaxed) {
                    return false;
                }
                let (b, d, t) = (l.buffered.load(Ordering::Relaxed), l.dur.load(Ordering::Relaxed), l.time_pos_ms.load(Ordering::Relaxed));
                if b <= 0 || (d > 0 && b >= d - 2_000) {
                    return false;
                }
                // Ako je demuxer bafer već pun (cache_idle = true), glavni plejer ne vuče mrežu —
                // ne blokiraj analizu ni na 32-bitnom uređaju sa malim baferom (12 MiB) i velikim bitrate-om.
                if l.cache_idle.load(Ordering::Relaxed) && b - t >= 1_000 {
                    return false;
                }
                b - t < min_cache_ms
            }))
        } else {
            None
        };
        self.analyzer = Some(AudioAnalyzer::start(
            url,
            headers,
            lumo_core::http::user_agent().to_string(),
            play_pos,
            self.tap.clone(),
            self.current_aid(),
            start,
            wanted,
            hold,
        ));
    }

    fn stop_analysis(&mut self) {
        if let Some(a) = self.analyzer.take() {
            a.stop();
        }
    }

    fn analysis_seeked(&mut self, to: i64) {
        self.live.sync_park_until_ms.store(0, Ordering::Relaxed);
        if let Some(tr) = &self.tracker {
            tr.lock().on_seek();
        }
        let Some(a) = &self.analyzer else { return };
        // skok unazad pre analiziranog dela ili daleko unapred: analiza kreće odatle
        if to < a.segment_start_ms() - 1_000 || to > a.position_ms() + 12_000 {
            a.jump(to);
        }
    }

    fn check_analysis(&mut self) {
        if self.active && self.restarted {
            self.update_analysis(None);
        }
    }

    // --- za prikaz ----------------------------------------------------------------------------------

    pub fn position_shown(&self) -> i64 {
        if self.pending_seek >= 0 {
            self.pending_seek
        } else {
            self.pos
        }
    }

    pub fn has_loaded(&self) -> bool {
        self.loaded_video_id.is_some()
    }
}

/// Ručna sinhronizacija titla: dugmad ostavljaju dijalog otvoren (osim "Zatvori").
fn open_sync_dialog() {
    let text = with_player(|p| p.sync_text());
    dialogs::repeat_buttons(
        tr("Subtitle sync", "Sinhronizacija titla"),
        &text,
        vec![
            (tr("Reset", "Resetuj").into(), Some(std::rc::Rc::new(|| with_player(|p| p.reset_sub_offset())) as std::rc::Rc<dyn Fn()>)),
            (tr("Earlier −0.5 s", "Ranije −0,5 s").into(), Some(std::rc::Rc::new(|| with_player(|p| p.shift_subs(-500))) as std::rc::Rc<dyn Fn()>)),
            (tr("Later +0.5 s", "Kasnije +0,5 s").into(), Some(std::rc::Rc::new(|| with_player(|p| p.shift_subs(500))) as std::rc::Rc<dyn Fn()>)),
            (tr("Close", "Zatvori").into(), None),
        ],
        std::rc::Rc::new(|| with_player(|p| p.sync_text())),
    );
}

fn shift_at(offset_ms: i64, scale: f64, t: i64) -> i64 {
    (t as f64 - (t - offset_ms) as f64 / scale) as i64
}

fn fps_label(scale: f64) -> &'static str {
    let near = |x: f64| (scale - x).abs() < 1e-4;
    if near(25.0 / 23.976) {
        tr("23.976→25", "23,976→25")
    } else if near(23.976 / 25.0) {
        tr("25→23.976", "25→23,976")
    } else if near(24.0 / 23.976) {
        tr("23.976→24", "23,976→24")
    } else if near(23.976 / 24.0) {
        tr("24→23.976", "24→23,976")
    } else if near(25.0 / 24.0) {
        "24→25"
    } else {
        "25→24"
    }
}

pub fn describe_audio(t: &Value) -> String {
    let s = |k: &str| t.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let mut codec = match s("codec").to_lowercase().as_str() {
        "ac3" => Some("AC3"),
        "eac3" => Some("E-AC3"),
        "dts" => Some("DTS"),
        "truehd" => Some("TrueHD"),
        "aac" => Some("AAC"),
        "opus" => Some("Opus"),
        "mp3" => Some("MP3"),
        "flac" => Some("FLAC"),
        "vorbis" => Some("Vorbis"),
        "pcm_s16le" => Some("PCM"),
        _ => None,
    }
    .map(String::from);
    let desc = if s("codec-desc").is_empty() { s("decoder-desc") } else { s("codec-desc") };
    if codec.as_deref() == Some("DTS") && desc.to_lowercase().contains("hd") {
        codec = Some("DTS-HD".into());
    }
    let n = t.get("demux-channel-count").and_then(|v| v.as_i64());
    let ch = match n {
        Some(1) => Some("mono".to_string()),
        Some(2) => Some("2.0".into()),
        Some(6) => Some("5.1".into()),
        Some(8) => Some("7.1".into()),
        Some(n) => Some(format!("{n} {}", tr("ch", "kan."))),
        None => None,
    };
    let title = Some(s("title")).filter(|x| !x.is_empty());
    let lang_s = Some(s("lang")).filter(|x| !x.is_empty()).map(|l| lang::display(Some(&l)));
    let mut parts: Vec<String> = vec![];
    for x in [title, lang_s, codec, ch].into_iter().flatten() {
        if !parts.contains(&x) {
            parts.push(x);
        }
    }
    if parts.is_empty() {
        "Audio".into()
    } else {
        parts.join(" · ")
    }
}

/// Trenutni fizički RAM procesa (MB) za prikaz u „Statistika plejera“ (bez dodatnih biblioteka).
fn process_rss_mb() -> Option<f64> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let txt = std::fs::read_to_string("/proc/self/status").ok()?;
        for line in txt.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                let kb: f64 = rest.trim().trim_end_matches("kB").trim().parse().ok()?;
                return Some(kb / 1024.0);
            }
        }
        None
    }
    #[cfg(windows)]
    {
        #[repr(C)]
        struct ProcessMemoryCounters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> isize;
            fn K32GetProcessMemoryInfo(process: isize, counters: *mut ProcessMemoryCounters, cb: u32) -> i32;
        }
        let mut pmc: ProcessMemoryCounters = unsafe { std::mem::zeroed() };
        pmc.cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) };
        if ok != 0 && pmc.working_set_size > 0 {
            Some(pmc.working_set_size as f64 / 1_048_576.0)
        } else {
            None
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", windows)))]
    {
        None
    }
}

/// Zatvaranje plejera (iz dijaloga, na kraju videa…) u sledećem krugu petlje.
pub fn request_close() {
    later(|| {
        let a = app();
        a.close_page(Page::Player);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Proverava da libmpv na ovom sistemu (ako je prisutan) prihvata kompletan audio EQ filter bez grešaka.
    #[test]
    fn audio_eq_filter_graph_loads_cleanly() {
        let Ok(mut m) = Mpv::create() else { return };
        let _ = m.set_option("config", "no");
        let _ = m.set_option("vo", "null");
        let _ = m.set_option("ao", "null");
        let _ = m.set_option("idle", "yes");
        m.request_log("warn");
        assert!(m.initialize().is_ok());
        assert!(m.set_str("af", AUDIO_EQ_FULL_CHAIN).is_ok());
        assert!(m.command(&["loadfile", "av://lavfi:sine=frequency=440:duration=0.2", "replace"]).is_ok());
        let mut errors = vec![];
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let e = m.wait_event(0.1);
            match unsafe { mpv::convert(e) } {
                Some(Event::Log(pref, lvl, txt)) => {
                    if lvl == "error" || lvl == "fatal" {
                        errors.push(format!("[{pref}/{lvl}] {}", txt.trim()));
                    }
                }
                Some(Event::EndFile { reason, error }) => {
                    if reason == mpv::END_ERROR {
                        errors.push(format!("EndFile error: {}", mpv::err_str(error)));
                    }
                    break;
                }
                _ => {}
            }
        }
        m.destroy();
        assert!(errors.is_empty(), "libmpv audio EQ filter errors: {errors:?}");
    }
}
