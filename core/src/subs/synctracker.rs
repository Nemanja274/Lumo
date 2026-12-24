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
const GAP_JUMP: f64 = 12.0;
const GAP_RESTART: i64 = 15;
const RAMP: f64 = 0.5;
const MIN_FILL: usize = 90;
const LOOKBACK: i64 = 150;
const MAX_BLOCKS: i64 = 100;
const NEAR: i64 = 50;
const BOUND_WINDOW_MS: i64 = 30_000;
// druga brzina slike
const SCALE_EVERY: i64 = 30;
const TRACK_SCALES: [f64; 5] = [1.0, 25.0 / 23.976, 23.976 / 25.0, 25.0 / 24.0, 24.0 / 25.0];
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
const VERIFY_COOLDOWN_BLK: i64 = 5;
const BLK_MASK_CAP: f64 = 5.5;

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
        };
        t.build_masks(1.0);
        t.set_prior();
        t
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

    /// Jedan blok: V'(d) = dokaz(d) + max(V(d), max V − cena skoka).
    fn step(&mut self, b: i64, tl: &SpeechTimeline) {
        let dim = self.dim;
        let m = argmax(&self.v);
        let vm = self.v[m];
        let jv = vm - JUMP;
        let jn = vm - JUMP_NEAR;
        let lo = m.saturating_sub(NEAR_RANGE as usize);
        let hi = dim.min(m + NEAR_RANGE as usize + 1);
        let mut st = vec![0u64; dim.div_ceil(64)];
        for i in 0..dim {
            let floor = if i >= lo && i < hi { jn } else { jv };
            let x = self.v[i];
            if x >= floor {
                st[i >> 6] |= 1u64 << (i & 63);
                self.v[i] = x + self.blk[i];
            } else {
                self.v[i] = floor + self.blk[i];
            }
        }
        self.c_blocks.push(b);
        self.c_stay.push(st);
        self.c_from.push(m);
        self.done.insert(b);
        self.nblk += 1;
        self.choose_end(tl, b);
    }

    /// Unakrsna provera velikog pomaka (> ±8 s) na prozoru bez špice: obe polovine govora moraju
    /// nezavisno da potvrde isti pomak (štiti od lažnih ±60 s zaključavanja tokom pevane špice).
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
                    let allow = if far {
                        match self.verify_large_offset(tl, (b + 1) * BLOCK, cand_off) {
                            Verify::Confirmed => true,
                            Verify::Rejected => {
                                // Ne dozvoli da špica/muzika posle uvoda odvuče već zaključan titl na ±60 s.
                                let lo = bi.saturating_sub(NEAR as usize);
                                let hi = self.dim.min(bi + NEAR as usize + 1);
                                let cap = self.v[e];
                                for x in &mut self.v[lo..hi] {
                                    if *x > cap {
                                        *x = cap;
                                    }
                                }
                                false
                            }
                            Verify::NeedMoreAudio | Verify::Cooldown => false,
                        }
                    } else {
                        true
                    };
                    if allow {
                        self.end = bi as isize;
                        self.fit.clear();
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
    /// koji je važio na tom mestu je polazni.
    fn restart(&mut self, b: i64) {
        if self.locked {
            self.backtrace();
            self.pieces = self.all_pieces();
            self.c_blocks.clear();
            self.publish();
            let c = seg_at_f(&self.segs, b * BLOCK).map(|s| self.state_of(s.offset_ms)).unwrap_or(self.k as usize);
            let nv = self.prior_around(c, GAP_JUMP);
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
                let c = seg_at_f(&self.segs, pos_f).map(|s| self.state_of(s.offset_ms)).unwrap_or(self.k as usize);
                self.v = self.prior_around(c, GAP_JUMP);
                self.end = c as isize;
            }
        } else {
            // zvuk koji je stigao IZA fronta lanca (skok unazad u deo koji ovaj lanac nije obradio)
            let mut b = (pb - 4).max(0);
            let hi = (pb + 1).min(self.fb.min(due));
            while b < hi {
                if !self.done.contains(&b) && tl.count(b * BLOCK, b * BLOCK + BLOCK) >= MIN_FILL {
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
                continue;
            }
            self.step(b, tl);
            steps += 1;
        }
        self.backlog = self.fb < due;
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
        self.last_pos_f = pos_f;
        self.ticks += 1;
        let was_locked = self.locked;

        self.advance(tl, pos_f, heard_f);
        if (!self.locked
            || !self.confident
            || self.drifting()
            || self.scale_checks < SCALE_EARLY_CHECKS
            || (self.scale != 1.0 && self.scale_checks < SCALE_REFINE_CHECKS))
            && self.scale_check(tl, pos_f, heard_f)
        {
            self.advance(tl, pos_f, heard_f);
        }

        if !self.locked {
            self.status = if self.c_blocks.len() < 3 {
            crate::i18n::tr("listening to speech…", "slušam govor…")
        } else {
            crate::i18n::tr("checking…", "proveravam…")
        }
        .to_string();
            return None;
        }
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

    /// Poslednja tri dela mape idu stalno na istu stranu (titl "beži" — druga brzina slike?).
    fn drifting(&self) -> bool {
        let l = &self.segs;
        if l.len() < 3 {
            return false;
        }
        let (a, b, c) = (l[l.len() - 3].offset_ms, l[l.len() - 2].offset_ms, l[l.len() - 1].offset_ms);
        (b > a && c > b) || (b < a && c < b)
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
        if sr.scale == 1.0 || sr.scale == self.scale || !sr.confident() {
            return false;
        }
        if self.scale != 1.0 {
            // već je nađena druga brzina: bliska se menja samo uz jasno bolje poklapanje
            if let Some(now) = subsync::solve_default(&ssp, sf, &self.speech_starts, &self.speech_ends, &[self.scale]) {
                if sr.margin < now.margin + 1.0 {
                    return false;
                }
            }
        }
        if subsync::support(&ssp, sf, &self.speech_starts, &self.speech_ends, sr.offset_ms, sr.scale, 90_000) < subsync::MIN_SUPPORT {
            return false;
        }
        // Natpisi se razvlače na nađenu brzinu, a putanja kreće iznova od početka proverenog dela.
        self.last_reason = format!("brzina {}", sr.scale);
        self.scale = sr.scale;
        self.build_masks(sr.scale);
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
    /// "1|bitovi brzine|lo,hi,start,pomak,start,pomak…|lo,hi,…". None dok praćenje nije bilo pouzdano.
    pub fn export_state(&mut self) -> Option<String> {
        if !self.locked || !self.ever_conf {
            return None;
        }
        self.backtrace();
        let all = self.all_pieces();
        if all.is_empty() {
            return None;
        }
        let mut sb = format!("2|{:x}", self.scale.to_bits());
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
        if parts.len() < 3 || parts[0] != "2" {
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
