//! Prati pomak titla tokom celog gledanja, deo po deo (v4 — najbolja putanja; port SyncTracker.kt,
//! isti algoritam kao synctracker.py).
//!
//!  1. Zvuk se deli na blokove od 2 s. Za svaki blok i svaki mogući pomak (±90 s, korak 20 ms) računa
//!     se dokaz: koliko govora pada unutar natpisa i da li početak natpisa pada na početak govora.
//!  2. Traži se NAJBOLJA PUTANJA pomaka kroz sve odslušane blokove: pomak sme da se promeni, ali svaka
//!     promena "košta" (JUMP). Zato jedan bučan blok ne pomera titl, a prava promena (posle reklama)
//!     se nađe čim se skupi dovoljno dokaza — i to unazad, od mesta gde je stvarno nastala.
//!  3. Titl se zaključava kad najbolji pomak jasno vodi ispred svih ostalih (dalje od ±1 s).
//!  4. Titl za drugu brzinu slike (23,976/25 fps): posebna široka provera; posle nje se ista putanja
//!     traži sa natpisima razvučenim na nađenu brzinu.
//!
//! Analiza zvuka ide ispred reprodukcije (parametar heard_ms), pa se putanja računa do kraja poznatog
//! zvuka i promena pomaka se zna pre nego što gledanje stigne do nje. Pamti se MAPA delova.

use super::subsync::{self, SpeechTimeline, FRAME_MS};
use parking_lot::RwLock;
use std::collections::HashSet;
use std::sync::Arc;

const F: i64 = FRAME_MS;
const BLOCK: i64 = 100; // 2 s
const DP_RANGE_MS: i64 = 90_000;
const DP_CTX: i64 = 1500; // 30 s okoline za normalizaciju
const DP_FUT: i64 = 150; // 3 s posle bloka (klizni prosek)
const NM: f64 = 17.0;
const NO: f64 = 0.5;
const WO: f64 = 1.0;
const OCAP: f64 = 2.0;
const INIT0: f64 = 3.0; // prednost pomaka 0 (titl kako je učitan)
const INIT1: f64 = 0.1; // po sekundi pomaka
const DP_LOCK: f64 = 4.0;
const DP_CONF: f64 = 6.0;
const JUMP: f64 = 18.0; // cena promene pomaka
const JUMP_NEAR: f64 = 16.0; // … za promenu do ±8 s od trenutno najboljeg
const NEAR_RANGE: i64 = 400; // ±8 s
const HYST: f64 = 2.0;
const H_FIT: f64 = 10.0;
const FIT_BLOCKS: usize = 5;
const FIT_MIN: f64 = 3.0;
const H_FAR: f64 = 14.0;
const CALM_N: usize = 3;
const CALM_WIN: i64 = 90;
const H_CALM: f64 = 12.0;
const MIN_SHIFT_MS: i64 = 300;
const GAP_JUMP: f64 = 16.0;
const ANCHOR_PRIOR: f64 = 26.0;
const GAP_RESTART: i64 = 15;
const RAMP: f64 = 0.5;
const MIN_FILL: usize = 90;
const LOOKBACK: i64 = 150;
const MAX_BLOCKS: i64 = 100;
const NEAR: i64 = 50;
const BOUND_WINDOW_MS: i64 = 30_000;
// druga brzina slike (uključuje i 24 ↔ 23.976 fps što za 3h film pravi 11+ s pomeranja!)
const SCALE_EVERY: i64 = 30;
const TRACK_SCALES: [f64; 7] = [1.0, 25.0 / 23.976, 23.976 / 25.0, 24.0 / 23.976, 23.976 / 24.0, 25.0 / 24.0, 24.0 / 25.0];
const SCALE_EARLY_CHECKS: i64 = 4;
const SCALE_REFINE_CHECKS: i64 = 12;
const SCALE_WINDOW_S: i64 = 240;
const SCALE_MIN_S: i64 = 90;
// zaštita od špice (uvodne pesme / muzike bez titla) i lažnih velikih pomaka (±60 s)
const INTRO_PAD_F: i64 = 100; // ±2 s oko poznatog uvoda
const LARGE_OFF_MS: i64 = 8_000;
const VERIFY_MIN_FRAMES: usize = 30 * 50;
const VERIFY_REJECT_FRAMES: usize = 35 * 50;
const VERIFY_WIN_F: i64 = 150 * 50;
const VERIFY_NEAR_WIN_F: i64 = 100 * 50;
const VERIFY_COOLDOWN_BLK: i64 = 5;
const BLK_MASK_CAP: f64 = 5.5;
// stalna provera zdravlja sinhronizacije (samopopravljanje ako ode out-of-sync)
const HEALTH_EVERY_OK: i64 = 15; // svakih 30 s novog zvuka kad je sve u redu
const HEALTH_EVERY_BAD: i64 = 6; // svakih 12 s kad sumnjamo na out-of-sync
const HEALTH_WIN_F: i64 = 140 * 50;
const HEALTH_MIN_FRAMES: usize = 35 * 50;
const FAR_CONFIRM_GAP_BLK: i64 = 10; // min 20 s između dve potvrde kad napuštamo dokazano sidro
// Ograničenje memorije za duge filmove (3+ h): stari blokovi se zaleđuju u `pieces` bez gubitka tačnosti.
const CHAIN_COMPACT_AT: usize = 300; // 10 min aktivnog DP lanca
const CHAIN_KEEP: usize = 180; // čuva poslednjih 6 min (360 s >= SCALE_WINDOW_S = 240 s)
const TIMELINE_KEEP_BEHIND_F: i64 = 360 * 50; // čuva bar 6 min govora iza pozicije gledanja
// Pametno parkiranje druge mpv instance kad je film stabilno usklađen: budi se 20 s pre kraja
// već analiziranog dela (0 rupa u analizi, a druga mpv instanca spava ~90–130 s po ciklusu).
const PARK_MIN_AHEAD_MS: i64 = 110_000;
const PARK_MIN_PROCESSED_AHEAD_MS: i64 = 90_000;
const PARK_WAKE_LEAD_MS: i64 = 20_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Verify {
    Confirmed,
    NeedMoreAudio,
    Rejected,
    Cooldown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Locked,
    Switched,
}

/// Deo videa od okvira start_f (20 ms) nadalje: natpis u trenutku t ako je (t − offset_ms) / scale unutar natpisa.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seg {
    pub start_f: i64,
    pub offset_ms: i64,
    pub scale: f64,
}

/// Odslušan deo videa [lo, hi) (okviri) sa svojim delovima mape (prvi počinje na lo).
#[derive(Debug, Clone)]
struct Piece {
    lo: i64,
    hi: i64,
    segs: Vec<Seg>,
}

/// Stanje vidljivo iz glavne niti (prikaz titla) — kopira se posle svakog update().
#[derive(Debug, Clone, Default)]
pub struct Published {
    pub segs: Vec<Seg>,
    pub offset_ms: i64,
    pub scale: f64,
    pub locked: bool,
    pub confident: bool,
    pub status: String,
    pub last_reason: String,
    pub backlog: bool,
    /// Do kog vremena videa (ms) analiza zvuka može mirno da bude parkirana (0 = ne parkiraj).
    pub park_until_ms: i64,
}

pub struct SyncTracker {
    starts: Arc<Vec<i64>>,
    ends: Arc<Vec<i64>>,
    speech_starts: Vec<i64>,
    speech_ends: Vec<i64>,
    shared: Arc<RwLock<Published>>,
    segs: Vec<Seg>,
    pub offset_ms: i64,
    pub scale: f64,
    pub locked: bool,
    pub confident: bool,
    pub status: String,
    pub last_reason: String,
    pub backlog: bool,

    k: i64,
    dim: usize,
    blk: Vec<f64>,
    m_a: Vec<i64>,
    m_b: Vec<i64>,
    start_f: Vec<i64>,
    v: Vec<f64>,
    c_blocks: Vec<i64>,
    c_stay: Vec<Vec<u64>>,
    c_from: Vec<usize>,
    path: Vec<isize>,
    done: HashSet<i64>,
    /// Svi blokovi obrađeni kroz ceo film (ne briše se na restart — sprečava ponovno obrađivanje i 1-blok petlju!).
    processed: HashSet<i64>,
    fb: i64,
    gap: i64,
    end: isize,
    pieces: Vec<Piece>,
    fit: Vec<f64>,
    far_sw: Vec<i64>,
    nblk: i64,
    ever_conf: bool,
    restored: bool,
    last_pos_f: i64,
    has_last_off: bool,
    last_off_ms: i64,
    last_off_scale: f64,
    ticks: i64,
    scale_checks: i64,
    next_scale_tick: i64,
    lead_best: usize,
    lead_value: f64,
    /// Opseg uvodne špice u okvirima [lo, hi) (sa ±2 s rezerve) koji se preskače pri poravnanju.
    intro_range_f: Option<(i64, i64)>,
    last_verify_blk: i64,
    /// Trajanje videa (ms) radi provere fizičke izvodljivosti FPS brzine (npr. 25/23.976 na 3h filmu).
    video_dur_ms: i64,
    /// Dokazano „sidro“ filma: pomak potvrđen višestrukim zdravim FFT proverama.
    anchor_off_ms: Option<i64>,
    anchor_hits: u32,
    /// Čeka drugu nezavisnu potvrdu pre dalekog skoka (>8 s) sa dokazanog sidra.
    pending_far_off: Option<(i64, i64)>,
    last_health_blk: i64,
    unhealthy_streak: u32,
    /// Kraj poslednjeg prozora (ms) na kome je watchdog potvrdio zdravu sinhronizaciju (z >= 3.0).
    last_healthy_hi_ms: i64,
    /// Do kog vremena videa (ms) druga mpv instanca može biti parkirana (0 = mora da radi).
    pub park_until_ms: i64,
}

fn seg_at_f(l: &[Seg], f: i64) -> Option<Seg> {
    let mut r = *l.first()?;
    for s in l {
        if s.start_f <= f {
            r = *s;
        } else {
            break;
        }
    }
    Some(r)
}

fn lower_bound(a: &[i64], value: i64) -> usize {
    a.partition_point(|x| *x < value)
}

fn argmax(a: &[f64]) -> usize {
    let mut bi = 0;
    for i in 1..a.len() {
        if a[i] > a[bi] {
            bi = i;
        }
    }
    bi
}

/// Natpisi aktivni u vremenu titla t (kao SubtitleTrack.active).
fn active_plain(starts: &[i64], ends: &[i64], t: i64) -> Vec<usize> {
    let idx = starts.partition_point(|s| *s <= t);
    if idx == 0 {
        return vec![];
    }
    let idx = idx - 1;
    (idx.saturating_sub(8)..=idx).filter(|j| ends[*j] > t).collect()
}

/// Indeksi natpisa koji se prikazuju u trenutku videa now_ms prema mapi delova (None dok titl nije
/// zaključan). Svaki natpis pripada JEDNOM delu mape — onom u kom po svom pomaku počinje.
/// sub_offset_ms: ručni pomak korisnika (dodaje se na automatski).
pub fn active_at(segs: &[Seg], starts: &[i64], ends: &[i64], now_ms: i64, sub_offset_ms: i64) -> Option<Vec<usize>> {
    if segs.is_empty() {
        return None;
    }
    let f = now_ms / F;
    let mut ci = 0;
    while ci + 1 < segs.len() && segs[ci + 1].start_f <= f {
        ci += 1;
    }
    let cur = segs[ci];
    let t = now_ms - sub_offset_ms;
    let out = active_plain(starts, ends, ((t - cur.offset_ms) as f64 / cur.scale) as i64);
    if ci == 0 {
        return Some(out);
    }
    let bound = cur.start_f * F;
    if now_ms - bound >= BOUND_WINDOW_MS {
        return Some(out);
    }
    let prev = segs[ci - 1];
    let shown = |i: usize| starts[i] as f64 * prev.scale + prev.offset_ms as f64 + sub_offset_ms as f64;
    let mut res: Vec<usize> = vec![];
    for i in active_plain(starts, ends, ((t - prev.offset_ms) as f64 / prev.scale) as i64) {
        if shown(i) < bound as f64 {
            res.push(i);
        }
    }
    for i in out {
        if shown(i) >= bound as f64 && !res.contains(&i) {
            res.push(i);
        }
    }
    res.sort_unstable();
    Some(res)
}

impl SyncTracker {
    pub fn new(starts: Vec<i64>, ends: Vec<i64>) -> SyncTracker {
        let speech_starts = starts.clone();
        let speech_ends = ends.clone();
        Self::new_with_speech(starts, ends, speech_starts, speech_ends)
    }

    pub fn new_with_speech(starts: Vec<i64>, ends: Vec<i64>, speech_starts: Vec<i64>, speech_ends: Vec<i64>) -> SyncTracker {
        let k = DP_RANGE_MS / F;
        let dim = (2 * k + 1) as usize;
        let mut t = SyncTracker {
            starts: Arc::new(starts),
            ends: Arc::new(ends),
            speech_starts,
            speech_ends,
            shared: Arc::new(RwLock::new(Published { scale: 1.0, ..Default::default() })),
            segs: vec![],
            offset_ms: 0,
            scale: 1.0,
            locked: false,
            confident: false,
            status: String::new(),
            last_reason: String::new(),
            backlog: false,
            k,
            dim,
            blk: vec![0.0; dim],
            m_a: vec![],
            m_b: vec![],
            start_f: vec![],
            v: vec![0.0; dim],
            c_blocks: vec![],
            c_stay: vec![],
            c_from: vec![],
            path: vec![],
            done: HashSet::new(),
            processed: HashSet::new(),
            fb: -1,
            gap: 0,
            end: -1,
            pieces: vec![],
            fit: vec![],
            far_sw: vec![],
            nblk: 0,
            ever_conf: false,
            restored: false,
            last_pos_f: -1,
            has_last_off: false,
            last_off_ms: 0,
            last_off_scale: 1.0,
            ticks: 0,
            scale_checks: 0,
            next_scale_tick: 0,
            lead_best: 0,
            lead_value: 0.0,
            intro_range_f: None,
            last_verify_blk: -VERIFY_COOLDOWN_BLK,
            video_dur_ms: 0,
            anchor_off_ms: None,
            anchor_hits: 0,
            pending_far_off: None,
            last_health_blk: -HEALTH_EVERY_OK,
            unhealthy_streak: 0,
            last_healthy_hi_ms: 0,
            park_until_ms: 0,
        };
        t.build_masks(1.0);
        t.set_prior();
        t
    }

    /// Postavlja poznato trajanje videa (ms) da bi provera FPS brzine odbacila nemoguće odnose
    /// (npr. 25/23.976 kad bi titlovi izašli 5 min posle kraja filma).
    pub fn set_duration_ms(&mut self, dur_ms: i64) {
        if dur_ms > 0 {
            self.video_dur_ms = dur_ms;
        }
    }

    /// Postavlja opseg uvodne špice (ms): blokovi unutar uvoda se preskaču da pesma/muzika ne bi
    /// odvukla auto-sinhronizaciju na ±60 s. Ako su neki blokovi iz uvoda već obrađeni, lanac se
    /// čisti i ponovo izračunava bez špice. Vraća true ako je stanje očišćeno.
    pub fn set_intro_range(&mut self, range_ms: Option<(i64, i64)>) -> bool {
        let next = range_ms.and_then(|(a, b)| {
            if b > a {
                Some(((a / F - INTRO_PAD_F).max(0), b / F + INTRO_PAD_F))
            } else {
                None
            }
        });
        if next == self.intro_range_f {
            return false;
        }
        self.intro_range_f = next;
        let Some((lo, hi)) = next else {
            return false;
        };
        if self.restored {
            return false;
        }
        let overlaps_chain = self.c_blocks.iter().any(|&b| b * BLOCK < hi && (b + 1) * BLOCK > lo);
        let overlaps_pieces = self.pieces.iter().any(|p| p.lo < hi && p.hi > lo);
        if overlaps_chain || overlaps_pieces {
            self.segs.clear();
            self.pieces.clear();
            self.c_blocks.clear();
            self.c_stay.clear();
            self.c_from.clear();
            self.path.clear();
            self.done.clear();
            self.processed.clear();
            self.fit.clear();
            self.far_sw.clear();
            self.offset_ms = 0;
            self.locked = false;
            self.confident = false;
            self.ever_conf = false;
            self.has_last_off = false;
            self.fb = -1;
            self.gap = 0;
            self.end = -1;
            self.last_verify_blk = -VERIFY_COOLDOWN_BLK;
            self.anchor_off_ms = None;
            self.anchor_hits = 0;
            self.pending_far_off = None;
            self.last_health_blk = -HEALTH_EVERY_OK;
            self.unhealthy_streak = 0;
            self.last_healthy_hi_ms = 0;
            self.park_until_ms = 0;
            self.set_prior();
            self.publish_shared();
            return true;
        }
        false
    }

    fn in_intro(&self, b0: i64, b1: i64) -> bool {
        self.intro_range_f.is_some_and(|(lo, hi)| b0 < hi && b1 > lo)
    }

    /// Kopija vremenske linije govora sa maskiranim okvirom uvodne špice (NaN).
    fn copy_masked(&self, tl: &SpeechTimeline, sf: i64, to: i64) -> Vec<f32> {
        let mut ssp = tl.copy(sf, to);
        if let Some((lo, hi)) = self.intro_range_f {
            let len = ssp.len() as i64;
            let a = (lo - sf).clamp(0, len) as usize;
            let b = (hi - sf).clamp(a as i64, len) as usize;
            for v in &mut ssp[a..b] {
                *v = f32::NAN;
            }
        }
        ssp
    }

    /// Stanje za glavnu nit (prikaz): deli se bez zaključavanja trackera.
    pub fn shared(&self) -> Arc<RwLock<Published>> {
        self.shared.clone()
    }

    pub fn starts(&self) -> Arc<Vec<i64>> {
        self.starts.clone()
    }

    pub fn ends(&self) -> Arc<Vec<i64>> {
        self.ends.clone()
    }

    fn publish_shared(&self) {
        let mut p = self.shared.write();
        p.segs = self.segs.clone();
        p.offset_ms = self.offset_ms;
        p.scale = self.scale;
        p.locked = self.locked;
        p.confident = self.confident;
        p.status = self.status.clone();
        p.last_reason = self.last_reason.clone();
        p.backlog = self.backlog;
        p.park_until_ms = self.park_until_ms;
    }

    /// Korisnik je premotao video ili promenio audio zapis: odmah budi analizu ako je parkirana.
    pub fn on_seek(&mut self) {
        self.park_until_ms = 0;
        self.last_healthy_hi_ms = 0;
        self.publish_shared();
    }

    /// Koliko delova sa različitim pomakom je nađeno (razlike do 100 ms se ne broje).
    pub fn segment_count(&self) -> usize {
        let mut n = 0;
        let mut last: Option<Seg> = None;
        for s in &self.segs {
            if last.map(|l| (s.offset_ms - l.offset_ms).abs() > 100 || s.scale != l.scale).unwrap_or(true) {
                n += 1;
            }
            last = Some(*s);
        }
        n
    }

    /// Za prikaz: pomak i brzina koji važe u trenutku videa pos_ms; None dok se titl ne zaključa.
    pub fn seg_at(&self, pos_ms: i64) -> Option<Seg> {
        seg_at_f(&self.segs, pos_ms / F)
    }

    pub fn active_at(&self, now_ms: i64, sub_offset_ms: i64) -> Option<Vec<usize>> {
        active_at(&self.segs, &self.starts, &self.ends, now_ms, sub_offset_ms)
    }

    fn set_prior(&mut self) {
        let k = self.k;
        for i in 0..self.dim {
            self.v[i] = -(INIT0 + INIT1 * (i as i64 - k).abs() as f64 * F as f64 / 1000.0);
        }
        self.v[k as usize] = 0.0;
    }

    /// Polazno verovanje posle skoka: poznati pomak c, ostali najviše `floor` iza njega.
    fn prior_around(&self, c: usize, floor: f64) -> Vec<f64> {
        (0..self.dim).map(|i| (-floor).max(-RAMP * (i as i64 - c as i64).abs() as f64)).collect()
    }

    /// Natpisi u okvirima (za dati odnos brzina): spojeni intervali govora + počeci.
    fn build_masks(&mut self, sc: f64) {
        let (mut ia, mut ib): (Vec<i64>, Vec<i64>) = (vec![], vec![]);
        let mut sf = vec![0i64; self.speech_starts.len()];
        for i in 0..self.speech_starts.len() {
            let (s, e1) = if sc == 1.0 {
                (self.speech_starts[i], self.speech_ends[i])
            } else {
                ((self.speech_starts[i] as f64 * sc) as i64, (self.speech_ends[i] as f64 * sc) as i64)
            };
            sf[i] = s.div_euclid(F);
            let len = (e1 - s).max(0);
            let e = e1 - (len / 4).min(1_000);
            let a = s.div_euclid(F);
            let b = e.div_euclid(F);
            if b <= a {
                continue;
            }
            if !ia.is_empty() && a <= *ib.last().unwrap() {
                let l = ib.last_mut().unwrap();
                if b > *l {
                    *l = b;
                }
            } else {
                ia.push(a);
                ib.push(b);
            }
        }
        self.m_a = ia;
        self.m_b = ib;
        self.start_f = sf;
    }

    // ------------------------------------------------------------------ dokaz jednog bloka

    /// Dokaz bloka [b0, b1) za svaki pomak → blk. False ako nema dovoljno zvuka okolo.
    fn evidence(&mut self, tl: &SpeechTimeline, b0: i64, b1: i64) -> bool {
        let k = self.k;
        let c0 = (b0 - DP_CTX).max(0);
        let c1 = b1 + DP_FUT;
        let e = self.copy_masked(tl, c0, c1);
        let valid: Vec<bool> = e.iter().map(|v| !v.is_nan()).collect();
        let Some(x) = subsync::features(&e, &valid) else { return false };
        let on = subsync::onsets(&x, &valid);
        let off = (b0 - c0) as usize;
        let mut ps = vec![0.0; BLOCK as usize + 1];
        for j in 0..BLOCK as usize {
            ps[j + 1] = ps[j] + x[off + j];
        }
        self.blk.iter_mut().for_each(|v| *v = 0.0);
        // Govor unutar natpisa: za natpis [a, b) u vremenu titla i pomak d, deo bloka koji pokriva
        // je [a + d, b + d) ∩ [b0, b1) → razlika prefiksnih suma.
        let mut lo = lower_bound(&self.m_b, b0 - k);
        while lo < self.m_a.len() && self.m_a[lo] < b1 + k {
            let a = self.m_a[lo];
            let bb = self.m_b[lo];
            let d_lo = (-k).max(b0 - bb + 1);
            let d_hi = k.min(b1 - a - 1);
            for d in d_lo..=d_hi {
                let s = BLOCK.min((a + d - b0).max(0));
                let t = BLOCK.min((bb + d - b0).max(0));
                if t > s {
                    self.blk[(d + k) as usize] += (ps[t as usize] - ps[s as usize]) / NM;
                }
            }
            lo += 1;
        }
        // Jedan glasan 2s blok (npr. početak špice / zvučni efekat) ne sme sam da prevagne prag.
        for v in &mut self.blk {
            *v = v.clamp(-BLK_MASK_CAP, BLK_MASK_CAP);
        }
        // Početak govora tačno na početku natpisa (ograničeno — jedan glasan početak ne odlučuje sam).
        let mut si = lower_bound(&self.start_f, b0 - k);
        while si < self.start_f.len() && self.start_f[si] < b1 + k {
            let s_f = self.start_f[si];
            for j in 0..BLOCK {
                let o = on[off + j as usize];
                if o <= 0.0 {
                    continue;
                }
                let d = b0 + j - s_f;
                if d < -k || d > k {
                    continue;
                }
                self.blk[(d + k) as usize] += WO * (o / NO).min(OCAP);
            }
            si += 1;
        }
        true
    }

    // ------------------------------------------------------------------ putanja

    /// Jedan blok: V'(d) = dokaz(d) + max(V(d), polazni_vrh − cena skoka).
    /// Kad je titl već zaključan na `self.end`, polazni vrh je `self.end` (a ne nepotvrđeni šum
    /// argmax-a) i `self.end` uvek čuva stay=1: to sprečava da šum u akcionoj/muzičkoj sceni
    /// ikad ubaci lažni zaobilazak (npr. +1,8 s -> +58 s -> -89 s -> +1,8 s) u backtrace putanju,
    /// dok stvarni rezovi i dalje tačno beleže tačku skoka od `self.end` ka novom pomaku!
    fn step(&mut self, b: i64, tl: &SpeechTimeline) {
        let dim = self.dim;
        let anchor_i = if self.locked && self.end >= 0 { self.end as usize } else { argmax(&self.v) };
        let vm = self.v[anchor_i];
        let jv = vm - JUMP;
        let jn = vm - JUMP_NEAR;
        let lo = anchor_i.saturating_sub(NEAR_RANGE as usize);
        let hi = dim.min(anchor_i + NEAR_RANGE as usize + 1);
        let lock_lo = anchor_i.saturating_sub(NEAR as usize);
        let lock_hi = dim.min(anchor_i + NEAR as usize + 1);
        let mut st = vec![0u64; dim.div_ceil(64)];
        for i in 0..dim {
            let x = self.v[i];
            if self.locked && self.end >= 0 && i >= lock_lo && i < lock_hi {
                // Zaključana okolina trenutnog pomaka nikad ne pravi nepotvrđen skok na šum
                st[i >> 6] |= 1u64 << (i & 63);
                self.v[i] = x + self.blk[i];
                continue;
            }
            let floor = if i >= lo && i < hi { jn } else { jv };
            if x >= floor {
                st[i >> 6] |= 1u64 << (i & 63);
                self.v[i] = x + self.blk[i];
            } else {
                self.v[i] = floor + self.blk[i];
            }
        }
        self.c_blocks.push(b);
        self.c_stay.push(st);
        self.c_from.push(anchor_i);
        self.done.insert(b);
        self.processed.insert(b);
        self.nblk += 1;
        self.choose_end(tl, b);
    }

    fn is_near_anchor(&self, off_ms: i64) -> bool {
        self.anchor_hits >= 2 && self.anchor_off_ms.is_some_and(|a| (off_ms - a).abs() <= 700)
    }

    #[cfg(test)]
    fn has_proven_anchor(&self) -> bool {
        self.anchor_hits >= 2 && self.anchor_off_ms.is_some()
    }

    fn reinforce_anchor(&mut self, off_ms: i64) {
        match self.anchor_off_ms {
            Some(a) if (off_ms - a).abs() <= 700 => {
                // blago usrednjavanje sidra
                self.anchor_off_ms = Some((a * 3 + off_ms) / 4);
                self.anchor_hits = self.anchor_hits.saturating_add(1);
            }
            None => {
                self.anchor_off_ms = Some(off_ms);
                self.anchor_hits = 1;
            }
            Some(_) => {
                // novi dokazani pomak (npr. posle stvarnog reza) postepeno preuzima ulogu sidra
                if self.anchor_hits <= 1 {
                    self.anchor_off_ms = Some(off_ms);
                    self.anchor_hits = 1;
                } else {
                    self.anchor_hits -= 1;
                    if self.anchor_hits == 0 {
                        self.anchor_off_ms = Some(off_ms);
                        self.anchor_hits = 1;
                    }
                }
            }
        }
    }

    /// Procena okvira od kog je kandidat `bi` počeo da vodi u trenutnom DP lancu (za tačno
    /// uokviravanje prozora posle stvarnog reza, bez mešanja sa starim segmentom pre reza).
    fn candidate_cut_frame(&self, bi: usize) -> i64 {
        let mut i = self.c_blocks.len() as isize - 1;
        let mut first_b = self.c_blocks.last().copied().unwrap_or(0);
        while i >= 0 {
            let iu = i as usize;
            first_b = self.c_blocks[iu];
            let bits = &self.c_stay[iu];
            if (bits[bi >> 6] >> (bi & 63)) & 1 == 0 {
                break;
            }
            i -= 1;
        }
        first_b * BLOCK
    }

    /// Unakrsna provera velikog pomaka (> ±8 s) pri početnom zaključavanju: obe polovine govora
    /// moraju nezavisno da potvrde isti pomak i mora postojati dovoljno govornih natpisa.
    fn verify_large_offset(&mut self, tl: &SpeechTimeline, to_f: i64, cand_off_ms: i64) -> Verify {
        if self.nblk - self.last_verify_blk < VERIFY_COOLDOWN_BLK {
            return Verify::Cooldown;
        }
        let sf = (to_f - VERIFY_WIN_F).max(0);
        let ssp = self.copy_masked(tl, sf, to_f);
        let valid_n = ssp.iter().filter(|v| !v.is_nan()).count();
        if valid_n < VERIFY_MIN_FRAMES {
            return Verify::NeedMoreAudio;
        }
        self.last_verify_blk = self.nblk;
        let cues = subsync::cues_in_window(&self.speech_starts, &self.speech_ends, sf * F, to_f * F, cand_off_ms, self.scale);
        if cues < 8 {
            return if valid_n >= VERIFY_REJECT_FRAMES { Verify::Rejected } else { Verify::NeedMoreAudio };
        }
        let Some(sr) = subsync::solve(&ssp, sf, &self.speech_starts, &self.speech_ends, DP_RANGE_MS, &[self.scale], 25 * 50) else {
            return if valid_n >= VERIFY_REJECT_FRAMES { Verify::Rejected } else { Verify::NeedMoreAudio };
        };
        let agrees = (sr.offset_ms - cand_off_ms).abs() <= 800 && sr.confident();
        let sup = if agrees {
            subsync::support(&ssp, sf, &self.speech_starts, &self.speech_ends, sr.offset_ms, self.scale, DP_RANGE_MS)
        } else {
            0.0
        };
        if agrees && sup >= subsync::MIN_SUPPORT {
            Verify::Confirmed
        } else if valid_n >= VERIFY_REJECT_FRAMES {
            Verify::Rejected
        } else {
            Verify::NeedMoreAudio
        }
    }

    /// Uporedna FFT provera pre bilo kog skoka većeg od ±1 s kod već zaključanog titla:
    /// meri z-skor TRENUTNOG i KANDIDATSKOG pomaka na istom prozoru, broj stvarnih replika,
    /// i nezavisnu potvrdu u obe polovine prozora. Sprečava da muzika/akcija/tišina u dugom filmu
    /// ikad odvuče titl za ±60 s, dok stvarne rezove i dalje hvata brzo.
    fn verify_switch(&mut self, tl: &SpeechTimeline, to_f: i64, cur_off_ms: i64, cand_off_ms: i64, cand_bi: usize, far: bool) -> Verify {
        if self.nblk - self.last_verify_blk < VERIFY_COOLDOWN_BLK {
            return Verify::Cooldown;
        }
        let max_win = if far { VERIFY_WIN_F } else { VERIFY_NEAR_WIN_F };
        let min_win = if far { 70 * 50 } else { 42 * 50 };
        let cut_f = self.candidate_cut_frame(cand_bi);
        let sf = if cut_f > 0 && to_f - cut_f >= min_win {
            cut_f.max(to_f - max_win)
        } else {
            (to_f - max_win).max(0)
        };
        let ssp = self.copy_masked(tl, sf, to_f);
        let valid_n = ssp.iter().filter(|v| !v.is_nan()).count();
        let need_frames = if far { VERIFY_MIN_FRAMES } else { 25 * 50 };
        if valid_n < need_frames {
            return Verify::NeedMoreAudio;
        }
        self.last_verify_blk = self.nblk;
        let cues_cand = subsync::cues_in_window(&self.speech_starts, &self.speech_ends, sf * F, to_f * F, cand_off_ms, self.scale);
        let cues_cur = subsync::cues_in_window(&self.speech_starts, &self.speech_ends, sf * F, to_f * F, cur_off_ms, self.scale);
        let is_anchor_return = self.is_near_anchor(cand_off_ms);
        let min_cues = if is_anchor_return { 5 } else if far { 10 } else { 6 };
        if cues_cand < min_cues {
            return if valid_n >= VERIFY_REJECT_FRAMES { Verify::Rejected } else { Verify::NeedMoreAudio };
        }
        let Some((z, k)) = subsync::z_curve(&ssp, sf, &self.speech_starts, &self.speech_ends, DP_RANGE_MS, self.scale, 20 * 50) else {
            return Verify::NeedMoreAudio;
        };
        let Some((peak_off, z_peak, margin_peak)) = subsync::peak_of_curve(&z, k) else {
            return Verify::Rejected;
        };
        let z_cur = subsync::z_at_offset(&z, k, cur_off_ms, 4);
        let agrees = (peak_off - cand_off_ms).abs() <= 700;
        // Nikad ne napuštaj pomak koji i dalje jasno korelira sa govorom!
        if !agrees || z_cur >= 2.8 {
            return Verify::Rejected;
        }
        // U sceni akcije/muzike gde na trenutnom pomaku skoro da nema dijaloga, ne skači 60 s u stranu
        // osim ako novi pomak nema apsolutno nepobitan govor.
        if far && !is_anchor_return && cues_cur < 5 && margin_peak < 5.5 {
            return Verify::Rejected;
        }
        let (min_z, min_margin, min_diff, min_sup) = if is_anchor_return {
            (3.8, 2.3, 2.0, 1.4)
        } else if far {
            (5.2, 3.4, 3.6, 2.2)
        } else {
            (4.2, 2.5, 2.5, 1.6)
        };
        if z_peak < min_z || margin_peak < min_margin || (z_peak - z_cur) < min_diff {
            return if valid_n >= VERIFY_REJECT_FRAMES { Verify::Rejected } else { Verify::NeedMoreAudio };
        }
        let sup = subsync::support(&ssp, sf, &self.speech_starts, &self.speech_ends, peak_off, self.scale, DP_RANGE_MS);
        if sup < min_sup {
            return if valid_n >= VERIFY_REJECT_FRAMES { Verify::Rejected } else { Verify::NeedMoreAudio };
        }
        // Daleki skok (>8 s) sa dokazanog sidra filma traži ili ogromnu sigurnost ili dve odvojene
        // potvrde (razmaknute bar 20 s) da jedan slučajni muzički nalet nikad ne pokvari ceo film.
        if far && !is_anchor_return && self.is_near_anchor(cur_off_ms) {
            let overwhelming = margin_peak >= 5.8 && sup >= 3.2 && z_cur < 1.0 && cues_cand >= 14;
            if !overwhelming {
                match self.pending_far_off {
                    Some((prev_off, prev_blk)) if (prev_off - peak_off).abs() <= 700 && self.nblk - prev_blk >= FAR_CONFIRM_GAP_BLK => {
                        self.pending_far_off = None;
                    }
                    Some((prev_off, _)) if (prev_off - peak_off).abs() <= 700 => {
                        return Verify::NeedMoreAudio;
                    }
                    _ => {
                        self.pending_far_off = Some((peak_off, self.nblk));
                        return Verify::NeedMoreAudio;
                    }
                }
            } else {
                self.pending_far_off = None;
            }
        }
        Verify::Confirmed
    }

    /// Najbolji pomak (lead_best) i koliko vodi ispred najboljeg drugog, dalje od ±1 s (lead_value).
    fn lead(&mut self) {
        let bi = argmax(&self.v);
        let mut far = f64::NEG_INFINITY;
        let near = NEAR as usize;
        for i in 0..bi.saturating_sub(near) {
            if self.v[i] > far {
                far = self.v[i];
            }
        }
        for i in (bi + near + 1)..self.dim {
            if self.v[i] > far {
                far = self.v[i];
            }
        }
        self.lead_best = bi;
        self.lead_value = self.v[bi] - far;
    }

    fn calm(&mut self) -> bool {
        while !self.far_sw.is_empty() && self.nblk - self.far_sw[0] > CALM_WIN {
            self.far_sw.remove(0);
        }
        self.far_sw.len() >= CALM_N
    }

    /// Zaključavanje i kraj putanje (pomak koji važi na frontu) posle svakog bloka.
    fn choose_end(&mut self, tl: &SpeechTimeline, b: i64) {
        self.lead();
        let bi = self.lead_best;
        let ld = self.lead_value;
        let mut is_calm = self.calm();
        let k = self.k;
        let cand_off = (bi as i64 - k) * F;
        if !self.locked {
            // Pomak 0 ima prednost (titl kako je učitan) — za "već je dobro" traži se i ta prednost.
            let need = DP_LOCK + if (bi as i64 - k).abs() <= 5 { INIT0 } else { 0.0 };
            if ld >= need {
                if cand_off.abs() > LARGE_OFF_MS {
                    match self.verify_large_offset(tl, (b + 1) * BLOCK, cand_off) {
                        Verify::Confirmed => {
                            self.locked = true;
                            self.end = bi as isize;
                            self.fit.clear();
                            self.last_reason = format!("potvrđen veliki pomak lead={ld:.1}");
                            self.status.clear();
                        }
                        Verify::Rejected => {
                            // Lažni veliki pomak (npr. pevana uvodna špica): odbaci nakupljeni šum
                            // da bi stvarni govor posle špice krenuo čisto od 0.
                            self.set_prior();
                            self.c_blocks.clear();
                            self.c_stay.clear();
                            self.c_from.clear();
                            self.path.clear();
                            self.fit.clear();
                            self.confident = false;
                            return;
                        }
                        Verify::NeedMoreAudio | Verify::Cooldown => {}
                    }
                } else {
                    self.locked = true;
                    self.end = bi as isize;
                    self.fit.clear();
                    self.last_reason = format!("zbir dokaza lead={ld:.1}");
                    self.status.clear();
                }
            }
        } else {
            if self.end < 0 {
                self.end = bi as isize;
                self.fit.clear();
            }
            let e = self.end as usize;
            let mut mx = f64::NEG_INFINITY;
            for q in e.saturating_sub(2)..=(self.dim - 1).min(e + 2) {
                if self.blk[q] > mx {
                    mx = self.blk[q];
                }
            }
            self.fit.push(mx);
            if self.fit.len() > FIT_BLOCKS {
                self.fit.remove(0);
            }
            let gain = self.v[bi] - self.v[e];
            if (bi as i64 - e as i64).abs() <= NEAR {
                if gain >= HYST {
                    self.end = bi as isize;
                }
            } else {
                let sum: f64 = self.fit.iter().sum();
                let fits = self.fit.len() >= 2 && sum >= FIT_MIN;
                let mut need = if fits { H_FIT } else { HYST };
                let far = (bi as i64 - e as i64).abs() > NEAR_RANGE;
                if far {
                    need = need.max(H_FAR);
                }
                if is_calm {
                    need = need.max(H_CALM);
                }
                if gain >= need {
                    let cur_off = (e as i64 - k) * F;
                    let allow = match self.verify_switch(tl, (b + 1) * BLOCK, cur_off, cand_off, bi, far) {
                        Verify::Confirmed => true,
                        Verify::Rejected => {
                            // Ne dozvoli da špica/muzika/akcija odvuče već zaključan titl na pogrešan pomak:
                            // priguši lažni vrh u DP nizu tako da ne gomila šum iz bloka u blok.
                            let lo = bi.saturating_sub(NEAR as usize);
                            let hi = self.dim.min(bi + NEAR as usize + 1);
                            let cap = self.v[e] - if far { 3.0 } else { 1.0 };
                            for x in &mut self.v[lo..hi] {
                                if *x > cap {
                                    *x = cap;
                                }
                            }
                            false
                        }
                        Verify::NeedMoreAudio | Verify::Cooldown => false,
                    };
                    if allow {
                        self.end = bi as isize;
                        self.fit.clear();
                        self.unhealthy_streak = 0;
                        self.far_sw.push(self.nblk);
                        is_calm = self.calm();
                    }
                }
            }
        }
        let c = self.locked && !is_calm && (bi as i64 - self.end as i64).abs() <= NEAR && ld >= DP_CONF;
        self.confident = c;
        if c {
            self.ever_conf = true;
        }
    }

    /// Putanja unazad od kraja; staje čim se poklopi sa prethodnom (dalje je ista).
    fn backtrace(&mut self) {
        let n = self.c_blocks.len();
        while self.path.len() < n {
            self.path.push(-1);
        }
        if self.end < 0 {
            return;
        }
        let mut d = self.end as usize;
        let mut i = n as isize - 1;
        while i >= 0 {
            let iu = i as usize;
            if self.path[iu] == d as isize {
                break;
            }
            self.path[iu] = d as isize;
            let bits = &self.c_stay[iu];
            if (bits[d >> 6] >> (d & 63)) & 1 == 0 {
                d = self.c_from[iu];
            }
            i -= 1;
        }
    }

    // ------------------------------------------------------------------ mapa

    /// Deo mape koji pokriva trenutni lanac (po poslednjoj putanji).
    fn chain_piece(&self) -> Option<Piece> {
        if self.c_blocks.is_empty() {
            return None;
        }
        let mut out = vec![];
        let mut prev: isize = -1;
        for i in 0..self.c_blocks.len() {
            let d = self.path.get(i).copied().unwrap_or(-1);
            if d != prev {
                out.push(Seg { start_f: self.c_blocks[i] * BLOCK, offset_ms: (d as i64 - self.k) * F, scale: self.scale });
                prev = d;
            }
        }
        Some(Piece { lo: self.c_blocks[0] * BLOCK, hi: (self.c_blocks[self.c_blocks.len() - 1] + 1) * BLOCK, segs: out })
    }

    /// Delovi bez opsega [lo, hi) (taj opseg pokriva noviji lanac).
    fn cut(list: &[Piece], lo: i64, hi: i64) -> Vec<Piece> {
        let mut out = vec![];
        for p in list {
            if p.hi <= lo || p.lo >= hi {
                out.push(p.clone());
                continue;
            }
            if p.lo < lo {
                out.push(Piece { lo: p.lo, hi: lo, segs: p.segs.iter().filter(|s| s.start_f < lo).copied().collect() });
            }
            if p.hi > hi {
                let mut cur = p.segs[0];
                for s in &p.segs {
                    if s.start_f <= hi {
                        cur = *s;
                    }
                }
                let mut tail = vec![Seg { start_f: hi, offset_ms: cur.offset_ms, scale: cur.scale }];
                tail.extend(p.segs.iter().filter(|s| s.start_f > hi).copied());
                out.push(Piece { lo: hi, hi: p.hi, segs: tail });
            }
        }
        out
    }

    fn all_pieces(&self) -> Vec<Piece> {
        let Some(cur) = self.chain_piece() else { return self.pieces.clone() };
        let mut out = Self::cut(&self.pieces, cur.lo, cur.hi);
        out.push(cur);
        out.sort_by_key(|p| p.lo);
        out
    }

    /// Spaja susedne `Piece` delove da `self.pieces` ne raste na stotine sitnih fragmenata.
    fn merge_pieces(mut list: Vec<Piece>) -> Vec<Piece> {
        list.sort_by_key(|p| p.lo);
        let mut out: Vec<Piece> = Vec::with_capacity(list.len());
        for p in list {
            if let Some(prev) = out.last_mut() {
                if prev.hi == p.lo {
                    prev.hi = p.hi;
                    for s in p.segs {
                        if let Some(last) = prev.segs.last() {
                            if last.offset_ms == s.offset_ms && last.scale == s.scale {
                                continue;
                            }
                        }
                        prev.segs.push(s);
                    }
                    continue;
                }
            }
            out.push(p);
        }
        out
    }

    /// Zaleđuje stare blokove DP lanca (> 6 min iza fronta) u `self.pieces` i oslobađa `c_stay`
    /// bitsetove: za 3-satni film memorija ostaje ~330 KB umesto ~6 MB, bez gubitka tačnosti.
    fn compact_chain(&mut self) {
        if !self.locked || self.c_blocks.len() <= CHAIN_COMPACT_AT {
            return;
        }
        self.backtrace();
        let cut = self.c_blocks.len() - CHAIN_KEEP;
        if cut == 0 {
            return;
        }
        let mut segs = vec![];
        let mut prev: isize = -1;
        for i in 0..cut {
            let d = self.path.get(i).copied().unwrap_or(-1);
            if d != prev {
                segs.push(Seg {
                    start_f: self.c_blocks[i] * BLOCK,
                    offset_ms: (d as i64 - self.k) * F,
                    scale: self.scale,
                });
                prev = d;
            }
        }
        let prefix = Piece {
            lo: self.c_blocks[0] * BLOCK,
            hi: self.c_blocks[cut] * BLOCK,
            segs,
        };
        let mut kept = Self::cut(&self.pieces, prefix.lo, prefix.hi);
        kept.push(prefix);
        self.pieces = Self::merge_pieces(kept);
        self.c_blocks.drain(..cut);
        self.c_stay.drain(..cut);
        self.c_from.drain(..cut);
        self.path.drain(..cut);
        let first_b = self.c_blocks[0];
        self.done.retain(|&b| b >= first_b);
    }

    /// Mapa delova: odslušani delovi po redu; između njih važi pomak prethodnog.
    fn publish(&mut self) {
        let mut out: Vec<Seg> = vec![];
        for p in self.all_pieces() {
            out.extend(p.segs);
        }
        if out.is_empty() {
            out.push(Seg { start_f: 0, offset_ms: if self.end >= 0 { (self.end as i64 - self.k) * F } else { 0 }, scale: self.scale });
        }
        let mut m: Vec<Seg> = vec![];
        for s in out {
            if let Some(last) = m.last() {
                if last.offset_ms == s.offset_ms && last.scale == s.scale {
                    continue;
                }
            }
            m.push(if m.is_empty() { Seg { start_f: 0, offset_ms: s.offset_ms, scale: s.scale } } else { s });
        }
        self.segs = m;
    }

    // ------------------------------------------------------------------ lanac

    fn reset_chain(&mut self, b: i64, nv: Vec<f64>, n_end: isize) {
        self.v = nv;
        self.end = n_end;
        self.c_blocks.clear();
        self.c_stay.clear();
        self.c_from.clear();
        self.path.clear();
        self.done.clear();
        self.fit.clear();
        self.far_sw.clear();
        self.fb = b;
        self.gap = 0;
    }

    fn state_of(&self, off_ms: i64) -> usize {
        ((off_ms / F + self.k).max(0) as usize).min(self.dim - 1)
    }

    /// Lanac kreće iznova od bloka b (skok u neodslušan deo): mapa odslušanih delova ostaje, a pomak
    /// koji je važio na tom mestu (ili dokazano sidro filma) je jak polazni prior.
    fn restart(&mut self, b: i64) {
        if self.locked {
            self.backtrace();
            self.pieces = Self::merge_pieces(self.all_pieces());
            self.c_blocks.clear();
            self.publish();
            let off_ms = seg_at_f(&self.segs, b * BLOCK)
                .map(|s| s.offset_ms)
                .or(self.anchor_off_ms)
                .unwrap_or(0);
            let c = self.state_of(off_ms);
            let floor = if self.is_near_anchor(off_ms) { ANCHOR_PRIOR } else { GAP_JUMP };
            let nv = self.prior_around(c, floor);
            self.reset_chain(b, nv, c as isize);
        } else {
            let mx = self.v.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
            let nv: Vec<f64> = self.v.iter().map(|x| x - mx).collect();
            self.reset_chain(b, nv, -1);
        }
    }

    fn advance(&mut self, tl: &SpeechTimeline, pos_f: i64, heard_f: i64) {
        let due = (heard_f - DP_FUT).div_euclid(BLOCK); // blokovi < due su odslušani (sa 3 s posle kraja)
        let pb = pos_f.div_euclid(BLOCK);
        if self.fb < 0 {
            self.fb = (pb.min(due) - LOOKBACK).max(0);
            if self.restored {
                // zapamćena mapa: pomak koji je važio na ovom mestu je polazni
                let off_ms = seg_at_f(&self.segs, pos_f).map(|s| s.offset_ms).unwrap_or(0);
                let c = self.state_of(off_ms);
                self.v = self.prior_around(c, GAP_JUMP);
                self.end = c as isize;
            }
        } else {
            // zvuk koji je stigao IZA fronta lanca (skok unazad u deo koji NIKAD nije obrađen)
            let mut b = (pb - 4).max(0);
            let hi = (pb + 1).min(self.fb.min(due));
            while b < hi {
                if !self.processed.contains(&b) && tl.count(b * BLOCK, b * BLOCK + BLOCK) >= MIN_FILL {
                    self.restart(b);
                    break;
                }
                b += 1;
            }
        }
        let mut steps = 0;
        while self.fb < due && steps < MAX_BLOCKS {
            let b = self.fb;
            self.fb += 1;
            let b0 = b * BLOCK;
            if self.in_intro(b0, b0 + BLOCK) {
                self.done.insert(b);
                self.processed.insert(b);
                if self.locked {
                    self.gap += 1;
                }
                continue;
            }
            if tl.count(b0, b0 + BLOCK) < MIN_FILL {
                self.gap += 1; // nije odslušano (preskočen deo): bez dokaza
                continue;
            }
            if self.gap >= GAP_RESTART && !self.c_blocks.is_empty() {
                self.restart(b);
                self.fb = b + 1;
            }
            self.gap = 0;
            if !self.evidence(tl, b0, b0 + BLOCK) {
                self.done.insert(b); // obrađen (bez dokaza) — da se ne bi tražio ponovo
                self.processed.insert(b);
                continue;
            }
            self.step(b, tl);
            steps += 1;
        }
        self.backlog = self.fb < due;
    }

    /// Primenjuje samopopravku (self-heal): menja pokvareni segment sve do trenutnog fronta
    /// (da plejer 90 s kasnije ne bi upao nazad u zastareli lookahead segment!) i centrira DP lanac.
    fn apply_heal(&mut self, heal_from_f: i64, hi_f: i64, new_off_ms: i64, reason: &str) {
        self.backtrace();
        let all = self.all_pieces();
        let front_f = hi_f.max(self.fb * BLOCK).max(heal_from_f + BLOCK);
        let mut kept = Self::cut(&all, heal_from_f, front_f);
        kept.push(Piece {
            lo: heal_from_f,
            hi: front_f,
            segs: vec![Seg { start_f: heal_from_f, offset_ms: new_off_ms, scale: self.scale }],
        });
        kept.sort_by_key(|p| p.lo);
        self.pieces = kept;
        let c = self.state_of(new_off_ms);
        let floor = if self.is_near_anchor(new_off_ms) { ANCHOR_PRIOR } else { JUMP };
        let nv = self.prior_around(c, floor);
        let resume_b = front_f / BLOCK;
        self.reset_chain(resume_b, nv, c as isize);
        self.offset_ms = new_off_ms;
        self.unhealthy_streak = 0;
        self.pending_far_off = None;
        self.last_healthy_hi_ms = 0;
        self.park_until_ms = 0;
        self.last_reason = reason.into();
        self.publish();
    }

    /// Stalni nadzornik zdravlja (watchdog): na svakih 30 s (ili 12 s ako sumnjamo na grešku)
    /// proverava da li trenutni pomak zaista odgovara govoru oko pozicije gledanja.
    /// - Ako je dobar (z >= 3.0): učvršćuje dokazano sidro filma i po potrebi fino poravnava (±1,5 s).
    /// - Ako je otišao out-of-sync (z < 2.2 uprkos dijalogu): ODMAH se samopopravlja na proveren
    ///   pomak (ili pokreće multi-scale oporavak uključujući povratak na 1.0× brzinu!).
    fn health_watchdog(&mut self, tl: &SpeechTimeline, pos_f: i64, heard_f: i64) -> bool {
        if !self.locked {
            return false;
        }
        let interval = if self.unhealthy_streak > 0 || self.restored { HEALTH_EVERY_BAD } else { HEALTH_EVERY_OK };
        if self.nblk - self.last_health_blk < interval {
            return false;
        }
        // Prozor centriran tako da obuhvati trenutnu reprodukciju + lookahead (što korisnik upravo sluša).
        let hi_f = heard_f.min((pos_f + 90 * 50).max(pos_f + 20 * 50));
        let lo_f = (hi_f - HEALTH_WIN_F).max(0);
        if hi_f - lo_f < HEALTH_MIN_FRAMES as i64 {
            return false;
        }
        let ssp = self.copy_masked(tl, lo_f, hi_f);
        let valid_n = ssp.iter().filter(|v| !v.is_nan()).count();
        if valid_n < HEALTH_MIN_FRAMES {
            return false;
        }
        self.last_health_blk = self.nblk;
        self.backtrace();
        self.publish();
        let cur_off = seg_at_f(&self.segs, pos_f)
            .or_else(|| seg_at_f(&self.segs, hi_f - 1))
            .map(|s| s.offset_ms)
            .unwrap_or(self.offset_ms);
        let cues_cur = subsync::cues_in_window(&self.speech_starts, &self.speech_ends, lo_f * F, hi_f * F, cur_off, self.scale);
        let Some((z, k)) = subsync::z_curve(&ssp, lo_f, &self.speech_starts, &self.speech_ends, DP_RANGE_MS, self.scale, 25 * 50) else {
            return false;
        };
        let Some((peak_off, z_peak, margin_peak)) = subsync::peak_of_curve(&z, k) else {
            return false;
        };
        let z_cur = subsync::z_at_offset(&z, k, cur_off, 4);

        // 1) Zdrava sinhronizacija: učvrsti dokazano sidro i eventualno fino utegni mali pomak (0,2–1,5 s).
        if z_cur >= 3.0 {
            self.unhealthy_streak = 0;
            self.restored = false;
            self.last_healthy_hi_ms = self.last_healthy_hi_ms.max(hi_f * F);
            if cues_cur >= 5 {
                self.reinforce_anchor(cur_off);
            }
            let diff = (peak_off - cur_off).abs();
            if (200..=1_500).contains(&diff) && z_peak >= 4.8 && margin_peak >= 2.8 && z_peak >= z_cur + 1.8 {
                let sup = subsync::support(&ssp, lo_f, &self.speech_starts, &self.speech_ends, peak_off, self.scale, DP_RANGE_MS);
                if sup >= 1.8 {
                    let heal_from = pos_f.max(lo_f);
                    self.apply_heal(heal_from, hi_f, peak_off, "fino poravnanje");
                    return true;
                }
            }
            return false;
        }

        // 2) Trenutni pomak NE poklapa govor (iako očekujemo dijalog) -> samopopravka!
        if z_cur < 2.2 && cues_cur >= 6 {
            self.unhealthy_streak = self.unhealthy_streak.saturating_add(1);
            let diff = (peak_off - cur_off).abs();
            if diff > MIN_SHIFT_MS {
                let far = diff > LARGE_OFF_MS;
                let is_anchor = self.is_near_anchor(peak_off);
                let cues_peak = subsync::cues_in_window(&self.speech_starts, &self.speech_ends, lo_f * F, hi_f * F, peak_off, self.scale);
                let (min_cues, min_z, min_margin, min_diff, min_sup) = if is_anchor {
                    (5usize, 3.8, 2.3, 2.0, 1.4)
                } else if far {
                    (10, 5.2, 3.4, 3.5, 2.2)
                } else {
                    (6, 4.4, 2.6, 2.5, 1.6)
                };
                if cues_peak >= min_cues && z_peak >= min_z && margin_peak >= min_margin && (z_peak - z_cur) >= min_diff {
                    let sup = subsync::support(&ssp, lo_f, &self.speech_starts, &self.speech_ends, peak_off, self.scale, DP_RANGE_MS);
                    if sup >= min_sup {
                        let heal_from = pos_f.min(lo_f + (hi_f - lo_f) / 3).max(0);
                        self.apply_heal(heal_from, hi_f, peak_off, if is_anchor { "povratak na sidro" } else { "samopopravka" });
                        if is_anchor {
                            self.reinforce_anchor(peak_off);
                        }
                        return true;
                    }
                }
            }
            // Ako 2 uzastopne provere ne nalaze rešenje na trenutnoj brzini -> probaj sve FPS brzine (uključujući 1.0)!
            if self.unhealthy_streak >= 2 {
                self.next_scale_tick = self.ticks;
                if self.scale_check(tl, pos_f, heard_f) {
                    self.unhealthy_streak = 0;
                    return true;
                }
            }
        }
        false
    }

    // ------------------------------------------------------------------ glavni poziv

    /// pos_ms: trenutna pozicija plejera; heard_ms: dokle je zvuk odslušan. Vraća događaj kad se
    /// titl prvi put zaključa ili se pomak na mestu gledanja promeni.
    pub fn update(&mut self, tl: &SpeechTimeline, pos_ms: i64, heard_ms: i64) -> Option<Event> {
        let ev = self.update_inner(tl, pos_ms, heard_ms);
        self.publish_shared();
        ev
    }

    fn update_inner(&mut self, tl: &SpeechTimeline, pos_ms: i64, heard_ms: i64) -> Option<Event> {
        let pos_f = pos_ms / F;
        let heard_f = heard_ms / F;
        let seeked = self.last_pos_f >= 0 && (pos_f < self.last_pos_f - 2 * 50 || pos_f > self.last_pos_f + 20 * 50);
        if seeked {
            self.park_until_ms = 0;
            self.last_healthy_hi_ms = 0;
        }
        self.last_pos_f = pos_f;
        self.ticks += 1;
        let was_locked = self.locked;

        self.advance(tl, pos_f, heard_f);
        if self.health_watchdog(tl, pos_f, heard_f) {
            self.advance(tl, pos_f, heard_f);
        }
        if (!self.locked
            || !self.confident
            || self.unhealthy_streak > 0
            || self.drifting()
            || self.scale_checks < SCALE_EARLY_CHECKS
            || (self.scale != 1.0 && self.scale_checks < SCALE_REFINE_CHECKS))
            && self.scale_check(tl, pos_f, heard_f)
        {
            self.advance(tl, pos_f, heard_f);
        }

        if !self.locked {
            self.park_until_ms = 0;
            self.status = if self.c_blocks.len() < 3 {
                crate::i18n::tr("listening to speech…", "slušam govor…")
            } else {
                crate::i18n::tr("checking…", "proveravam…")
            }
            .to_string();
            return None;
        }
        self.compact_chain();
        if !self.restored && self.fb > 0 {
            let keep_from_f = pos_f.min(self.fb * BLOCK).saturating_sub(TIMELINE_KEEP_BEHIND_F);
            if keep_from_f > 0 {
                tl.prune_before(keep_from_f);
            }
        }
        self.park_until_ms = self.compute_park_until_ms(pos_ms, heard_ms);
        self.backtrace();
        self.publish();
        let seg = seg_at_f(&self.segs, pos_f);
        let had_last = self.has_last_off;
        let p_off = self.last_off_ms;
        let p_scale = self.last_off_scale;
        match seg {
            Some(s) => {
                self.has_last_off = true;
                self.last_off_ms = s.offset_ms;
                self.last_off_scale = s.scale;
                self.offset_ms = s.offset_ms;
            }
            None => self.has_last_off = false,
        }
        if !was_locked {
            return Some(Event::Locked);
        }
        if let Some(s) = seg {
            if !seeked && had_last && ((s.offset_ms - p_off).abs() > MIN_SHIFT_MS || s.scale != p_scale) {
                return Some(Event::Switched);
            }
        }
        None
    }

    /// Izračunava do kog vremena videa (ms) druga mpv instanca za analizu može biti parkirana
    /// (0 = mora da radi). Parkira se tek kad je film dokazano usklađen i ima >= 110 s unapred
    /// obrađenog zvuka, a budi se 20 s pre kraja obrađenog dela (bez ikakve rupe u analizi).
    fn compute_park_until_ms(&self, pos_ms: i64, heard_ms: i64) -> i64 {
        let scale_ok = if self.scale == 1.0 {
            self.scale_checks >= 2
        } else {
            self.scale_checks >= SCALE_EARLY_CHECKS
        };
        if !self.locked
            || !self.confident
            || !self.ever_conf
            || self.restored
            || self.unhealthy_streak > 0
            || self.pending_far_off.is_some()
            || self.drifting()
            || !scale_ok
            || self.anchor_hits < 2
        {
            return 0;
        }
        if self.video_dur_ms > 0 && heard_ms >= self.video_dur_ms - 5_000 && self.last_healthy_hi_ms >= pos_ms {
            return self.video_dur_ms;
        }
        let processed_ms = self.fb * BLOCK * F;
        if heard_ms - pos_ms >= PARK_MIN_AHEAD_MS
            && processed_ms >= pos_ms + PARK_MIN_PROCESSED_AHEAD_MS
            && self.last_healthy_hi_ms >= pos_ms
        {
            (processed_ms.min(heard_ms) - PARK_WAKE_LEAD_MS).max(self.park_until_ms)
        } else if self.park_until_ms > pos_ms {
            self.park_until_ms
        } else {
            0
        }
    }

    /// Poslednja tri dela mape idu stalno na istu stranu (titl "beži" — druga brzina slike?).
    fn drifting(&self) -> bool {
        let l = &self.segs;
        if l.len() < 3 {
            return false;
        }
        let (a, b, c) = (l[l.len() - 3].offset_ms, l[l.len() - 2].offset_ms, l[l.len() - 1].offset_ms);
        (b > a && c > b) || (b < a && c < b)
    }

    /// Fizička provera brzine: titlovi pod skalom `sc` ne smeju da gurnu govor više od 2 min iza kraja filma.
    fn scale_plausible(&self, sc: f64, off_ms: i64, to_f: i64) -> bool {
        if sc == 1.0 {
            return true;
        }
        // 24.000 ↔ 23.976 fps (0.1% razlika): u prvih 20 min razlika je premala da bi se pouzdano
        // odvojila od 1.0 bez primetnog bežanja (drifting).
        if (sc - 1.0).abs() < 0.005 && to_f < 20 * 60 * 50 && !self.drifting() {
            return false;
        }
        if self.video_dur_ms > 600_000 {
            if let Some(&last_sub_ms) = self.speech_ends.last() {
                if last_sub_ms > 600_000 {
                    let mapped_end = last_sub_ms as f64 * sc + off_ms as f64;
                    if mapped_end > self.video_dur_ms as f64 + 120_000.0 {
                        return false;
                    }
                }
            }
        }
        true
    }

    // ------------------------------------------------------------------ druga brzina slike

    fn scale_check(&mut self, tl: &SpeechTimeline, pos_f: i64, heard_f: i64) -> bool {
        if self.ticks < self.next_scale_tick {
            return false;
        }
        let to = pos_f.max(heard_f) + 50;
        let sf = (to - 50 - SCALE_WINDOW_S * 50).max(0);
        let ssp = self.copy_masked(tl, sf, to);
        if (ssp.iter().filter(|v| !v.is_nan()).count() as i64) < SCALE_MIN_S * 50 {
            return false;
        }
        self.next_scale_tick = self.ticks + SCALE_EVERY;
        self.scale_checks += 1;
        let Some(sr) = subsync::solve_default(&ssp, sf, &self.speech_starts, &self.speech_ends, &TRACK_SCALES) else { return false };
        if sr.scale == self.scale || !sr.confident() {
            return false;
        }
        if !self.scale_plausible(sr.scale, sr.offset_ms, to) {
            return false;
        }
        // Uporedi sa trenutnom brzinom na istom prozoru (omogućava i POVRATAK na 1.0 ako je druga brzina bila greška!).
        let need_gain = if sr.scale == 1.0 {
            1.0
        } else if (sr.scale - 1.0).abs() < 0.005 {
            2.0
        } else {
            1.5
        };
        if let Some(now) = subsync::solve_default(&ssp, sf, &self.speech_starts, &self.speech_ends, &[self.scale]) {
            if sr.margin < now.margin + need_gain {
                return false;
            }
        }
        let cues = subsync::cues_in_window(&self.speech_starts, &self.speech_ends, sf * F, to * F, sr.offset_ms, sr.scale);
        if cues < 10 {
            return false;
        }
        let min_sup = if sr.scale == 1.0 { 1.6 } else { 2.0 };
        if subsync::support(&ssp, sf, &self.speech_starts, &self.speech_ends, sr.offset_ms, sr.scale, 90_000) < min_sup {
            return false;
        }
        // Natpisi se razvlače na nađenu brzinu, a putanja kreće iznova od početka proverenog dela.
        self.last_reason = format!("brzina {}", sr.scale);
        self.scale = sr.scale;
        self.build_masks(sr.scale);
        self.processed.clear();
        self.anchor_off_ms = Some(sr.offset_ms);
        self.anchor_hits = if sr.strong() { 2 } else { 1 };
        self.pending_far_off = None;
        self.unhealthy_streak = 0;
        self.last_healthy_hi_ms = 0;
        self.park_until_ms = 0;
        self.locked = true;
        self.status.clear();
        let b = sf / BLOCK;
        let c = self.state_of(sr.offset_ms);
        self.pieces = vec![Piece { lo: 0, hi: (b * BLOCK).max(1), segs: vec![Seg { start_f: 0, offset_ms: sr.offset_ms, scale: sr.scale }] }];
        let nv = self.prior_around(c, JUMP);
        self.reset_chain(b, nv, c as isize);
        self.publish();
        self.confident = sr.strong();
        true
    }

    // ------------------------------------------------------------------ pamćenje između gledanja

    /// Mapa za čuvanje (isti video + isti titl → sledeći put titl je odmah usklađen), kao tekst:
    /// "4|bitovi brzine|lo,hi,start,pomak,start,pomak…|lo,hi,…". None dok praćenje nije bilo pouzdano.
    pub fn export_state(&mut self) -> Option<String> {
        if !self.locked || !self.ever_conf {
            return None;
        }
        self.backtrace();
        let all = self.all_pieces();
        if all.is_empty() {
            return None;
        }
        let mut sb = format!("4|{:x}", self.scale.to_bits());
        for p in all {
            sb.push_str(&format!("|{},{}", p.lo, p.hi));
            for s in p.segs {
                sb.push_str(&format!(",{},{}", s.start_f, s.offset_ms));
            }
        }
        Some(sb)
    }

    /// Učitava zapamćenu mapu (pre prvog update()). Titl je odmah "zaključan" na zapamćen pomak.
    pub fn restore(&mut self, state: Option<&str>) -> bool {
        let Some(state) = state else { return false };
        if self.fb >= 0 || self.locked {
            return false;
        }
        let parts: Vec<&str> = state.split('|').collect();
        if parts.len() < 3 || parts[0] != "4" {
            return false;
        }
        let Ok(bits) = u64::from_str_radix(parts[1], 16) else { return false };
        let sc = f64::from_bits(bits);
        if !(sc > 0.9 && sc < 1.1) {
            return false;
        }
        let mut list: Vec<Piece> = vec![];
        for part in &parts[2..] {
            let n: Vec<&str> = part.split(',').collect();
            if n.len() < 4 || n.len() % 2 != 0 {
                return false;
            }
            let (Ok(lo), Ok(hi)) = (n[0].parse::<i32>(), n[1].parse::<i32>()) else { return false };
            let mut ss = vec![];
            let mut j = 2;
            while j < n.len() {
                let (Ok(st), Ok(off)) = (n[j].parse::<i32>(), n[j + 1].parse::<i64>()) else { return false };
                if off.abs() > DP_RANGE_MS {
                    return false;
                }
                ss.push(Seg { start_f: st as i64, offset_ms: off, scale: sc });
                j += 2;
            }
            let (lo, hi) = (lo as i64, hi as i64);
            if hi <= lo || list.last().map(|l| lo < l.hi).unwrap_or(false) {
                return false;
            }
            list.push(Piece { lo, hi, segs: ss });
        }
        if list.is_empty() {
            return false;
        }
        if sc != 1.0 {
            self.scale = sc;
            self.build_masks(sc);
        }
        self.pieces = list;
        self.locked = true;
        self.restored = true;
        self.status.clear();
        self.last_reason = crate::i18n::tr("saved map", "zapamćena mapa").into();
        self.publish();
        self.publish_shared();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_offset_change() {
        // govor sa natpisima; posle 6 min pomak se menja sa +1,0 s na +4,0 s (reklame)
        let mut rng = 777u64;
        let mut rnd = || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((rng >> 33) as f64) / (1u64 << 31) as f64
        };
        let frames: i64 = 50 * 60 * 12;
        let tl = SpeechTimeline::new();
        let (mut starts, mut ends) = (vec![], vec![]);
        let mut speech = vec![-6.0f32; frames as usize];
        let mut t = 100i64;
        while t < frames - 400 {
            let len = 60 + (rnd() * 150.0) as i64;
            for f in t..(t + len).min(frames) {
                speech[f as usize] = (-2.0 + rnd() * 1.5 - if (f / 9) % 2 == 0 { 1.2 } else { 0.0 }) as f32;
            }
            let off = if t < 50 * 360 { 1000 } else { 4000 };
            starts.push(t * 20 - off);
            ends.push((t + len) * 20 - off);
            t += len + 40 + (rnd() * 200.0) as i64;
        }
        for (f, v) in speech.iter().enumerate() {
            tl.put(f as i64, *v);
        }
        let mut tr = SyncTracker::new(starts, ends);
        let mut ev = vec![];
        for s in (0..=frames * 20).step_by(1000) {
            if let Some(e) = tr.update(&tl, s as i64, frames * 20) {
                ev.push(e);
            }
        }
        assert!(tr.locked);
        let early = tr.seg_at(200_000).unwrap().offset_ms;
        let late = tr.seg_at(600_000).unwrap().offset_ms;
        assert!((early - 1000).abs() <= 40, "early {early}");
        assert!((late - 4000).abs() <= 40, "late {late}");
        let st = tr.export_state().unwrap();
        let mut t2 = SyncTracker::new(tr.starts().to_vec(), tr.ends().to_vec());
        assert!(t2.restore(Some(&st)));
        assert_eq!(t2.seg_at(600_000).unwrap().offset_ms, late);
    }

    /// Sopranos scenario: 95 s glasne pevane špice na početku bez titlova, pa pravi dijalog od 95 s
    /// nadalje (stvarni pomak +600 ms). Sa poznatim opsegom uvoda (čak i kad stigne naknadno) i
    /// BEZ poznatog opsega uvoda ne sme da se zaključa na lažnih ±60 s!
    #[test]
    fn sopranos_intro_never_locks_60s() {
        let mut rng = 424242u64;
        let mut rnd = || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((rng >> 33) as f64) / (1u64 << 31) as f64
        };
        let frames: i64 = 50 * 320; // 320 s
        let intro_end_f: i64 = 50 * 95; // 95 s špica
        let tl = SpeechTimeline::new();
        let mut speech = vec![-6.0f32; frames as usize];
        // 0..5 s: tišina (HBO logo), 5..95 s: glasna pevana špica sa ritmom
        for f in (50 * 5)..intro_end_f {
            let beat = if (f / 25) % 2 == 0 { 0.4 } else { -0.3 };
            speech[f as usize] = (-1.6 + beat + rnd() * 0.8) as f32;
        }
        // 95..310 s: stvarni dijalog sa pomakom +600 ms
        let (mut starts, mut ends) = (vec![], vec![]);
        let mut t = intro_end_f + 40;
        while t < frames - 300 {
            let len = 55 + (rnd() * 140.0) as i64;
            for f in t..(t + len).min(frames) {
                speech[f as usize] = (-2.0 + rnd() * 1.4 - if (f / 9) % 2 == 0 { 1.1 } else { 0.0 }) as f32;
            }
            starts.push(t * 20 - 600);
            ends.push((t + len) * 20 - 600);
            t += len + 45 + (rnd() * 180.0) as i64;
        }
        for (f, v) in speech.iter().enumerate() {
            tl.put(f as i64, *v);
        }

        // 1) Bez ikakvog intro_range (npr. offline / Privacy mode / nepoznata serija)
        let mut tr = SyncTracker::new(starts.clone(), ends.clone());
        for s in (0..=280_000).step_by(1000) {
            let heard = (s + 40_000).min(frames * 20);
            tr.update(&tl, s, heard);
            if heard <= 95_000 && tr.locked {
                panic!("Lažno zaključavanje dok se čula samo špica (heard={heard} ms): offset={} ms", tr.offset_ms);
            }
            if tr.locked {
                assert!((tr.offset_ms - 600).abs() <= 500, "lažni pomak na {s} ms: {} ms", tr.offset_ms);
            }
        }
        assert!(tr.locked, "mora da se zaključa kad krene dijalog");
        let off = tr.seg_at(240_000).unwrap().offset_ms;
        assert!((off - 600).abs() <= 150, "pogrešan pomak bez intro_range: {off} ms");

        // 2) Sa naknadno prispelim intro_range (npr. TheIntroDB stigao posle 12 s)
        let mut tr2 = SyncTracker::new(starts, ends);
        for s in (0..=280_000).step_by(1000) {
            if s == 12_000 {
                tr2.set_intro_range(Some((0, 95_000)));
            }
            tr2.update(&tl, s, (s + 40_000).min(frames * 20));
        }
        assert!(tr2.locked);
        let off2 = tr2.seg_at(240_000).unwrap().offset_ms;
        assert!((off2 - 600).abs() <= 150, "pogrešan pomak sa intro_range: {off2} ms");
    }

    /// Stvaran pomak od +55 s (npr. verzija bez "Previously on...") i dalje mora da se prepozna!
    #[test]
    fn real_large_offset_still_locks() {
        let mut rng = 999111u64;
        let mut rnd = || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((rng >> 33) as f64) / (1u64 << 31) as f64
        };
        let frames: i64 = 50 * 240;
        let tl = SpeechTimeline::new();
        let mut speech = vec![-6.0f32; frames as usize];
        let (mut starts, mut ends) = (vec![], vec![]);
        let mut t = 50 * 65; // govor počinje na 65 s, titlovi na 10 s -> stvarni pomak +55 s
        while t < frames - 200 {
            let len = 60 + (rnd() * 140.0) as i64;
            for f in t..(t + len).min(frames) {
                speech[f as usize] = (-2.0 + rnd() * 1.4 - if (f / 9) % 2 == 0 { 1.1 } else { 0.0 }) as f32;
            }
            starts.push(t * 20 - 55_000);
            ends.push((t + len) * 20 - 55_000);
            t += len + 45 + (rnd() * 170.0) as i64;
        }
        for (f, v) in speech.iter().enumerate() {
            tl.put(f as i64, *v);
        }
        let mut tr = SyncTracker::new(starts, ends);
        for s in (65_000..=220_000).step_by(1000) {
            tr.update(&tl, s, (s + 40_000).min(frames * 20));
        }
        assert!(tr.locked, "stvarni veliki pomak od +55 s mora da se zaključa");
        let off = tr.seg_at(200_000).unwrap().offset_ms;
        assert!((off - 55_000).abs() <= 200, "očekivano +55000 ms, dobijeno {off} ms");
    }

    /// Cold-open scenario (npr. Georgie & Mandy's First Marriage S1E1): uvodna špica je na 60..90 s,
    /// a tek je odslušano 2 s (~93 okvira) na početku epizode -> copy_masked ne sme da paniči!
    #[test]
    fn cold_open_intro_after_heard_does_not_panic() {
        let tl = SpeechTimeline::new();
        for f in 0..93 {
            tl.put(f, -2.5);
        }
        let mut tr = SyncTracker::new(vec![1_000, 5_000, 100_000], vec![3_000, 8_000, 104_000]);
        tr.set_intro_range(Some((60_000, 90_000)));
        // copy_masked sa kratkim prozorom daleko pre intro_range (lo = 2900 > len = 93)
        let masked = tr.copy_masked(&tl, 0, 93);
        assert_eq!(masked.len(), 93);
        assert!(masked.iter().all(|v| !v.is_nan()));
        // i potpuni update tokom prvih 5 s ne sme da paniči
        for s in (0..=5_000).step_by(500) {
            let _ = tr.update(&tl, s, 1_860);
        }
    }

    fn gen_dialogue(
        rng: &mut u64,
        speech: &mut [f32],
        base_f: i64,
        from_f: i64,
        to_f: i64,
        offset_ms: i64,
        scale: f64,
        starts: &mut Vec<i64>,
        ends: &mut Vec<i64>,
    ) {
        let mut rnd = || {
            *rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((*rng >> 33) as f64) / (1u64 << 31) as f64
        };
        let mut t = from_f;
        while t < to_f - 250 {
            let len = 55 + (rnd() * 145.0) as i64;
            let end_f = (t + len).min(to_f);
            for f in t..end_f {
                let idx = (f - base_f) as usize;
                if idx < speech.len() {
                    speech[idx] = (-2.0 + rnd() * 1.4 - if (f / 9) % 2 == 0 { 1.1 } else { 0.0 }) as f32;
                }
            }
            let s_ms = (((t * 20 - offset_ms) as f64) / scale).round() as i64;
            let e_ms = (((end_f * 20 - offset_ms) as f64) / scale).round() as i64;
            if s_ms >= 0 && e_ms > s_ms {
                starts.push(s_ms);
                ends.push(e_ms);
            }
            t += len + 45 + (rnd() * 160.0) as i64;
        }
    }

    /// Dug film (3h+): 16-minutni isečak na ~2h u filmu sa pravim pomakom +1760 ms,
    /// pa 2,5-minutna glasna akciona/muzička scena bez dijaloga (+ kratka rupa u zvuku),
    /// dok je 64 s ranije bio gust dijalog -> NE SME da skoči na -64 s niti da napravi 1-blok petlju!
    #[test]
    fn long_movie_loud_action_gap_never_hijacks_60s() {
        let mut rng = 19121997u64;
        let base_f: i64 = 50 * 60 * 114; // 01:54:00
        let total_f: i64 = 50 * 60 * 16; // 16 minuta (01:54 .. 02:10)
        let mut speech = vec![-6.0f32; total_f as usize];
        let (mut starts, mut ends) = (vec![], vec![]);
        let true_off = 1760i64;

        // 01:54 .. 02:02 (8 min): gust dijalog na +1760 ms
        gen_dialogue(&mut rng, &mut speech, base_f, base_f + 100, base_f + 50 * 480, true_off, 1.0, &mut starts, &mut ends);

        // 02:02 .. 02:04:30 (150 s): glasna akciona / muzička scena bez dijaloga
        for f in (50 * 480)..(50 * 630) {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let r = ((rng >> 33) as f64) / (1u64 << 31) as f64;
            let swell = if (f / 40) % 2 == 0 { 0.5 } else { -0.2 };
            speech[f as usize] = (-1.7 + swell + r * 0.9) as f32;
        }
        // Simuliraj i kratku rupu (seek / buffer glitch) na granici scene
        for f in (50 * 475)..(50 * 479) {
            speech[f as usize] = f32::NAN;
        }

        // 02:04:30 .. 02:10 (5.5 min): dijalog se nastavlja na +1760 ms
        gen_dialogue(&mut rng, &mut speech, base_f, base_f + 50 * 630, base_f + total_f - 100, true_off, 1.0, &mut starts, &mut ends);

        let tl = SpeechTimeline::new();
        for (i, &v) in speech.iter().enumerate() {
            if !v.is_nan() {
                tl.put(base_f + i as i64, v);
            }
        }

        let mut tr = SyncTracker::new(starts, ends);
        tr.set_duration_ms(11_689_685); // 3h 14m 49s
        let start_ms = base_f * 20;
        let end_ms = (base_f + total_f) * 20;
        for s in (start_ms..=end_ms).step_by(1000) {
            let heard = (s + 150_000).min(end_ms);
            tr.update(&tl, s, heard);
            if tr.locked {
                assert!(
                    (tr.offset_ms - true_off).abs() <= 400,
                    "Lažni skok tokom akcione scene na {} s: {} ms (očekivano +{} ms, scale={}, reason={}, anchor={:?}/{}, segs={:?})",
                    (s - start_ms) / 1000,
                    tr.offset_ms,
                    true_off,
                    tr.scale,
                    tr.last_reason,
                    tr.anchor_off_ms,
                    tr.anchor_hits,
                    tr.segs
                );
            }
        }
        assert!(tr.locked);
        assert!(tr.has_proven_anchor(), "mora da izgradi dokazano sidro filma");
        let after = tr.seg_at(start_ms + 750_000).unwrap().offset_ms;
        assert!((after - true_off).abs() <= 120, "pomak posle akcione scene: {after} ms");
    }

    /// Samopopravljanje (self-heal): ako je tracker zaključan na potpuno pogrešnom pomaku (-63960 ms),
    /// Health Watchdog mora brzo da prepozna da je out-of-sync i sam vrati na +1760 ms!
    #[test]
    fn self_heals_from_corrupted_offset_fast() {
        let mut rng = 555777u64;
        let frames: i64 = 50 * 60 * 6; // 6 min
        let mut speech = vec![-6.0f32; frames as usize];
        let (mut starts, mut ends) = (vec![], vec![]);
        let true_off = 1760i64;
        gen_dialogue(&mut rng, &mut speech, 0, 100, frames - 200, true_off, 1.0, &mut starts, &mut ends);

        let tl = SpeechTimeline::new();
        for (i, &v) in speech.iter().enumerate() {
            tl.put(i as i64, v);
        }

        // Veštački učitaj pokvarenu v4 mapu zaglavljenu na -63960 ms
        let mut tr = SyncTracker::new(starts, ends);
        let corrupted = format!("4|{:x}|0,1000,0,-63960", 1.0f64.to_bits());
        assert!(tr.restore(Some(&corrupted)));
        assert_eq!(tr.seg_at(10_000).unwrap().offset_ms, -63960);

        let mut healed_at: Option<i64> = None;
        for s in (20_000..=300_000).step_by(1000) {
            let heard = (s + 120_000).min(frames * 20);
            tr.update(&tl, s, heard);
            if (tr.offset_ms - true_off).abs() <= 150 {
                healed_at = Some(s);
                break;
            }
        }
        let at = healed_at.expect("watchdog mora sam da prepozna out-of-sync i popravi pomak!");
        assert!(at <= 80_000, "samopopravka je trajala predugo: {at} ms");
    }

    /// Bi-direkcioni oporavak FPS brzine + fizička provera trajanja filma:
    /// 1) 25/23.976 se odbija ako titl traje 03:11:35 a film 03:14:50 (prelazi kraj filma za 5 min!).
    /// 2) Ako je tracker greškom bio na 25/23.976 dok je pravi titl 1.0×, sam se vraća na 1.0×!
    #[test]
    fn self_heals_from_wrong_fps_scale_back_to_1x() {
        let mut rng = 888333u64;
        let frames: i64 = 50 * 60 * 7; // 7 min
        let mut speech = vec![-6.0f32; frames as usize];
        let (mut starts, mut ends) = (vec![], vec![]);
        gen_dialogue(&mut rng, &mut speech, 0, 100, frames - 200, 1000, 1.0, &mut starts, &mut ends);
        // Dodaj krajnji govor pred kraj 3h 14m filma (03:11:35)
        starts.push(11_490_000);
        ends.push(11_495_000);

        let tl = SpeechTimeline::new();
        for (i, &v) in speech.iter().enumerate() {
            tl.put(i as i64, v);
        }

        let mut tr = SyncTracker::new(starts, ends);
        tr.set_duration_ms(11_689_685);
        // 25/23.976 bi gurnuo 03:11:35 na 03:19:46 (> 03:14:50 + 2 min) -> nemoguće!
        assert!(!tr.scale_plausible(25.0 / 23.976, 1000, 50 * 300));
        assert!(tr.scale_plausible(1.0, 1000, 50 * 300));

        // Veštački pokreni sa pogrešnom brzinom 25/23.976 -> mora da se vrati na 1.0×!
        let bad_scale = format!("4|{:x}|0,1000,0,1000", (25.0f64 / 23.976).to_bits());
        assert!(tr.restore(Some(&bad_scale)));
        assert!((tr.scale - 25.0 / 23.976).abs() < 1e-6);

        for s in (10_000..=360_000).step_by(1000) {
            let heard = (s + 150_000).min(frames * 20);
            tr.update(&tl, s, heard);
        }
        assert_eq!(tr.scale, 1.0, "mora da se vrati sa pogrešne 25/23.976 brzine nazad na 1.0×!");
        let off = tr.seg_at(300_000).unwrap().offset_ms;
        assert!((off - 1000).abs() <= 150, "pomak posle povratka na 1.0×: {off} ms");
    }

    /// Stvaran veliki rez usred filma (+1 s -> +23 s, npr. Extended vs Theatrical scena od 22 s):
    /// čak i posle dokazanog sidra na +1 s, pravi rez se mora prepoznati i ispraviti!
    #[test]
    fn tracks_real_large_mid_movie_cut() {
        let mut rng = 314159u64;
        let frames: i64 = 50 * 60 * 14; // 14 min
        let cut_f: i64 = 50 * 60 * 7; // rez na 7:00
        let mut speech = vec![-6.0f32; frames as usize];
        let (mut starts, mut ends) = (vec![], vec![]);
        gen_dialogue(&mut rng, &mut speech, 0, 100, cut_f - 50, 1000, 1.0, &mut starts, &mut ends);
        gen_dialogue(&mut rng, &mut speech, 0, cut_f + 50, frames - 200, 23_000, 1.0, &mut starts, &mut ends);

        let tl = SpeechTimeline::new();
        for (i, &v) in speech.iter().enumerate() {
            tl.put(i as i64, v);
        }

        let mut tr = SyncTracker::new(starts, ends);
        for s in (0..=frames * 20).step_by(1000) {
            let heard = (s + 150_000).min(frames * 20);
            tr.update(&tl, s, heard);
        }
        assert!(tr.locked);
        let before = tr.seg_at(300_000).unwrap().offset_ms;
        let after = tr.seg_at(720_000).unwrap().offset_ms;
        assert!((before - 1000).abs() <= 120, "pre reza: {before} ms");
        assert!((after - 23_000).abs() <= 150, "posle reza od +22 s: {after} ms");
    }

    /// Ponovljeni skokovi napred-nazad po već obrađenom filmu ne smeju da prave 1-blok restart petlju!
    #[test]
    fn no_restart_thrashing_on_backward_seeks() {
        let mut rng = 271828u64;
        let frames: i64 = 50 * 60 * 8;
        let mut speech = vec![-6.0f32; frames as usize];
        let (mut starts, mut ends) = (vec![], vec![]);
        gen_dialogue(&mut rng, &mut speech, 0, 100, frames - 200, 1500, 1.0, &mut starts, &mut ends);

        let tl = SpeechTimeline::new();
        for (i, &v) in speech.iter().enumerate() {
            tl.put(i as i64, v);
        }

        let mut tr = SyncTracker::new(starts, ends);
        for s in (0..=300_000).step_by(1000) {
            tr.update(&tl, s, (s + 150_000).min(frames * 20));
        }
        // Premotaj unazad više puta kroz već obrađene delove
        for pos in [120_000, 121_000, 122_000, 60_000, 61_000, 240_000, 241_000] {
            tr.update(&tl, pos, frames * 20);
        }
        assert!(tr.locked);
        assert!(tr.segment_count() <= 2, "previše usitnjenih segmenata: {}", tr.segment_count());
        assert!((tr.seg_at(240_000).unwrap().offset_ms - 1500).abs() <= 100);
    }

    /// Dug film 25fps -> 23.976fps na ~2h u filmu:
    /// pronalazi brzinu 25/23.976 + pomak +1760 ms i ostaje stabilan kroz 2,5-minutnu akcionu scenu!
    #[test]
    fn long_movie_25fps_to_23976_stays_locked_through_action() {
        let mut rng = 19971912u64;
        let sc = 25.0 / 23.976;
        let base_f: i64 = 50 * 60 * 114; // 01:54:00
        let total_f: i64 = 50 * 60 * 14; // 14 min
        let mut speech = vec![-6.0f32; total_f as usize];
        let (mut starts, mut ends) = (vec![], vec![]);
        let true_off = 1760i64;

        gen_dialogue(&mut rng, &mut speech, base_f, base_f + 100, base_f + 50 * 420, true_off, sc, &mut starts, &mut ends);
        for f in (50 * 420)..(50 * 570) {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let r = ((rng >> 33) as f64) / (1u64 << 31) as f64;
            speech[f as usize] = (-1.6 + r * 1.0) as f32;
        }
        gen_dialogue(&mut rng, &mut speech, base_f, base_f + 50 * 570, base_f + total_f - 100, true_off, sc, &mut starts, &mut ends);
        // 25fps titl završava na 03:03:45 (što * 25/23.976 = 03:11:35 <= 03:14:50)
        starts.push(11_020_000);
        ends.push(11_025_000);

        let tl = SpeechTimeline::new();
        for (i, &v) in speech.iter().enumerate() {
            tl.put(base_f + i as i64, v);
        }

        let mut tr = SyncTracker::new(starts, ends);
        tr.set_duration_ms(11_689_685);
        let start_ms = base_f * 20;
        let end_ms = (base_f + total_f) * 20;
        for s in (start_ms..=end_ms).step_by(1000) {
            let heard = (s + 150_000).min(end_ms);
            tr.update(&tl, s, heard);
            if tr.locked && (tr.scale - sc).abs() < 1e-4 {
                assert!(
                    (tr.offset_ms - true_off).abs() <= 400,
                    "Lažni skok u 25fps dugom filmu na {} s: {} ms",
                    (s - start_ms) / 1000,
                    tr.offset_ms
                );
            }
        }
        assert!(tr.locked);
        assert!((tr.scale - sc).abs() < 1e-4, "očekivana brzina 25/23.976, dobijeno {}", tr.scale);
        let after = tr.seg_at(start_ms + 720_000).unwrap().offset_ms;
        assert!((after - true_off).abs() <= 150, "pomak posle akcione scene: {after} ms");
    }

    /// Dug film (30 min) sa rezom na 20:00: proverava da:
    /// 1) `c_stay` lanac nikad ne prelazi CHAIN_COMPACT_AT (zaleđuje stari deo u `pieces`),
    /// 2) `SpeechTimeline` oslobađa stare blokove iza pozicije gledanja (dok `filled() > 0`),
    /// 3) pametno parkiranje se aktivira kad je sidro dokazano, budi se na `on_seek()`, i
    /// 4) sa simuliranim parkiranjem (analiza radi samo kad `s >= park_until_ms`) i dalje bez rupe
    ///    hvata rez na 20:00 i pamti tačan pomak na 5:00 u zamrznutom `pieces` delu!
    #[test]
    fn compacts_long_chain_and_parks_cleanly_then_wakes_on_seek_and_cut() {
        let mut rng = 20261230u64;
        let frames: i64 = 50 * 60 * 30; // 30 min
        let cut_f: i64 = 50 * 60 * 20; // rez na 20:00 (+1.2 s -> +24.2 s)
        let mut speech = vec![-6.0f32; frames as usize];
        let (mut starts, mut ends) = (vec![], vec![]);
        gen_dialogue(&mut rng, &mut speech, 0, 100, cut_f - 100, 1_200, 1.0, &mut starts, &mut ends);
        gen_dialogue(&mut rng, &mut speech, 0, cut_f + 100, frames - 200, 24_200, 1.0, &mut starts, &mut ends);

        let tl = SpeechTimeline::new();
        let mut fed_f: i64 = 0;
        let mut tr = SyncTracker::new(starts, ends);
        tr.set_duration_ms(frames * 20);

        let mut ever_parked = false;
        let mut max_chain = 0usize;
        let mut seek_tested = false;
        let mut chunks_at_18m = usize::MAX;

        for s in (0..=28 * 60 * 1000).step_by(1000) {
            // Simuliraj AudioAnalyzer: dekodira do s + 150 s samo kad NIJE parkiran!
            if tr.park_until_ms <= 0 || s >= tr.park_until_ms {
                let target_f = ((s + 150_000) / 20).min(frames);
                while fed_f < target_f {
                    tl.put(fed_f, speech[fed_f as usize]);
                    fed_f += 1;
                }
            }
            let heard_ms = (fed_f * 20 - 1_000).max(0);
            tr.update(&tl, s, heard_ms);
            max_chain = max_chain.max(tr.c_blocks.len());

            if s < 19 * 60 * 1000 && tr.park_until_ms > s + 30_000 {
                ever_parked = true;
                if !seek_tested && s >= 12 * 60 * 1000 {
                    seek_tested = true;
                    tr.on_seek();
                    assert_eq!(tr.park_until_ms, 0, "on_seek mora odmah probuditi parkiranu analizu");
                }
            }
            if s == 18 * 60 * 1000 {
                chunks_at_18m = tl.chunk_count();
                assert!(tl.filled() > 0, "filled() ne sme pasti na 0 posle oslobađanja starih blokova");
            }
        }

        assert!(max_chain <= CHAIN_COMPACT_AT, "DP lanac nije komprimovan: {max_chain} > {CHAIN_COMPACT_AT}");
        assert!(chunks_at_18m <= 12, "SpeechTimeline nije oslobodio stare 60 s blokove: {chunks_at_18m}");
        assert!(ever_parked, "pametno parkiranje se nikad nije uključilo tokom 19 min stabilnog filma");
        assert!(seek_tested, "test buđenja na seek nije pokrenut");
        let early = tr.seg_at(5 * 60 * 1000).unwrap().offset_ms;
        let late = tr.seg_at(26 * 60 * 1000).unwrap().offset_ms;
        assert!((early - 1_200).abs() <= 150, "zamrznuti rani segment na 5:00 pokvaren: {early}");
        assert!((late - 24_200).abs() <= 200, "rez na 20:00 nije uhvaćen posle parkiranja: {late}");
    }
}

#[cfg(test)]
mod xcheck {
    use super::*;
    /// Ispisuje mapu za poređenje sa synctracker.py (isti sintetički podaci).
    #[test]
    fn print_state() {
        let mut rng = 777u64;
        let mut rnd = || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((rng >> 33) as f64) / (1u64 << 31) as f64
        };
        let frames: i64 = 50 * 60 * 12;
        let tl = SpeechTimeline::new();
        let (mut starts, mut ends) = (vec![], vec![]);
        let mut speech = vec![-6.0f32; frames as usize];
        let mut t = 100i64;
        while t < frames - 400 {
            let len = 60 + (rnd() * 150.0) as i64;
            for f in t..(t + len).min(frames) {
                speech[f as usize] = (-2.0 + rnd() * 1.5 - if (f / 9) % 2 == 0 { 1.2 } else { 0.0 }) as f32;
            }
            let off = if t < 50 * 360 { 1000 } else { 4000 };
            starts.push(t * 20 - off);
            ends.push((t + len) * 20 - off);
            t += len + 40 + (rnd() * 200.0) as i64;
        }
        for (f, v) in speech.iter().enumerate() {
            tl.put(f as i64, *v);
        }
        let mut tr = SyncTracker::new(starts, ends);
        let mut ev = vec![];
        for s in (0..=frames * 20).step_by(1000) {
            if let Some(e) = tr.update(&tl, s, (s + 150_000).min(frames * 20)) {
                ev.push((s, e));
            }
        }
        eprintln!("RUST_STATE {}", tr.export_state().unwrap_or_default());
        eprintln!("RUST_EVENTS {:?}", ev);
    }
}
