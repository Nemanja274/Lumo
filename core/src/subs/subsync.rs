//! Automatska sinhronizacija titla sa govorom u videu (port SubSync.kt / subsync.py).
//!
//! Ideja (kao ffsubsync/alass, ali "uživo" i štedljivo): iz zvuka se računa energija u govornom
//! opsegu (300–3500 Hz) za svakih 20 ms. Titl daje drugu vremensku liniju: "u ovom trenutku se nešto
//! govori". Traži se pomak (i eventualno razlika u brzini 23.976/24/25 fps) pri kome se te dve linije
//! najbolje poklapaju (korelacija). Rezultat se primenjuje samo ako je poklapanje jasno izraženo.

use parking_lot::Mutex;
use realfft::num_complex::Complex;
use realfft::RealFftPlanner;
use std::collections::HashMap;
use std::sync::OnceLock;

// ================================================================================================
// Vremenska linija govora

pub const FRAME_MS: i64 = 20;
const CHUNK: i64 = 3000; // 60 s po delu

#[derive(Default)]
struct TlInner {
    chunks: HashMap<i64, Box<[f32]>>,
    filled: usize,
}

/// Govor iz zvuka po vremenu medija: log-energija govornog opsega po okviru od 20 ms (NaN = nema
/// podataka). Bezbedno iz više niti (nit za analizu piše, plejer čita).
#[derive(Default)]
pub struct SpeechTimeline {
    inner: Mutex<TlInner>,
}

impl SpeechTimeline {
    pub fn new() -> SpeechTimeline {
        SpeechTimeline::default()
    }

    pub fn put(&self, frame: i64, value: f32) {
        if frame < 0 {
            return;
        }
        let mut g = self.inner.lock();
        let c = g.chunks.entry(frame / CHUNK).or_insert_with(|| vec![f32::NAN; CHUNK as usize].into_boxed_slice());
        let i = (frame % CHUNK) as usize;
        let was_nan = c[i].is_nan();
        c[i] = value;
        if was_nan {
            g.filled += 1;
        }
    }

    pub fn clear(&self) {
        let mut g = self.inner.lock();
        g.chunks.clear();
        g.filled = 0;
    }

    pub fn filled(&self) -> usize {
        self.inner.lock().filled
    }

    /// Oslobađa stare blokove (60 s) strogo pre `min_frame`, da duga reprodukcija ne gomila RAM.
    /// `filled()` ostaje monoton (ne pada na 0 kad je analiza parkirana) da plejer ne pomisli da nema zvuka.
    pub fn prune_before(&self, min_frame: i64) {
        if min_frame <= CHUNK {
            return;
        }
        let min_ci = min_frame / CHUNK;
        let mut g = self.inner.lock();
        g.chunks.retain(|&ci, _| ci + 1 > min_ci);
    }

    #[cfg(test)]
    pub fn chunk_count(&self) -> usize {
        self.inner.lock().chunks.len()
    }

    /// Broj okvira sa podacima u [from, to).
    pub fn count(&self, from: i64, to: i64) -> usize {
        let g = self.inner.lock();
        let mut n = 0;
        let mut f = from.max(0);
        while f < to {
            let ci = f / CHUNK;
            let end = to.min((ci + 1) * CHUNK);
            if let Some(c) = g.chunks.get(&ci) {
                n += c[(f - ci * CHUNK) as usize..(end - ci * CHUNK) as usize].iter().filter(|v| !v.is_nan()).count();
            }
            f = end;
        }
        n
    }

    /// Kopija okvira [from, to) (NaN gde nema podataka).
    pub fn copy(&self, from: i64, to: i64) -> Vec<f32> {
        let mut out = vec![f32::NAN; (to - from).max(0) as usize];
        let g = self.inner.lock();
        let mut f = from.max(0);
        while f < to {
            let ci = f / CHUNK;
            let end = to.min((ci + 1) * CHUNK);
            if let Some(c) = g.chunks.get(&ci) {
                out[(f - from) as usize..(end - from) as usize].copy_from_slice(&c[(f - ci * CHUNK) as usize..(end - ci * CHUNK) as usize]);
            }
            f = end;
        }
        out
    }

    /// Najveći okvir sa podacima (−1 ako nema).
    pub fn last_filled_frame(&self) -> i64 {
        let g = self.inner.lock();
        let mut keys: Vec<&i64> = g.chunks.keys().collect();
        keys.sort_unstable_by(|a, b| b.cmp(a));
        for ci in keys {
            if let Some(p) = g.chunks[ci].iter().rposition(|v| !v.is_nan()) {
                return ci * CHUNK + p as i64;
            }
        }
        -1
    }

    /// Prvi okvir >= from bez podataka (dokle je vremenska linija neprekidno popunjena od from).
    pub fn filled_until(&self, from: i64, max_frames: i64) -> i64 {
        let mut f = from.max(0);
        let limit = f + max_frames;
        let g = self.inner.lock();
        while f < limit {
            let ci = f / CHUNK;
            let Some(c) = g.chunks.get(&ci) else { return f };
            if let Some(p) = c[(f - ci * CHUNK) as usize..].iter().position(|v| v.is_nan()) {
                return f + p as i64;
            }
            f = (ci + 1) * CHUNK;
        }
        limit
    }
}

// ================================================================================================
// Merač govora

/// Pretvara PCM u energiju govornog opsega po okviru od 20 ms (dva biquad filtra u float32).
/// Za 5.1/7.1 (i 3 kanala) koristi centralni kanal uz blago prigušenje kad muzika/efekti dominiraju
/// u L/R kanalima; uz to proverava udeo energije u govornom opsegu (300–3500 Hz) u odnosu na ceo
/// spektar da tutnjava, eksplozije i šum vode ne liče na govor.
pub struct SpeechMeter {
    sample_rate: i64,
    channels: usize,
    pick: isize,
    hb: [f32; 5],
    lb: [f32; 5],
    hs: [f32; 4],
    ls: [f32; 4],
    frame: i64,
    acc: f64,
    total_acc: f64,
    lr_acc: f64,
    n: i64,
    expected_next_us: Option<i64>,
}

const FRAME_US: i64 = FRAME_MS * 1000;

impl Default for SpeechMeter {
    fn default() -> Self {
        SpeechMeter {
            sample_rate: 0,
            channels: 0,
            pick: -1,
            hb: [0.0; 5],
            lb: [0.0; 5],
            hs: [0.0; 4],
            ls: [0.0; 4],
            frame: -1,
            acc: 0.0,
            total_acc: 0.0,
            lr_acc: 0.0,
            n: 0,
            expected_next_us: None,
        }
    }
}

impl SpeechMeter {
    pub fn configure(&mut self, sample_rate: i64, channels: usize) -> bool {
        if sample_rate < 8000 || channels == 0 {
            self.sample_rate = 0;
            return false;
        }
        self.sample_rate = sample_rate;
        self.channels = channels;
        self.pick = if matches!(channels, 3 | 6 | 8) { 2 } else { -1 }; // FL, FR, FC, … → centar
        // RBJ biquad (Q = 0.707), kao Kotlin (double pa float)
        let sr = sample_rate as f64;
        let w = 2.0 * std::f64::consts::PI * 300.0 / sr;
        let a = w.sin() / (2.0 * 0.7071);
        let c = w.cos();
        let a0 = 1.0 + a;
        let hb0 = ((1.0 + c) / 2.0 / a0) as f32;
        self.hb = [hb0, (-(1.0 + c) / a0) as f32, hb0, (-2.0 * c / a0) as f32, ((1.0 - a) / a0) as f32];
        let w = 2.0 * std::f64::consts::PI * 3500f64.min(sr * 0.45) / sr;
        let a = w.sin() / (2.0 * 0.7071);
        let c = w.cos();
        let a0 = 1.0 + a;
        let lb0 = ((1.0 - c) / 2.0 / a0) as f32;
        self.lb = [lb0, ((1.0 - c) / a0) as f32, lb0, (-2.0 * c / a0) as f32, ((1.0 - a) / a0) as f32];
        self.reset();
        true
    }

    pub fn reset(&mut self) {
        self.hs = [0.0; 4];
        self.ls = [0.0; 4];
        self.frame = -1;
        self.acc = 0.0;
        self.total_acc = 0.0;
        self.lr_acc = 0.0;
        self.n = 0;
        self.expected_next_us = None;
    }

    /// samples: s16 isprepleteno (kanali); media_us: vreme medija prvog uzorka.
    pub fn process(&mut self, samples: &[i16], media_us: i64, tl: &SpeechTimeline) {
        let sr = self.sample_rate;
        if sr == 0 || self.channels == 0 {
            return;
        }
        let ch = self.channels;
        let count = samples.len() / ch;
        if count == 0 {
            return;
        }
        // Skok u vremenu (seek, prekid): ne spajaj okvire preko praznine.
        if let Some(e) = self.expected_next_us {
            if (media_us - e).abs() > 40_000 {
                self.frame = -1;
                self.acc = 0.0;
                self.total_acc = 0.0;
                self.lr_acc = 0.0;
                self.n = 0;
            }
        }
        let [hb0, hb1, hb2, ha1, ha2] = self.hb;
        let [lb0, lb1, lb2, la1, la2] = self.lb;
        let [mut hx1, mut hx2, mut hy1, mut hy2] = self.hs;
        let [mut lx1, mut lx2, mut ly1, mut ly2] = self.ls;
        let rd = |v: i16| v as f32 / 32768.0;
        let has_center = self.pick >= 0 && (self.pick as usize) < ch;
        for i in 0..count {
            let base = i * ch;
            let (x, lr_sq) = if has_center {
                let fl = rd(samples[base]);
                let fr = rd(samples[base + 1]);
                (rd(samples[base + self.pick as usize]), ((fl * fl + fr * fr) * 0.5) as f64)
            } else if ch >= 2 {
                ((rd(samples[base]) + rd(samples[base + 1])) * 0.5, 0.0)
            } else {
                (rd(samples[base]), 0.0)
            };
            // high-pass
            let h = hb0 * x + hb1 * hx1 + hb2 * hx2 - ha1 * hy1 - ha2 * hy2;
            hx2 = hx1;
            hx1 = x;
            hy2 = hy1;
            hy1 = h;
            // low-pass
            let y = lb0 * h + lb1 * lx1 + lb2 * lx2 - la1 * ly1 - la2 * ly2;
            lx2 = lx1;
            lx1 = h;
            ly2 = ly1;
            ly1 = y;
            let t_us = media_us + i as i64 * 1_000_000 / sr;
            if t_us < 0 {
                continue;
            }
            let f = t_us / FRAME_US;
            if f != self.frame {
                self.flush_frame(tl);
                self.frame = f;
            }
            self.acc += (y * y) as f64;
            self.total_acc += (x * x) as f64;
            self.lr_acc += lr_sq;
            self.n += 1;
        }
        self.hs = [hx1, hx2, hy1, hy2];
        self.ls = [lx1, lx2, ly1, ly2];
        self.expected_next_us = Some(media_us + count as i64 * 1_000_000 / sr);
    }

    fn flush_frame(&mut self, tl: &SpeechTimeline) {
        // Okvir se upisuje samo ako je bar upola pun (ivice posle seek-a ne kvare merenje).
        if self.frame >= 0 && self.n >= self.sample_rate / 100 {
            let n = self.n as f64;
            let speech_e = self.acc / n;
            let total_e = self.total_acc / n;
            let mut val = (speech_e + 1e-10).log10();
            // Udeo govornog opsega (300–3500 Hz) u ukupnoj energiji: duboka tutnjava/eksplozije
            // i širokopojasni šum vode/kiše imaju mali udeo pa se blago prigušuju.
            if total_e > 1e-7 {
                let purity = (speech_e / (total_e + 1e-10)).clamp(0.05, 1.0);
                if purity < 0.45 {
                    val += 0.65 * (purity / 0.45).log10();
                }
            }
            // Surround (5.1/7.1): kad muzika ili efekti u L/R kanalima jako nadjačaju centralni
            // kanal, dodatno priguši da orkestar / voda ne glume dijalog.
            if self.pick >= 0 {
                let lr_e = self.lr_acc / n;
                if lr_e > 1e-6 && total_e < lr_e * 0.6 {
                    let ratio = ((total_e + 1e-10) / (lr_e * 0.6)).clamp(0.08, 1.0);
                    val += 0.75 * ratio.log10();
                }
            }
            tl.put(self.frame, val as f32);
        }
        self.acc = 0.0;
        self.total_acc = 0.0;
        self.lr_acc = 0.0;
        self.n = 0;
    }
}

// ================================================================================================
// FFT (realfft; isti rezultati kao radix-2 u Kotlinu do na zaokruživanje)

pub struct Spectrum(Vec<Complex<f64>>);

fn planner() -> &'static Mutex<RealFftPlanner<f64>> {
    static P: OnceLock<Mutex<RealFftPlanner<f64>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(RealFftPlanner::new()))
}

pub fn fft_forward(x: &[f64], size: usize) -> Spectrum {
    let plan = planner().lock().plan_fft_forward(size);
    let mut inp = vec![0.0; size];
    let n = x.len().min(size);
    inp[..n].copy_from_slice(&x[..n]);
    let mut out = plan.make_output_vec();
    let _ = plan.process(&mut inp, &mut out);
    Spectrum(out)
}

/// c[j] = Σ_t a(t)·b(t + j) preko spektara (a i b dopunjeni nulama do size).
pub fn correlate(a: &Spectrum, b: &Spectrum, size: usize) -> Vec<f64> {
    let plan = planner().lock().plan_fft_inverse(size);
    let mut spec: Vec<Complex<f64>> = a.0.iter().zip(b.0.iter()).map(|(x, y)| x.conj() * y).collect();
    // realni ulaz: imaginarni deo nultog i poslednjeg (Nyquist) binova mora da bude 0
    if let Some(f) = spec.first_mut() {
        f.im = 0.0;
    }
    if size % 2 == 0 {
        if let Some(l) = spec.last_mut() {
            l.im = 0.0;
        }
    }
    let mut out = plan.make_output_vec();
    let _ = plan.process(&mut spec, &mut out);
    let inv = 1.0 / size as f64;
    for v in out.iter_mut() {
        *v *= inv;
    }
    out
}

// ================================================================================================
// SubSync

pub const MIN_MARGIN: f64 = 2.6;
/// Ovoliko izdvajanje se primenjuje odmah, bez čekanja druge potvrde.
pub const STRONG_MARGIN: f64 = 3.5;
pub const SCALE_PENALTY: f64 = 1.2;
/// Unakrsna provera: obe polovine prozora moraju same da podrže pomak bar ovoliko.
pub const MIN_SUPPORT: f64 = 1.5;
/// Česte razlike u brzini: 23.976 ↔ 25, 23.976 ↔ 24, 24 ↔ 25 fps.
pub const SCALES: [f64; 7] = [1.0, 25.0 / 23.976, 23.976 / 25.0, 24.0 / 23.976, 23.976 / 24.0, 25.0 / 24.0, 24.0 / 25.0];
const F: i64 = FRAME_MS;
const EXCL: i64 = 50; // ±1 s oko vrha ne računa se kao "drugi" vrh

/// Titl se prikazuje kad je (vreme videa − offset_ms) / scale unutar natpisa.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SubSyncResult {
    pub offset_ms: i64,
    pub scale: f64,
    /// Izdvajanje vrha u odnosu na najbolji drugi pomak (z jedinice).
    pub margin: f64,
    pub frames: usize,
}

impl SubSyncResult {
    // Promenjena brzina: 7 isprobanih brzina = više šanse za slučajni vrh → traži se jače poklapanje.
    fn penalty(&self) -> f64 {
        if self.scale == 1.0 {
            0.0
        } else {
            SCALE_PENALTY
        }
    }
    pub fn confident(&self) -> bool {
        self.margin >= MIN_MARGIN + self.penalty()
    }
    pub fn strong(&self) -> bool {
        self.margin >= STRONG_MARGIN + self.penalty()
    }
}

struct Prep {
    n: usize,
    k: i64,
    ext_len: usize,
    size: usize,
    fx: Spectrum,
    fon: Spectrum,
    fv: Spectrum,
    sum_x2: f64,
    n_valid: usize,
}

fn fft_size(min_len: usize) -> usize {
    let mut s = 1;
    while s < min_len {
        s <<= 1;
    }
    s
}

fn prepare(speech: &[f32], max_offset_ms: i64, min_frames: usize) -> Option<Prep> {
    let n = speech.len();
    let valid: Vec<bool> = speech.iter().map(|v| !v.is_nan()).collect();
    let n_valid = valid.iter().filter(|v| **v).count();
    if n_valid < min_frames {
        return None;
    }
    let x = features(speech, &valid)?;
    let on = onsets(&x, &valid);
    let k = max_offset_ms / F;
    let ext_len = n + 2 * k as usize;
    let size = fft_size(ext_len + n);
    let fx = fft_forward(&x, size);
    let fon = fft_forward(&on, size);
    let vv: Vec<f64> = valid.iter().map(|v| if *v { 1.0 } else { 0.0 }).collect();
    let fv = fft_forward(&vv, size);
    let sum_x2 = x.iter().map(|v| v * v).sum();
    Some(Prep { n, k, ext_len, size, fx, fon, fv, sum_x2, n_valid })
}

/// speech: okviri govora (NaN = bez podataka) počev od okvira first_frame (vreme = okvir × 20 ms);
/// starts/ends: natpisi titla u ms (sortirani po početku).
pub fn solve(speech: &[f32], first_frame: i64, starts: &[i64], ends: &[i64], max_offset_ms: i64, scales: &[f64], min_frames: usize) -> Option<SubSyncResult> {
    if starts.is_empty() {
        return None;
    }
    let p = prepare(speech, max_offset_ms, min_frames)?;
    // Normalna brzina ima prednost: druga brzina mora da bude jasno bolja.
    let mut best: Option<SubSyncResult> = None;
    for &scale in scales {
        let Some(r) = solve_scale(&p, first_frame, starts, ends, scale) else { continue };
        best = Some(match best {
            None => r,
            Some(b) => {
                if scale == 1.0 {
                    if r.margin + 1.0 >= b.margin {
                        r
                    } else {
                        b
                    }
                } else if b.scale == 1.0 {
                    if r.margin > b.margin + 1.0 {
                        r
                    } else {
                        b
                    }
                } else if r.margin > b.margin {
                    r
                } else {
                    b
                }
            }
        });
    }
    best
}

pub fn solve_default(speech: &[f32], first_frame: i64, starts: &[i64], ends: &[i64], scales: &[f64]) -> Option<SubSyncResult> {
    solve(speech, first_frame, starts, ends, 90_000, scales, 25 * 50)
}

/// Unakrsna provera: koliko pomak podržava SVAKA polovina prozora posebno (vraća slabiju).
pub fn support(speech: &[f32], first_frame: i64, starts: &[i64], ends: &[i64], offset_ms: i64, scale: f64, max_offset_ms: i64) -> f64 {
    // Polovine po ODSLUŠANOM zvuku, ne po vremenu.
    let total = speech.iter().filter(|v| !v.is_nan()).count();
    let mut half = speech.len() / 2;
    let mut seen = 0;
    for (i, v) in speech.iter().enumerate() {
        if !v.is_nan() {
            seen += 1;
        }
        if seen * 2 >= total {
            half = i + 1;
            break;
        }
    }
    let mut worst = f64::INFINITY;
    for part in 0..2 {
        let (from, to) = if part == 0 { (0, half) } else { (half, speech.len()) };
        let sub = &speech[from..to];
        let Some((z, k)) = z_curve(sub, first_frame + from as i64, starts, ends, max_offset_ms, scale, 10 * 50) else { return 0.0 };
        let j = k - offset_ms / F;
        let v = if j >= 0 && (j as usize) < z.len() {
            // ±40 ms tolerancije (pola prozora ima manje preciznosti)
            let mut m = z[j as usize];
            for q in j - 2..=j + 2 {
                if q >= 0 && (q as usize) < z.len() {
                    m = m.max(z[q as usize]);
                }
            }
            m
        } else {
            0.0
        };
        worst = worst.min(v);
    }
    worst
}

/// z-kriva kombinovanog skora za sve pomake (indeks j = k − pomak u okvirima) i k.
pub fn z_curve(speech: &[f32], first_frame: i64, starts: &[i64], ends: &[i64], max_offset_ms: i64, scale: f64, min_frames: usize) -> Option<(Vec<f64>, i64)> {
    let p = prepare(speech, max_offset_ms, min_frames)?;
    let z = curve(&p, first_frame, starts, ends, scale)?;
    Some((z, p.k))
}

/// Maksimalan z-skor u z-krivi oko zadatog pomaka (u okviru ±tol_frames okvira).
pub fn z_at_offset(z: &[f64], k: i64, offset_ms: i64, tol_frames: i64) -> f64 {
    let j = k - offset_ms / F;
    let mut best = f64::NEG_INFINITY;
    for q in (j - tol_frames)..=(j + tol_frames) {
        if q >= 0 && (q as usize) < z.len() {
            best = best.max(z[q as usize]);
        }
    }
    if best == f64::NEG_INFINITY { 0.0 } else { best }
}

/// Najbolji pomak, njegov z-skor i margina (razlika do drugog najboljeg vrha van ±1 s) iz z-krive.
pub fn peak_of_curve(z: &[f64], k: i64) -> Option<(i64, f64, f64)> {
    if z.is_empty() {
        return None;
    }
    let mut bj = 0;
    for j in 1..z.len() {
        if z[j] > z[bj] {
            bj = j;
        }
    }
    let mut second = f64::NEG_INFINITY;
    for (j, zj) in z.iter().enumerate() {
        if (j as i64 - bj as i64).abs() > EXCL && *zj > second {
            second = *zj;
        }
    }
    if second == f64::NEG_INFINITY {
        return None;
    }
    let d = k - bj as i64;
    Some((d * F, z[bj], z[bj] - second))
}

/// Koliko govornih natpisa pada unutar opsega [from_ms, to_ms] za dati pomak i brzinu.
pub fn cues_in_window(starts: &[i64], ends: &[i64], from_ms: i64, to_ms: i64, offset_ms: i64, scale: f64) -> usize {
    if starts.is_empty() || to_ms <= from_ms {
        return 0;
    }
    let sub_lo = ((from_ms - offset_ms) as f64 / scale) as i64;
    let sub_hi = ((to_ms - offset_ms) as f64 / scale) as i64;
    let lo = ends.partition_point(|&e| e < sub_lo);
    let mut cnt = 0;
    for i in lo..starts.len() {
        if starts[i] > sub_hi {
            break;
        }
        if ends[i] >= sub_lo {
            cnt += 1;
        }
    }
    cnt
}

fn solve_scale(p: &Prep, first_frame: i64, starts: &[i64], ends: &[i64], scale: f64) -> Option<SubSyncResult> {
    let z = curve(p, first_frame, starts, ends, scale)?;
    let m = z.len();
    let mut bj = 0;
    for j in 1..m {
        if z[j] > z[bj] {
            bj = j;
        }
    }
    let mut second = f64::NEG_INFINITY;
    for (j, zj) in z.iter().enumerate() {
        if (j as i64 - bj as i64).abs() > EXCL && *zj > second {
            second = *zj;
        }
    }
    if second == f64::NEG_INFINITY {
        return None;
    }
    // j = k − d (d = pomak u okvirima): titl prikazan u trenutku t = natpis + d.
    let d = p.k - bj as i64;
    Some(SubSyncResult { offset_ms: d * F, scale, margin: z[bj] - second, frames: p.n_valid })
}

fn floor_div(v: f64, f: i64) -> i64 {
    (v / f as f64).floor() as i64
}

fn curve(p: &Prep, first_frame: i64, starts: &[i64], ends: &[i64], scale: f64) -> Option<Vec<f64>> {
    let (k, ext_len, size) = (p.k, p.ext_len, p.size);
    // Natpisi u vremenu videa (pomak 0) na produženom opsegu [first − k, first + n + k).
    let base = first_frame - k;
    let mut ext = vec![0.0; ext_len];
    let mut imp = vec![0.0; ext_len];
    for i in 0..starts.len() {
        let len = (ends[i] - starts[i]).max(0);
        // Natpis ostaje i posle govora: poslednja četvrtina (najviše 1 s) se ne računa.
        let e = ends[i] - (len / 4).min(1_000);
        let a = floor_div(starts[i] as f64 * scale, F) - base;
        let b = floor_div(e as f64 * scale, F) - base;
        if a >= 0 && (a as usize) < ext_len {
            imp[a as usize] = 1.0;
        }
        let mut t = a.max(0);
        while t < b.min(ext_len as i64) {
            ext[t as usize] = 1.0;
            t += 1;
        }
    }
    let fe = fft_forward(&ext, size);
    let fi = fft_forward(&imp, size);
    let c_mask = correlate(&p.fx, &fe, size); // Σ x(t)·ext(t+j)
    let c_cnt = correlate(&p.fv, &fe, size); // Σ važeći(t)·ext(t+j)
    let c_on = correlate(&p.fon, &fi, size); // Σ početak_govora(t)·imp(t+j)
    let c_imp = correlate(&p.fv, &fi, size); // broj početaka natpisa u prozoru
    let m = (2 * k + 1) as usize;
    let mut mask = vec![0.0; m];
    let mut onset = vec![0.0; m];
    let nv = p.n_valid as f64;
    for j in 0..m {
        let cnt = c_cnt[j];
        let var_s = cnt - cnt * cnt / nv;
        mask[j] = if var_s > 1.0 && p.sum_x2 > 0.0 { c_mask[j] / (p.sum_x2 * var_s).sqrt() } else { 0.0 };
        let ni = c_imp[j];
        onset[j] = if ni >= 1.0 { c_on[j] / ni.sqrt() } else { 0.0 };
    }
    let _ = p.n;
    let zm = far_z(&mask);
    let zo = far_z(&onset);
    let comb: Vec<f64> = zm.iter().zip(zo.iter()).map(|(a, b)| a + b).collect();
    Some(far_z(&comb))
}

/// z-vrednosti u odnosu na pomake dalje od ±1 s od najvećeg.
fn far_z(v: &[f64]) -> Vec<f64> {
    let mut b = 0;
    for j in 1..v.len() {
        if v[j] > v[b] {
            b = j;
        }
    }
    let far = |j: usize| (j as i64 - b as i64).abs() > EXCL;
    let mut mean = 0.0;
    let mut cnt = 0;
    for (j, x) in v.iter().enumerate() {
        if far(j) {
            mean += x;
            cnt += 1;
        }
    }
    if cnt == 0 {
        return vec![0.0; v.len()];
    }
    mean /= cnt as f64;
    let mut sd = 0.0;
    for (j, x) in v.iter().enumerate() {
        if far(j) {
            sd += (x - mean) * (x - mean);
        }
    }
    let sd = (sd / cnt as f64).sqrt() + 1e-9;
    v.iter().map(|x| (x - mean) / sd).collect()
}

/// Govorni signal: (jačina − klizni prosek 6 s) + 0,6 × treperenje (prosek |razlike susednih
/// okvira| na 260 ms). Oba robusno normalizovana (medijana/MAD), ograničena na ±3, srednja vrednost 0.
pub fn features(e: &[f32], valid: &[bool]) -> Option<Vec<f64>> {
    let n = e.len();
    let mut ps = vec![0.0; n + 1];
    let mut pc = vec![0i64; n + 1];
    for i in 0..n {
        ps[i + 1] = ps[i] + if valid[i] { e[i] as f64 } else { 0.0 };
        pc[i + 1] = pc[i] + valid[i] as i64;
    }
    let mut base = vec![0.0; n];
    for i in 0..n {
        if valid[i] {
            let lo = i.saturating_sub(150);
            let hi = n.min(i + 151);
            base[i] = e[i] as f64 - (ps[hi] - ps[lo]) / (pc[hi] - pc[lo]) as f64;
        }
    }
    let mut diff = vec![0.0; n];
    let mut dv = vec![false; n];
    for i in 1..n {
        if valid[i] && valid[i - 1] {
            diff[i] = (e[i] - e[i - 1]).abs() as f64;
            dv[i] = true;
        }
    }
    let mut ds = vec![0.0; n + 1];
    let mut dc = vec![0i64; n + 1];
    for i in 0..n {
        ds[i + 1] = ds[i] + if dv[i] { diff[i] } else { 0.0 };
        dc[i + 1] = dc[i] + dv[i] as i64;
    }
    let mut md = vec![0.0; n];
    for i in 0..n {
        if valid[i] {
            let lo = i.saturating_sub(6);
            let hi = n.min(i + 7);
            let c = dc[hi] - dc[lo];
            md[i] = if c > 0 { (ds[hi] - ds[lo]) / c as f64 } else { 0.0 };
        }
    }
    let zb = robust_z(&base, valid)?;
    let zmd = robust_z(&md, valid)?;
    let mut x = vec![0.0; n];
    let mut sum = 0.0;
    let mut cnt = 0;
    for i in 0..n {
        if valid[i] {
            x[i] = (zb[i] + 0.6 * zmd[i]).clamp(-4.0, 4.0);
            sum += x[i];
            cnt += 1;
        }
    }
    let mean = sum / cnt as f64;
    for i in 0..n {
        if valid[i] {
            x[i] -= mean;
        }
    }
    Some(x)
}

fn robust_z(v: &[f64], valid: &[bool]) -> Option<Vec<f64>> {
    let mut vals: Vec<f64> = v.iter().zip(valid.iter()).filter(|(_, ok)| **ok).map(|(x, _)| *x).collect();
    if vals.len() < 50 {
        return None;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let med = vals[vals.len() / 2];
    let mut dev: Vec<f64> = vals.iter().map(|x| (x - med).abs()).collect();
    dev.sort_by(|a, b| a.total_cmp(b));
    let mad = dev[dev.len() / 2] * 1.4826 + 1e-6;
    Some(v.iter().zip(valid.iter()).map(|(x, ok)| if *ok { ((x - med) / mad).clamp(-3.0, 3.0) } else { 0.0 }).collect())
}

/// Početak govora: prosek narednih 200 ms minus prosek prethodnih 300 ms (samo rast), ±20 ms.
pub fn onsets(x: &[f64], valid: &[bool]) -> Vec<f64> {
    let n = x.len();
    let mut ps = vec![0.0; n + 1];
    for i in 0..n {
        ps[i + 1] = ps[i] + x[i];
    }
    let mut raw = vec![0.0; n];
    for i in 0..n {
        if !valid[i] {
            continue;
        }
        let a1 = i;
        let b1 = n.min(i + 10);
        let a0 = i.saturating_sub(15);
        if b1 - a1 < 5 || i - a0 < 8 {
            continue;
        }
        let after = (ps[b1] - ps[a1]) / (b1 - a1) as f64;
        let before = (ps[i] - ps[a0]) / (i - a0) as f64;
        raw[i] = (after - before).max(0.0);
    }
    (0..n)
        .map(|i| raw[i].max((if i > 0 { raw[i - 1] } else { 0.0 }).max(if i + 1 < n { raw[i + 1] } else { 0.0 })))
        .collect()
}

/// Za prikaz: "+2,4 s" / "−0,8 s".
pub fn label(offset_ms: i64) -> String {
    let sign = if offset_ms > 0 {
        "+"
    } else if offset_ms < 0 {
        "−"
    } else {
        ""
    };
    format!("{sign}{:.1} s", offset_ms.abs() as f64 / 1000.0).replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sintetički govor: slogovi sa pauzama; titl pomeren za +2,4 s mora da se nađe.
    #[test]
    fn finds_offset() {
        let mut rng = 12345u64;
        let mut rnd = || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((rng >> 33) as f64) / (1u64 << 31) as f64
        };
        let frames = 15_000; // 5 min
        let mut speech = vec![-6.0f32; frames];
        let (mut starts, mut ends) = (vec![], vec![]);
        let mut t = 100;
        while t < frames - 400 {
            let len = 60 + (rnd() * 150.0) as usize;
            for f in t..(t + len).min(frames) {
                speech[f] = (-2.0 + rnd() * 1.5 - if (f / 9) % 2 == 0 { 1.2 } else { 0.0 }) as f32;
            }
            // titl kasni 2,4 s za govorom: natpis = govor − 2400 ms
            starts.push(t as i64 * 20 - 2400);
            ends.push((t + len) as i64 * 20 - 2400);
            t += len + 40 + (rnd() * 200.0) as usize;
        }
        let r = solve_default(&speech, 0, &starts, &ends, &[1.0]).unwrap();
        // Python referenca (subsync.py) na istim podacima: 2420 ms, margin 21,03
        assert_eq!(r.offset_ms, 2420, "{r:?}");
        assert!((r.margin - 21.03).abs() < 0.05);
        assert!(r.confident());
        assert_eq!(label(2400), "+2,4 s");
        assert_eq!(label(-800), "−0,8 s");
    }

    #[test]
    fn timeline() {
        let tl = SpeechTimeline::new();
        tl.put(5, 1.0);
        tl.put(6, 1.0);
        tl.put(3001, 2.0);
        assert_eq!(tl.count(0, 4000), 3);
        assert_eq!(tl.last_filled_frame(), 3001);
        assert_eq!(tl.filled_until(5, 100), 7);
        let c = tl.copy(4, 8);
        assert!(c[0].is_nan() && c[1] == 1.0);
    }

    /// 5.1 surround: centralni kanal (dijalog) mora imati višu vrednost od istog tona kad grmi u L/R (orkestar/efekti),
    /// a duboka tutnjava (80 Hz) mora biti snažno prigušena u odnosu na glas (1000 Hz).
    #[test]
    fn speech_meter_discriminates_speech_from_rumble_and_lr_music() {
        let sr = 16_000i64;
        let ch = 6usize; // 5.1: FL, FR, FC, LFE, SL, SR
        let n_samp = 320 * 4; // 80 ms
        let mut meter = SpeechMeter::default();
        assert!(meter.configure(sr, ch));

        // 1) Čist dijalog u centralnom kanalu (1 kHz)
        let tl_voice = SpeechTimeline::new();
        let mut buf = vec![0i16; n_samp * ch];
        for i in 0..n_samp {
            let s = (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / sr as f64).sin();
            buf[i * ch + 2] = (s * 12000.0) as i16;
        }
        meter.process(&buf, 0, &tl_voice);
        let voice_v = tl_voice.copy(1, 3)[0];

        // 2) Glasna muzika u L/R sa malim curenjem u centar
        meter.reset();
        let tl_music = SpeechTimeline::new();
        let mut buf_m = vec![0i16; n_samp * ch];
        for i in 0..n_samp {
            let s = (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / sr as f64).sin();
            buf_m[i * ch] = (s * 24000.0) as i16;
            buf_m[i * ch + 1] = (s * 24000.0) as i16;
            buf_m[i * ch + 2] = (s * 6000.0) as i16;
        }
        meter.process(&buf_m, 0, &tl_music);
        let music_v = tl_music.copy(1, 3)[0];

        // 3) Duboka tutnjava / eksplozija (80 Hz) u centralnom kanalu
        meter.reset();
        let tl_rumble = SpeechTimeline::new();
        let mut buf_r = vec![0i16; n_samp * ch];
        for i in 0..n_samp {
            let s = (2.0 * std::f64::consts::PI * 80.0 * i as f64 / sr as f64).sin();
            buf_r[i * ch + 2] = (s * 20000.0) as i16;
        }
        meter.process(&buf_r, 0, &tl_rumble);
        let rumble_v = tl_rumble.copy(1, 3)[0];

        assert!(voice_v > music_v + 0.5, "voice={voice_v} music={music_v}");
        assert!(voice_v > rumble_v + 1.5, "voice={voice_v} rumble={rumble_v}");
    }
}
