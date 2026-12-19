//! Automatsko prepoznavanje uvoda (špice) serije iz zvuka (port Intro.kt / intro.py) — kao Plex /
//! Jellyfin "Intro Skipper", ali uživo dok se gleda:
//!
//!  1. Audio otisak: zvuk → mono 8 kHz → spektar (256 ms, korak 32 ms) → 33 opsega 300–2000 Hz →
//!     32 bita po okviru (znak razlike susednih opsega, pa razlike te razlike kroz vreme).
//!  2. Otkrivanje: snimak prvih 10 min epizode se poredi sa snimcima ranije gledanih epizoda iste
//!     serije. Najduži zajednički deo (≥ 15 s) je uvod.
//!  3. Potpis: otisak pronađenog uvoda. U svakoj sledećoj epizodi uvod se prepozna ~2,5 s posle
//!     početka, sa tačnim početkom i krajem.

use realfft::num_complex::Complex;
use realfft::RealFftPlanner;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

pub mod params {
    pub const FS: i64 = 8000;
    pub const N: usize = 2048;
    pub const HOP: i64 = 256;
    pub const Q: usize = 6;
    pub const BANDS: usize = 33;
    pub const LO_HZ: f64 = 300.0;
    pub const HI_HZ: f64 = 2000.0;
    /// Snima se i poredi prvih 10 min epizode (u okvirima od 32 ms).
    pub const REC_FRAMES: usize = 18_750;
    /// Okvir sa razlikom ≤ θ bita se računa kao poklapanje (+), preko θ kao razlika (−).
    pub const THETA: i32 = 9;
    pub const MAX_BER: f64 = 0.25;
    pub const VOTES: i32 = 6;
    pub const MAX_ACTIVE: usize = 24;

    pub fn frames(seconds: f64) -> i32 {
        (seconds * FS as f64 / HOP as f64).round() as i32
    }
    pub fn frame_to_ms(f: i32) -> i64 {
        f as i64 * HOP * 1000 / FS
    }
    pub fn ms_to_frame(ms: i64) -> i32 {
        (ms * FS / (1000 * HOP)) as i32
    }
    pub fn confirm() -> i32 {
        frames(2.5)
    }
    /// Potpis koji još nijednom nije potvrđen (prvo preslikavanje) traži duže poklapanje.
    pub fn confirm_new() -> i32 {
        frames(4.0)
    }
    /// Najkraći uvod koji se uči iz zvuka.
    pub fn min_intro() -> i32 {
        frames(15.0)
    }
    pub fn max_intro() -> i32 {
        frames(180.0)
    }
    pub fn end_gap() -> i32 {
        frames(3.0)
    }
    /// Kraća verzija teme: posle kraja poklapanja bar ovoliko zvuka koji se ne poklapa.
    pub fn trim_wait() -> i32 {
        frames(6.0)
    }
    pub fn gap() -> i32 {
        frames(8.0)
    }
    pub fn eval_every() -> i32 {
        frames(0.5)
    }
    pub fn vote_win() -> i32 {
        frames(20.0)
    }
}
use params as P;

// ------------------------------------------------------------------------------------------------

/// PCM → mono 8 kHz na apsolutnoj vremenskoj mreži (izlazni uzorak n ↔ n/8000 s medija), pa isti
/// okviri ostaju poravnati i posle premotavanja.
pub struct IntroResampler {
    sr: i64,
    channels: usize,
    b0: [f64; 2],
    b1: [f64; 2],
    b2: [f64; 2],
    a1: [f64; 2],
    a2: [f64; 2],
    z1: [f64; 2],
    z2: [f64; 2],
    next_out: i64,
    prev_t: f64,
    prev_x: f64,
    have_prev: bool,
    expected_next_us: Option<i64>,
    buf: Vec<f32>,
    buf_start: i64,
    pending_reset: bool,
}

pub type Chunk = (i64, Vec<f32>, bool);

impl Default for IntroResampler {
    fn default() -> Self {
        IntroResampler {
            sr: 0,
            channels: 0,
            b0: [0.0; 2],
            b1: [0.0; 2],
            b2: [0.0; 2],
            a1: [0.0; 2],
            a2: [0.0; 2],
            z1: [0.0; 2],
            z2: [0.0; 2],
            next_out: 0,
            prev_t: 0.0,
            prev_x: 0.0,
            have_prev: false,
            expected_next_us: None,
            buf: Vec::with_capacity(2048),
            buf_start: 0,
            pending_reset: true,
        }
    }
}

impl IntroResampler {
    pub fn configure(&mut self, sample_rate: i64, channels: usize) -> bool {
        if sample_rate < 16000 || channels == 0 {
            self.sr = 0;
            return false;
        }
        self.sr = sample_rate;
        self.channels = channels;
        // Butterworth 4. reda (dva biquad-a) na 2,6 kHz: ništa iznad 4 kHz ne sme da se "preslika".
        let qs = [0.5412, 1.3066];
        for k in 0..2 {
            let w = 2.0 * std::f64::consts::PI * 2600.0 / sample_rate as f64;
            let a = w.sin() / (2.0 * qs[k]);
            let c = w.cos();
            let a0 = 1.0 + a;
            self.b0[k] = (1.0 - c) / 2.0 / a0;
            self.b1[k] = (1.0 - c) / a0;
            self.b2[k] = self.b0[k];
            self.a1[k] = -2.0 * c / a0;
            self.a2[k] = (1.0 - a) / a0;
        }
        self.reset();
        true
    }

    pub fn reset(&mut self) {
        self.z1 = [0.0; 2];
        self.z2 = [0.0; 2];
        self.have_prev = false;
        self.expected_next_us = None;
        self.buf.clear();
        self.pending_reset = true;
    }

    /// Mono: stereo (L+R)/2; 5.1/7.1 kao stereo miks (prednji + 0,7·centar + 0,35·zadnji), bez LFE.
    fn mix(&self, f: &[i16]) -> f32 {
        let s = |c: usize| f[c] as f32 / 32768.0;
        match self.channels {
            1 => s(0),
            2 => (s(0) + s(1)) * 0.5,
            6 => (s(0) + s(1)) * 0.5 + 0.7 * s(2) + 0.35 * (s(4) + s(5)),
            8 => (s(0) + s(1)) * 0.5 + 0.7 * s(2) + 0.35 * (s(4) + s(5) + s(6) + s(7)) * 0.5,
            n => (s(0) + s(1 % n)) * 0.5,
        }
    }

    pub fn process(&mut self, samples: &[i16], media_us: i64, out: &mut dyn FnMut(Chunk)) {
        let rate = self.sr;
        if rate == 0 {
            return;
        }
        let ch = self.channels;
        let count = samples.len() / ch;
        if count == 0 {
            return;
        }
        if let Some(e) = self.expected_next_us {
            if (media_us - e).abs() > 40_000 {
                self.flush(out);
                self.reset();
            }
        }
        let t0 = media_us as f64 / 1e6;
        let fs = P::FS as f64;
        for i in 0..count {
            let mut x = self.mix(&samples[i * ch..i * ch + ch]) as f64;
            for k in 0..2 {
                let y = self.b0[k] * x + self.z1[k];
                self.z1[k] = self.b1[k] * x - self.a1[k] * y + self.z2[k];
                self.z2[k] = self.b2[k] * x - self.a2[k] * y;
                x = y;
            }
            let t = t0 + i as f64 / rate as f64;
            if t < 0.0 {
                continue;
            }
            if !self.have_prev {
                self.next_out = (t * fs).ceil() as i64;
                self.prev_t = t;
                self.prev_x = x;
                self.have_prev = true;
                continue;
            }
            while (self.next_out as f64) <= t * fs {
                let tn = self.next_out as f64 / fs;
                let fr = if t > self.prev_t { (tn - self.prev_t) / (t - self.prev_t) } else { 0.0 };
                let v = (self.prev_x + (x - self.prev_x) * fr) as f32;
                if self.buf.is_empty() {
                    self.buf_start = self.next_out;
                }
                self.buf.push(v);
                if self.buf.len() == 2048 {
                    self.flush(out);
                }
                self.next_out += 1;
            }
            self.prev_t = t;
            self.prev_x = x;
        }
        self.expected_next_us = Some(media_us + count as i64 * 1_000_000 / rate);
        self.flush(out);
    }

    fn flush(&mut self, out: &mut dyn FnMut(Chunk)) {
        if self.buf.is_empty() {
            return;
        }
        let data = std::mem::replace(&mut self.buf, Vec::with_capacity(2048));
        out((self.buf_start, data, self.pending_reset));
        self.pending_reset = false;
    }
}

// ------------------------------------------------------------------------------------------------

/// Okviri otiska iz 8 kHz mono zvuka (apsolutni indeksi): okvir k = uzorci [k·256, k·256 + 2048).
pub struct IntroPrint {
    win: Vec<f64>,
    ring: Vec<f32>,
    seg_start: i64,
    next_idx: i64,
    edges: Vec<usize>,
    e: Vec<f64>,
    d_hist: Vec<[f64; 32]>,
    d_frame: Vec<i64>,
    fft: Arc<dyn realfft::RealToComplex<f64>>,
    inp: Vec<f64>,
    spec: Vec<Complex<f64>>,
}

impl Default for IntroPrint {
    fn default() -> Self {
        Self::new()
    }
}

impl IntroPrint {
    pub fn new() -> IntroPrint {
        let n = P::N;
        let fft = RealFftPlanner::<f64>::new().plan_fft_forward(n);
        let spec = fft.make_output_vec();
        IntroPrint {
            win: (0..n).map(|i| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (n - 1) as f64).cos()).collect(),
            ring: vec![0.0; n],
            seg_start: 0,
            next_idx: i64::MIN,
            edges: (0..=P::BANDS)
                .map(|k| {
                    let e = P::LO_HZ * (P::HI_HZ / P::LO_HZ).powf(k as f64 / P::BANDS as f64);
                    (e * n as f64 / P::FS as f64).round() as usize
                })
                .collect(),
            e: vec![0.0; P::BANDS],
            d_hist: vec![[0.0; 32]; P::Q + 1],
            d_frame: vec![i64::MIN; P::Q + 1],
            fft,
            inp: vec![0.0; n],
            spec,
        }
    }

    pub fn feed(&mut self, start: i64, data: &[f32], reset: bool, on_frame: &mut dyn FnMut(i32, i32, bool)) {
        let n = P::N as i64;
        if reset || start != self.next_idx {
            self.seg_start = start;
            self.d_frame.iter_mut().for_each(|d| *d = i64::MIN);
        }
        for (i, v) in data.iter().enumerate() {
            let idx = start + i as i64;
            self.ring[idx.rem_euclid(n) as usize] = *v;
            let first = idx - (n - 1);
            if first >= self.seg_start && first % P::HOP == 0 {
                self.frame(first / P::HOP, first, on_frame);
            }
        }
        self.next_idx = start + data.len() as i64;
    }

    fn frame(&mut self, k: i64, first: i64, on_frame: &mut dyn FnMut(i32, i32, bool)) {
        let n = P::N;
        for j in 0..n {
            self.inp[j] = self.ring[(first + j as i64).rem_euclid(n as i64) as usize] as f64 * self.win[j];
        }
        let _ = self.fft.process(&mut self.inp, &mut self.spec);
        let mut tot = 0.0;
        for b in 0..P::BANDS {
            let (lo, hi) = (self.edges[b], self.edges[b + 1]);
            let mut s = 0.0;
            for j in lo..hi {
                s += self.spec[j].norm_sqr();
            }
            let p = s / (hi - lo).max(1) as f64;
            tot += p;
            self.e[b] = (p + 1e-12).ln();
        }
        let q1 = (P::Q + 1) as i64;
        let slot = k.rem_euclid(q1) as usize;
        for m in 0..32 {
            self.d_hist[slot][m] = self.e[m] - self.e[m + 1];
        }
        self.d_frame[slot] = k;
        let prev_slot = (k - P::Q as i64).rem_euclid(q1) as usize;
        let mut code: i32 = 0;
        let have_prev = self.d_frame[prev_slot] == k - P::Q as i64;
        if have_prev {
            for m in 0..32 {
                if self.d_hist[slot][m] - self.d_hist[prev_slot][m] > 0.0 {
                    code |= 1i32 << m;
                }
            }
        }
        let level = 10.0 * (tot / P::BANDS as f64 + 1e-20).log10();
        on_frame(k as i32, code, have_prev && level > -95.0 && code != 0 && code != -1);
    }
}

// ------------------------------------------------------------------------------------------------

/// Referenca za poređenje: potpis uvoda (known = ceo isečak je uvod) ili snimak ranije epizode.
pub struct IntroRef {
    pub tag: String,
    pub codes: Vec<i32>,
    pub valid: Vec<bool>,
    pub known: bool,
    pub hits: AtomicI32,
    pub misses: AtomicI32,
    keys: Vec<i32>,
    pos: Vec<i32>,
}

pub type RefP = Arc<IntroRef>;

impl IntroRef {
    pub fn new(tag: String, codes: Vec<i32>, valid: Vec<bool>, known: bool) -> IntroRef {
        let mut pairs: Vec<(i32, i32)> = codes.iter().zip(valid.iter()).enumerate().filter(|(_, (_, v))| **v).map(|(p, (c, _))| (*c, p as i32)).collect();
        pairs.sort_unstable();
        IntroRef {
            tag,
            keys: pairs.iter().map(|p| p.0).collect(),
            pos: pairs.iter().map(|p| p.1).collect(),
            codes,
            valid,
            known,
            hits: AtomicI32::new(0),
            misses: AtomicI32::new(0),
        }
    }
    pub fn len(&self) -> i32 {
        self.codes.len() as i32
    }
    pub fn is_empty(&self) -> bool {
        self.codes.is_empty()
    }
    pub fn lower_bound(&self, code: i32) -> usize {
        self.keys.partition_point(|k| *k < code)
    }
    pub fn valid_count(&self) -> usize {
        self.keys.len()
    }
    pub fn hits(&self) -> i32 {
        self.hits.load(Ordering::Relaxed)
    }
    pub fn misses(&self) -> i32 {
        self.misses.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone)]
pub struct Mapped {
    pub start: i32,
    pub end: i32,
    pub r#ref: usize,
    pub shift: i32,
    pub decided_at: i32,
    pub ber: f64,
    /// Tema se u ovoj epizodi završila pre kraja potpisa (kraća verzija): kraj je pomeren.
    pub trimmed: bool,
    /// Najduži poklopljen deo potpisa (okviri) — za potvrdu potpisa pri učenju.
    pub matched: i32,
}

#[derive(Debug, Clone)]
pub struct Cand {
    pub start: i32,
    pub end: i32,
    pub r#ref: usize,
    pub shift: i32,
    pub ber: f64,
    pub decided_at: i32,
}

const NEVER: i32 = i32::MIN / 2;
pub const VALID: u8 = 2;
pub const OLD: u8 = 3;

/// Prepoznavanje u epizodi koja se gleda: okviri stižu redom (sa rupama posle premotavanja).
pub struct IntroMatcher {
    pub refs: Vec<RefP>,
    pub cap: i32,
    pub codes: Vec<i32>,
    /// 0 = nema podataka, 1 = nevažeći (tišina), 2 = važeći (ova sesija), 3 = iz ranijeg snimka.
    pub have: Vec<u8>,
    cnt: Vec<Vec<i32>>,
    last: Vec<Vec<i32>>,
    act_ref: [usize; P::MAX_ACTIVE],
    act_shift: [i32; P::MAX_ACTIVE],
    act_last: [i32; P::MAX_ACTIVE],
    n_act: usize,
    last_eval: i32,
    pub mapped: Option<Mapped>,
    pub cands: Vec<Cand>,
    pub valid_frames: i32,
    pub heard: i32,
    pub first_heard: i32,
    pub last_frame: i32,
    cur: i32,
    pub version: i32,
}

impl IntroMatcher {
    pub fn new(refs: Vec<RefP>) -> IntroMatcher {
        let cap = P::REC_FRAMES as i32;
        IntroMatcher {
            cnt: refs.iter().map(|r| vec![0; (cap + r.len() + 2) as usize]).collect(),
            last: refs.iter().map(|r| vec![NEVER; (cap + r.len() + 2) as usize]).collect(),
            refs,
            cap,
            codes: vec![0; cap as usize],
            have: vec![0; cap as usize],
            act_ref: [0; P::MAX_ACTIVE],
            act_shift: [0; P::MAX_ACTIVE],
            act_last: [0; P::MAX_ACTIVE],
            n_act: 0,
            last_eval: NEVER,
            mapped: None,
            cands: vec![],
            valid_frames: 0,
            heard: 0,
            first_heard: i32::MAX,
            last_frame: -1,
            cur: -1,
            version: 0,
        }
    }

    /// Raniji snimak iste epizode (nastavak gledanja): okviri su "već odslušani", bez glasanja.
    pub fn preload(&mut self, c: &[i32], valid: &[bool]) {
        let n = (self.cap as usize).min(c.len()).min(valid.len());
        for f in 0..n {
            if valid[f] && self.have[f] == 0 {
                self.codes[f] = c[f];
                self.have[f] = OLD;
                self.valid_frames += 1;
                if f as i32 > self.last_frame {
                    self.last_frame = f as i32;
                }
            }
        }
    }

    pub fn push(&mut self, f: i32, code: i32, valid: bool) {
        if f < 0 || f >= self.cap {
            return;
        }
        let fu = f as usize;
        if self.have[fu] == 0 && valid {
            self.valid_frames += 1;
        }
        if valid && self.have[fu] != VALID {
            self.heard += 1;
            if f < self.first_heard {
                self.first_heard = f;
            }
        }
        self.codes[fu] = code;
        self.have[fu] = if valid { VALID } else { 1 };
        if f > self.last_frame {
            self.last_frame = f;
        }
        self.cur = f;
        if valid {
            self.vote(f, code);
        }
        if (f as i64 - self.last_eval as i64).abs() >= P::eval_every() as i64 {
            self.last_eval = f;
            self.evaluate_all(f, false);
        }
    }

    pub fn finish(&mut self) {
        let f = self.cur;
        if f < 0 {
            return;
        }
        self.evaluate_all(f, true);
        self.n_act = 0;
    }

    fn vote(&mut self, f: i32, code: i32) {
        let vw = P::vote_win();
        for ri in 0..self.refs.len() {
            let r = self.refs[ri].clone();
            for b in -1..32 {
                let v = if b < 0 { code } else { code ^ (1i32 << b) };
                let mut i = r.lower_bound(v);
                while i < r.keys.len() && r.keys[i] == v {
                    let s = f - r.pos[i];
                    let idx = s + r.len();
                    let clen = self.cnt[ri].len() as i32;
                    if idx >= 1 && idx < clen - 1 {
                        let iu = idx as usize;
                        let (c, l) = (&mut self.cnt[ri], &mut self.last[ri]);
                        c[iu] = if f - l[iu] > vw { 1 } else { c[iu] + 1 };
                        l[iu] = f;
                        let mut tot = 0;
                        for q in iu - 1..=iu + 1 {
                            if f - l[q] <= vw {
                                tot += c[q];
                            }
                        }
                        if tot >= P::VOTES {
                            self.activate(ri, s, f);
                        }
                    }
                    i += 1;
                }
            }
        }
    }

    fn activate(&mut self, ri: usize, s: i32, f: i32) {
        for i in 0..self.n_act {
            if self.act_ref[i] == ri && (self.act_shift[i] - s).abs() <= 1 {
                self.act_last[i] = f;
                return;
            }
        }
        let mut slot = self.n_act;
        if self.n_act == P::MAX_ACTIVE {
            slot = 0;
            for i in 1..self.n_act {
                if self.act_last[i] < self.act_last[slot] {
                    slot = i;
                }
            }
        } else {
            self.n_act += 1;
        }
        self.act_ref[slot] = ri;
        self.act_shift[slot] = s;
        self.act_last[slot] = f;
    }

    fn evaluate_all(&mut self, f: i32, fin: bool) {
        let (mut b_start, mut b_end, mut b_ref, mut b_shift, mut b_gap, mut b_len, mut b_ber) = (0, i32::MAX, -1i64, 0, i32::MAX, 0, 0.0);
        let mut i = 0;
        while i < self.n_act {
            let ri = self.act_ref[i];
            let s = self.act_shift[i];
            let stale = fin || f - self.act_last[i] > P::vote_win();
            if self.refs[ri].known {
                if self.mapped.is_none() {
                    if let Some(h) = self.eval_known(ri, s, f) {
                        if h[2] < b_gap || (h[2] == b_gap && (h[1] < b_end || (h[1] == b_end && h[3] > b_len))) {
                            b_start = s;
                            b_end = s + self.refs[ri].len() - 1;
                            b_ref = ri as i64;
                            b_shift = s;
                            b_gap = h[2];
                            b_len = h[3];
                            b_ber = h[4] as f64 / 1000.0;
                        }
                    }
                }
            } else {
                self.eval_discovery(ri, s, f, stale);
            }
            if stale {
                self.n_act -= 1;
                let n = self.n_act;
                self.act_ref[i] = self.act_ref[n];
                self.act_shift[i] = self.act_shift[n];
                self.act_last[i] = self.act_last[n];
            } else {
                i += 1;
            }
        }
        if b_ref >= 0 {
            self.mapped = Some(Mapped { start: b_start, end: b_end, r#ref: b_ref as usize, shift: b_shift, decided_at: f, ber: b_ber, trimmed: false, matched: 0 });
            self.version += 1;
        }
        self.track_mapped(f);
    }

    /// Potpis na pomaku s: [start, end, gap, dužina poklapanja, BER·1000] ili None.
    fn eval_known(&self, ri: usize, s: i32, f: i32) -> Option<[i32; 5]> {
        let r = &self.refs[ri];
        let lo = (f - P::max_intro() - P::frames(10.0)).max(0);
        let (a, b, ber, nv) = self.run(ri, s, lo, f)?;
        if ber > P::MAX_BER {
            return None;
        }
        let need = if r.hits() > 0 { P::confirm() } else { P::confirm_new() };
        if b - a < need || nv < need / 2 {
            return None;
        }
        let start = s;
        // uvod ne može da počne pre početka videa
        if start < -P::frames(1.0) || start > self.cap {
            return None;
        }
        // Neobjašnjen početak: čuli smo zvuk od početka uvoda do početka poklapanja, a on se ne poklapa.
        let mut gap = 0;
        for g in start.max(0)..a.min(self.cap) {
            if self.have[g as usize] >= VALID && r.valid[(g - s) as usize] {
                gap += 1;
            }
        }
        if gap > P::gap() {
            return None;
        }
        Some([start, s + r.len() - 1, gap, b - a, (ber * 1000.0) as i32])
    }

    /// Posle preslikavanja: koliko potpisa se zaista poklopilo i da li se tema završila ranije.
    fn track_mapped(&mut self, f: i32) {
        let Some(m) = self.mapped.clone() else { return };
        if m.trimmed || f > m.end + P::end_gap() || f < m.start {
            return;
        }
        let Some((a, b, _, _)) = self.run(m.r#ref, m.shift, m.start.max(0), f.min(self.cap - 1)) else { return };
        let mut nm = m.clone();
        nm.matched = m.matched.max(b - a);
        if f - b >= P::trim_wait() && b < m.end - P::frames(1.0) {
            let r = &self.refs[m.r#ref];
            let (mut n, mut cmp, mut ok) = (0, 0, 0);
            for g in (b + 1)..=f.min(m.end).min(self.cap - 1) {
                n += 1;
                let p = g - m.shift;
                if self.have[g as usize] >= VALID && p >= 0 && p < r.len() && r.valid[p as usize] {
                    cmp += 1;
                    if (self.codes[g as usize] ^ r.codes[p as usize]).count_ones() as i32 <= P::THETA {
                        ok += 1;
                    }
                }
            }
            if n > 0 && cmp * 2 >= n && ok * 5 < cmp {
                nm.end = b + P::frames(0.2);
                nm.trimmed = true;
                self.version += 1;
            }
        }
        self.mapped = Some(nm);
    }

    fn eval_discovery(&mut self, ri: usize, s: i32, f: i32, fin: bool) {
        let rlen = self.refs[ri].len();
        let lo = (f - P::max_intro() - P::frames(10.0)).max(0);
        let Some((a, mut b, ber, _)) = self.run(ri, s, lo, f) else { return };
        if ber > P::MAX_BER || b - a < P::min_intro() {
            return;
        }
        let ended = fin || f - b >= P::end_gap() || b - s >= rlen - 1;
        if !ended {
            return;
        }
        b = b.min(a + P::max_intro());
        for c in self.cands.iter_mut() {
            if c.r#ref == ri && (c.shift - s).abs() <= 2 {
                if b - a > c.end - c.start {
                    c.start = a;
                    c.end = b;
                    self.version += 1;
                }
                return;
            }
        }
        self.cands.push(Cand { start: a, end: b, r#ref: ri, shift: s, ber, decided_at: f });
        self.version += 1;
    }

    /// Najbolji neprekinut deo poklapanja na pomaku s u [lo, f]: (početak, kraj, BER, broj poređenih).
    fn run(&self, ri: usize, s: i32, lo: i32, f: i32) -> Option<(i32, i32, f64, i32)> {
        let r = &self.refs[ri];
        let (mut best, mut cur) = (0.0f64, 0.0f64);
        let (mut a0, mut ba, mut bb) = (lo, -1, -1);
        let (mut ne, mut nv, mut bne, mut bnv) = (0i64, 0i32, 0i64, 0i32);
        for g in lo..=f {
            let p = g - s;
            let mut e = -1;
            let hv = self.have[g as usize];
            let w = if p < 0 || p >= r.len() || hv == 0 {
                -0.5
            } else if hv < VALID || !r.valid[p as usize] {
                0.0
            } else {
                e = (self.codes[g as usize] ^ r.codes[p as usize]).count_ones() as i32;
                (P::THETA - e) as f64
            };
            if cur <= 0.0 {
                cur = 0.0;
                a0 = g;
                ne = 0;
                nv = 0;
            }
            cur += w;
            if e >= 0 {
                ne += e as i64;
                nv += 1;
            }
            if cur > best {
                best = cur;
                ba = a0;
                bb = g;
                bne = ne;
                bnv = nv;
            }
        }
        if ba < 0 || bnv == 0 {
            return None;
        }
        Some((ba, bb, bne as f64 / (32.0 * bnv as f64), bnv))
    }

    /// Najbolji otkriveni deo: broj DRUGIH snimaka sa istim delom (preklapanje > 50 %), pa dužina.
    pub fn best_discovery(&self) -> Option<Cand> {
        let mut best: Option<&Cand> = None;
        let (mut bs, mut bl) = (-1i64, -1i32);
        for (ci, c) in self.cands.iter().enumerate() {
            let mut others = HashSet::new();
            for (oi, o) in self.cands.iter().enumerate() {
                if oi != ci && o.r#ref != c.r#ref {
                    let ov = c.end.min(o.end) - c.start.max(o.start);
                    if ov as f64 > 0.5 * (c.end - c.start).min(o.end - o.start) as f64 {
                        others.insert(o.r#ref);
                    }
                }
            }
            let support = others.len() as i64;
            let l = c.end - c.start;
            if support > bs || (support == bs && l > bl) {
                best = Some(c);
                bs = support;
                bl = l;
            }
        }
        best.cloned()
    }

    /// Uvod u ovoj epizodi (okviri) ako je poznat: preslikan sa potpisa ili otkriven.
    pub fn current(&self) -> Option<(i32, i32)> {
        if let Some(m) = &self.mapped {
            return Some((m.start, m.end));
        }
        self.best_discovery().map(|d| (d.start, d.end))
    }
}

// ------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeriesResult {
    pub start_ms: i64,
    pub end_ms: i64,
    pub source: i32,
    pub time: i64,
    pub dur_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Db {
    pub start_ms: i64,
    pub end_ms: i64,
    pub time: i64,
}

pub const SRC_AUDIO: i32 = 0;
pub const SRC_DB: i32 = 1;
pub const MAX_REC: usize = 4;
pub const MAX_SIG: usize = 3;
pub const MAX_RESULTS: usize = 400;
const MAGIC: i32 = 0x4C49_4E54; // "LINT"
const VERSION: i32 = 1;

/// Šta se zna o uvodima jedne serije: potpisi (do 3), snimci epizoda bez pronađenog uvoda (do 4),
/// rezultati po epizodi i keš online baza.
pub struct IntroSeries {
    pub meta_id: String,
    pub sigs: Vec<RefP>,
    pub recs: Vec<RefP>,
    pub results: HashMap<String, SeriesResult>,
    pub db: HashMap<String, Db>,
}

impl IntroSeries {
    pub fn new(meta_id: &str) -> IntroSeries {
        IntroSeries { meta_id: meta_id.to_string(), sigs: vec![], recs: vec![], results: HashMap::new(), db: HashMap::new() }
    }

    fn sig_pos(&self, r: &RefP) -> Option<usize> {
        self.sigs.iter().position(|x| Arc::ptr_eq(x, r))
    }

    /// Kraj gledanja epizode: ažurira potpise i snimke. db_range: uvod iz online baze (ms).
    /// Vraća uvod (ms) ako je poznat.
    pub fn learn(&mut self, video_id: &str, m: &mut IntroMatcher, db_range: Option<(i64, i64)>, now: i64, dur_ms: i64) -> Option<(i64, i64)> {
        m.finish();
        let refs = m.refs.clone();
        // Premalo odslušano u ovoj sesiji: ništa se ne uči.
        if m.heard < P::frames(45.0) {
            return None;
        }
        // "Pokriveno" = ova sesija je odslušala početak i bar 7 min.
        let covered = m.heard >= P::frames(420.0) && m.first_heard <= P::frames(30.0);
        let mut result: Option<(i32, i32)> = None;
        let mut source = SRC_AUDIO;
        let mp = m.mapped.clone();
        let d = m.best_discovery();
        if let Some(mp) = &mp {
            let sig = refs[mp.r#ref].clone();
            result = Some((mp.start, mp.end));
            let dl = d.as_ref().map(|d| d.end - d.start).unwrap_or(0);
            let ov = d.as_ref().map(|d| d.end.min(mp.end) - d.start.max(mp.start)).unwrap_or(0);
            let inherit = |ns: &RefP| {
                ns.hits.store(sig.hits() + 1, Ordering::Relaxed);
                ns.misses.store(sig.misses(), Ordering::Relaxed);
            };
            if let Some(dd) = d.as_ref().filter(|_| !mp.trimmed && ov as f64 > 0.5 * dl.min(mp.end - mp.start) as f64 && dl - (mp.end - mp.start) >= P::frames(3.0)) {
                // Potpis je nastao iz skraćene verzije teme; ovde je cela → duži potpis.
                result = Some((dd.start, dd.end));
                match self.add_sig(&format!("{video_id}#a"), m, dd.start, dd.end) {
                    Some(ns) => {
                        inherit(&ns);
                        if let Some(p) = self.sig_pos(&sig) {
                            self.sigs.remove(p);
                        }
                    }
                    None => {
                        sig.hits.fetch_add(1, Ordering::Relaxed);
                    }
                }
            } else if mp.trimmed && mp.end - mp.start >= P::min_intro() && {
                match self.add_sig(&format!("{video_id}#t"), m, mp.start.max(0), mp.end) {
                    Some(ns) => {
                        inherit(&ns);
                        true
                    }
                    None => false,
                }
            } {
                // Tema je ovde kraća (npr. nova sezona sa skraćenom špicom): potpis prati poslednju verziju.
                if let Some(p) = self.sig_pos(&sig) {
                    self.sigs.remove(p);
                }
            } else if (sig.valid_count() as f64) < 0.7 * sig.len() as f64 && heard_share(m, mp.start.max(0), mp.end) >= 0.9 && {
                match self.add_sig(&format!("{video_id}#c"), m, mp.start.max(0), mp.end) {
                    Some(ns) => {
                        inherit(&ns);
                        true
                    }
                    None => false,
                }
            } {
                // Potpis je imao rupu (uvod je tada bio preskočen); ovde je ceo odslušan → potpun potpis.
                if let Some(p) = self.sig_pos(&sig) {
                    self.sigs.remove(p);
                }
            } else if mp.matched >= P::confirm() {
                sig.hits.fetch_add(1, Ordering::Relaxed);
            }
        } else if let Some(dd) = &d {
            result = Some((dd.start, dd.end));
            self.add_sig(&format!("{video_id}#a"), m, dd.start, dd.end);
        } else if let Some((ra, rb)) = db_range {
            let a = P::ms_to_frame(ra).clamp(0, m.cap - 1);
            let b = P::ms_to_frame(rb).clamp(0, m.cap - 1);
            let mut nv = 0;
            if b >= a {
                for g in a..=b {
                    if m.have[g as usize] == VALID {
                        nv += 1;
                    }
                }
            }
            // potpis iz baze samo ako je deo uvoda zaista odslušan
            if b - a >= P::frames(5.0) && nv >= P::frames(5.0) {
                self.add_sig(&format!("{video_id}#d"), m, a, b);
            }
            result = Some((a, b));
            source = SRC_DB;
        }
        // Potpis koji postoji a nije prepoznao uvod u (dovoljno odgledanoj) epizodi: promašaj.
        let known_before = self.results.get(video_id).map(|r| r.source == SRC_AUDIO).unwrap_or(false);
        if mp.is_none() && covered && !known_before {
            for r in &refs {
                if r.known && self.sig_pos(r).is_some() {
                    r.misses.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        // Snimak ove epizode ostaje za otkrivanje i produžavanje u sledećim epizodama.
        if covered || m.valid_frames >= P::frames(120.0) {
            let n = (m.last_frame + 1) as usize;
            self.recs.retain(|r| r.tag != video_id);
            self.recs.push(Arc::new(IntroRef::new(video_id.to_string(), m.codes[..n].to_vec(), m.have[..n].iter().map(|h| *h >= VALID).collect(), false)));
            while self.recs.len() > MAX_REC {
                self.recs.remove(0);
            }
        }
        self.sigs.retain(|s| !(s.misses() >= 3 && s.misses() > 2 * s.hits()));
        while self.sigs.len() > MAX_SIG {
            self.sigs.remove(0);
        }
        let Some(r) = result else { return self.results.get(video_id).map(|x| (x.start_ms, x.end_ms)) };
        let ms = (P::frame_to_ms(r.0), P::frame_to_ms(r.1));
        // Baza ne briše ranije izmeren uvod iz zvuka (tačniji je za ovo izdanje).
        if source == SRC_DB && known_before {
            return self.results.get(video_id).map(|x| (x.start_ms, x.end_ms));
        }
        self.results.insert(video_id.to_string(), SeriesResult { start_ms: ms.0, end_ms: ms.1, source, time: now, dur_ms });
        while self.results.len() > MAX_RESULTS {
            let k = self.results.iter().min_by_key(|(_, v)| v.time).map(|(k, _)| k.clone()).unwrap();
            self.results.remove(&k);
        }
        Some(ms)
    }

    /// Potpis iz okvira [a, b] ove epizode. Početak mora biti odslušan; ostatak sme da ima rupu,
    /// ali ne veću od 70 %.
    fn add_sig(&mut self, tag: &str, m: &IntroMatcher, a: i32, b: i32) -> Option<RefP> {
        if b < a {
            return None;
        }
        let (au, bu) = (a as usize, b as usize);
        let codes = m.codes[au..=bu].to_vec();
        let valid: Vec<bool> = (au..=bu).map(|g| m.have[g] >= VALID).collect();
        let head = valid.len().min(P::frames(5.0) as usize);
        let hv = valid[..head].iter().filter(|v| **v).count();
        let vc = valid.iter().filter(|v| **v).count();
        if (vc as f64) < 0.3 * valid.len() as f64 || (hv as f64) < 0.7 * head as f64 {
            return None;
        }
        self.sigs.retain(|s| s.tag != tag);
        let r = Arc::new(IntroRef::new(tag.to_string(), codes, valid, true));
        self.sigs.push(r.clone());
        Some(r)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut o = vec![];
        o.extend(MAGIC.to_be_bytes());
        o.extend(VERSION.to_be_bytes());
        write_utf(&mut o, &self.meta_id);
        for list in [&self.sigs, &self.recs] {
            o.extend((list.len() as i32).to_be_bytes());
            for r in list.iter() {
                write_utf(&mut o, &r.tag);
                o.extend(r.hits().to_be_bytes());
                o.extend(r.misses().to_be_bytes());
                o.extend(r.len().to_be_bytes());
                for c in &r.codes {
                    o.extend(c.to_be_bytes());
                }
                let mut packed = vec![0u8; r.codes.len().div_ceil(8)];
                for (i, v) in r.valid.iter().enumerate() {
                    if *v {
                        packed[i >> 3] |= 1 << (i & 7);
                    }
                }
                o.extend(packed);
            }
        }
        o.extend((self.results.len() as i32).to_be_bytes());
        for (k, v) in &self.results {
            write_utf(&mut o, k);
            o.extend(v.start_ms.to_be_bytes());
            o.extend(v.end_ms.to_be_bytes());
            o.push(v.source as u8);
            o.extend(v.time.to_be_bytes());
            o.extend(v.dur_ms.to_be_bytes());
        }
        o.extend((self.db.len() as i32).to_be_bytes());
        for (k, v) in &self.db {
            write_utf(&mut o, k);
            o.extend(v.start_ms.to_be_bytes());
            o.extend(v.end_ms.to_be_bytes());
            o.extend(v.time.to_be_bytes());
        }
        o
    }

    pub fn decode(bytes: &[u8]) -> Option<IntroSeries> {
        let mut i = Reader { b: bytes, p: 0 };
        if i.int()? != MAGIC || i.int()? != VERSION {
            return None;
        }
        let mut s = IntroSeries::new(&i.utf()?);
        for li in 0..2 {
            let n = i.int()?;
            for _ in 0..n {
                let tag = i.utf()?;
                let hits = i.int()?;
                let misses = i.int()?;
                let len = i.int()?;
                if !(0..=1_000_000).contains(&len) {
                    return None;
                }
                let mut codes = Vec::with_capacity(len as usize);
                for _ in 0..len {
                    codes.push(i.int()?);
                }
                let packed = i.take((len as usize).div_ceil(8))?;
                let valid = (0..len as usize).map(|k| (packed[k >> 3] >> (k & 7)) & 1 == 1).collect();
                let r = IntroRef::new(tag, codes, valid, li == 0);
                r.hits.store(hits, Ordering::Relaxed);
                r.misses.store(misses, Ordering::Relaxed);
                if li == 0 {
                    s.sigs.push(Arc::new(r));
                } else {
                    s.recs.push(Arc::new(r));
                }
            }
        }
        for _ in 0..i.int()? {
            let k = i.utf()?;
            let r = SeriesResult { start_ms: i.long()?, end_ms: i.long()?, source: i.byte()? as i32, time: i.long()?, dur_ms: i.long()? };
            s.results.insert(k, r);
        }
        for _ in 0..i.int()? {
            let k = i.utf()?;
            s.db.insert(k, Db { start_ms: i.long()?, end_ms: i.long()?, time: i.long()? });
        }
        Some(s)
    }
}

/// Udeo okvira [a, b] odslušanih u ovoj sesiji.
fn heard_share(m: &IntroMatcher, a: i32, b: i32) -> f64 {
    if b < a {
        return 0.0;
    }
    let mut n = 0;
    for g in a..=b.min(m.cap - 1) {
        if m.have[g as usize] == VALID {
            n += 1;
        }
    }
    n as f64 / (b - a + 1) as f64
}

/// DataOutputStream.writeUTF (modifikovani UTF-8, dužina u 2 bajta).
fn write_utf(o: &mut Vec<u8>, s: &str) {
    let mut b = vec![];
    for u in s.encode_utf16() {
        match u {
            0x0001..=0x007F => b.push(u as u8),
            0x0000 | 0x0080..=0x07FF => {
                b.push(0xC0 | ((u >> 6) & 0x1F) as u8);
                b.push(0x80 | (u & 0x3F) as u8);
            }
            _ => {
                b.push(0xE0 | ((u >> 12) & 0x0F) as u8);
                b.push(0x80 | ((u >> 6) & 0x3F) as u8);
                b.push(0x80 | (u & 0x3F) as u8);
            }
        }
    }
    b.truncate(65535);
    o.extend((b.len() as u16).to_be_bytes());
    o.extend(b);
}

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.p..self.p + n)?;
        self.p += n;
        Some(s)
    }
    fn int(&mut self) -> Option<i32> {
        Some(i32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }
    fn long(&mut self) -> Option<i64> {
        Some(i64::from_be_bytes(self.take(8)?.try_into().ok()?))
    }
    fn byte(&mut self) -> Option<i8> {
        Some(self.take(1)?[0] as i8)
    }
    fn utf(&mut self) -> Option<String> {
        let n = u16::from_be_bytes(self.take(2)?.try_into().ok()?) as usize;
        let b = self.take(n)?;
        let mut units: Vec<u16> = vec![];
        let mut i = 0;
        while i < b.len() {
            let c = b[i];
            if c & 0x80 == 0 {
                units.push(c as u16);
                i += 1;
            } else if c & 0xE0 == 0xC0 {
                let c2 = *b.get(i + 1)?;
                units.push((((c & 0x1F) as u16) << 6) | (c2 & 0x3F) as u16);
                i += 2;
            } else if c & 0xF0 == 0xE0 {
                let (c2, c3) = (*b.get(i + 1)?, *b.get(i + 2)?);
                units.push((((c & 0x0F) as u16) << 12) | (((c2 & 0x3F) as u16) << 6) | (c3 & 0x3F) as u16);
                i += 3;
            } else {
                return None;
            }
        }
        Some(String::from_utf16_lossy(&units))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ista "špica" (šum sa melodijom) u dve epizode na različitim mestima: druga epizoda je otkriva,
    /// a potpis je prepoznaje u trećoj.
    #[test]
    fn learns_and_maps_intro() {
        let mut seed = 99u64;
        let mut noise = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (((seed >> 33) as f64) / (1u64 << 31) as f64) * 2.0 - 1.0
        };
        // "muzika": isti širokopojasni signal (fiksno seme) sa promenljivom jačinom
        let mut ts = 4242u64;
        let theme: Vec<f32> = (0..(20 * 8000))
            .map(|i| {
                ts = ts.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let w = (((ts >> 33) as f64) / (1u64 << 31) as f64) * 2.0 - 1.0;
                let env = 0.3 + 0.25 * ((i as f64 / 8000.0) * 2.0 * std::f64::consts::PI * 1.7).sin();
                (w * env) as f32
            })
            .collect();
        let episode = |intro_at_s: usize, noise: &mut dyn FnMut() -> f64| -> Vec<f32> {
            let total = 8000 * 300;
            let mut v: Vec<f32> = (0..total).map(|_| (noise() * 0.3) as f32).collect();
            let a = intro_at_s * 8000;
            for (i, x) in theme.iter().enumerate() {
                v[a + i] = *x + (noise() * 0.02) as f32;
            }
            v
        };
        let codes_of = |pcm: &[f32]| -> (Vec<i32>, Vec<bool>) {
            let mut p = IntroPrint::new();
            let mut codes = vec![0; P::REC_FRAMES];
            let mut valid = vec![false; P::REC_FRAMES];
            for (ci, ch) in pcm.chunks(2048).enumerate() {
                p.feed(ci as i64 * 2048, ch, ci == 0, &mut |f, c, v| {
                    if (f as usize) < P::REC_FRAMES {
                        codes[f as usize] = c;
                        valid[f as usize] = v;
                    }
                });
            }
            (codes, valid)
        };
        let e1 = episode(30, &mut noise);
        let (c1, v1) = codes_of(&e1);
        let n1 = (300 * 8000 / 256) as usize;
        let mut s = IntroSeries::new("tt1");
        s.recs.push(Arc::new(IntroRef::new("tt1:1:1".into(), c1[..n1].to_vec(), v1[..n1].to_vec(), false)));
        let e2 = episode(70, &mut noise);
        let (c2, v2) = codes_of(&e2);
        let mut m = IntroMatcher::new(s.sigs.iter().chain(s.recs.iter()).cloned().collect());
        for f in 0..n1 {
            m.push(f as i32, c2[f], v2[f]);
        }
        let r = s.learn("tt1:1:2", &mut m, None, 1, 0).expect("uvod otkriven");
        assert!((r.0 - 70_000).abs() < 1500 && (r.1 - 90_000).abs() < 1500, "{r:?}");
        assert_eq!(s.sigs.len(), 1);
        // treća epizoda: potpis prepoznaje uvod
        let e3 = episode(45, &mut noise);
        let (c3, v3) = codes_of(&e3);
        let mut m3 = IntroMatcher::new(s.sigs.iter().chain(s.recs.iter()).cloned().collect());
        for f in 0..n1 {
            m3.push(f as i32, c3[f], v3[f]);
        }
        let cur = m3.current().expect("prepoznat");
        assert!((P::frame_to_ms(cur.0) - 45_000).abs() < 1500, "{cur:?}");
        let bytes = s.encode();
        let back = IntroSeries::decode(&bytes).unwrap();
        assert_eq!(back.sigs.len(), s.sigs.len());
        assert_eq!(back.results.len(), s.results.len());
        assert_eq!(back.encode().len(), bytes.len());
    }
}
