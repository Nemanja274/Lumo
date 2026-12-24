//! Slike (posteri, pozadine): preuzimanje preko HTTP keša jezgra, dekodiranje i smanjenje na
//! veličinu prikaza u pozadinskim nitima, keš u memoriji (najduže nekorišćene se izbacuju).
//! Slint traži sliku sa Images.get(url, verzija); kad stigne nova slika (ili se keš isprazni)
//! verzija raste tako da Slint i Skia oslobode stare bafere.

use parking_lot::{Condvar, Mutex};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

struct Req {
    url: String,
    w: u32,
    h: u32,
}

struct Queue {
    items: Mutex<Vec<Req>>,
    cv: Condvar,
}

fn queue() -> &'static Queue {
    static Q: OnceLock<Queue> = OnceLock::new();
    Q.get_or_init(|| Queue { items: Mutex::new(vec![]), cv: Condvar::new() })
}

struct Entry {
    img: Image,
    bytes: usize,
    used: u64,
    /// veličina izvora i razmera u kešu (ista slika služi za svaki okvir: poster, pozadina…)
    src_w: u32,
    src_h: u32,
    scale: f64,
}

pub struct Images {
    cache: HashMap<String, Entry>,
    pending: HashSet<String>,
    failed: HashSet<String>,
    total: usize,
    cap: usize,
    tick: u64,
    pub on_version: Option<Box<dyn Fn()>>,
    bump_scheduled: bool,
    suspended: bool,
}

thread_local! {
    static IMAGES: RefCell<Option<Rc<RefCell<Images>>>> = const { RefCell::new(None) };
}

pub fn images() -> Rc<RefCell<Images>> {
    IMAGES.with(|i| {
        i.borrow_mut()
            .get_or_insert_with(|| {
                start_workers();
                Rc::new(RefCell::new(Images {
                    cache: HashMap::new(),
                    pending: HashSet::new(),
                    failed: HashSet::new(),
                    total: 0,
                    cap: default_cap(),
                    tick: 0,
                    on_version: None,
                    bump_scheduled: false,
                    suspended: false,
                }))
            })
            .clone()
    })
}

fn default_cap() -> usize {
    if lumo_core::prefs::is_low_ram_android() {
        // <= 1.5 GB RAM / 32-bit projektori i TV stick-ovi: 18 MB drži sve vidljive i susedne
        // postere na 1080p ekranu bez izbacivanja/treperenja, a pri otvaranju plejera se prazni na 0 MB.
        18 << 20
    } else if cfg!(target_os = "android") {
        let ram = lumo_core::prefs::total_ram_bytes();
        // <= 2 GB RAM uređaji: 20 MB; ostali Android uređaji: 28 MB
        if ram > 0 && ram < (5 << 29) {
            20 << 20
        } else {
            28 << 20
        }
    } else {
        112 << 20
    }
}

/// Ultra režim (slab uređaj): manje slika u memoriji.
pub fn set_low_memory(low: bool) {
    let im = images();
    let mut g = im.borrow_mut();
    g.cap = if low {
        if cfg!(target_os = "android") {
            14 << 20
        } else {
            20 << 20
        }
    } else {
        default_cap()
    };
    if g.evict() {
        g.schedule_bump();
    }
}

/// Pozadina (Android): prazni keš slika u RAM-u i zaustavlja nove zahteve dok se prozor ne vrati.
pub fn set_suspended(ui: Option<&crate::MainWindow>, on: bool) {
    {
        let im = images();
        let mut g = im.borrow_mut();
        if g.suspended == on && (!on || g.cache.is_empty()) {
            return;
        }
        g.suspended = on;
        if on {
            let mut q = queue().items.lock();
            for r in q.drain(..) {
                g.pending.remove(&r.url);
            }
            drop(q);
            g.cache.clear();
            g.total = 0;
            g.failed.clear();
        }
    }
    if let Some(u) = ui {
        let g = u.global::<crate::Images>();
        if on {
            g.set_suspended(true);
            g.set_version(g.get_version().wrapping_add(1));
        } else {
            g.set_version(g.get_version().wrapping_add(1));
            g.set_suspended(false);
        }
    }
}

/// Na Androidu ograničava traženu dimenziju na najviše 1280 px uz očuvanje odnosa stranica
/// (pozadina od 4K iza zatamnjenja zauzme ~3.5 MB umesto 33 MB, a posteri ostaju u punoj oštrini).
fn normalize_dims(w: u32, h: u32) -> (u32, u32) {
    if cfg!(target_os = "android") {
        let max_dim: u32 = if lumo_core::prefs::is_low_ram_android() { 768 } else { 1280 };
        let m = w.max(h);
        if m > max_dim {
            let s = max_dim as f64 / m as f64;
            let nw = ((w as f64 * s).round() as u32).max(1);
            let nh = ((h as f64 * s).round() as u32).max(1);
            return (nw, nh);
        }
    }
    (w, h)
}

fn start_workers() {
    let (n, stack) = if lumo_core::prefs::is_low_ram_android() {
        (2, 256 * 1024)
    } else if cfg!(target_os = "android") {
        (2, 512 * 1024)
    } else {
        (6, 1 << 20)
    };
    for i in 0..n {
        let _ = std::thread::Builder::new().name(format!("lumo-img-{i}")).stack_size(stack).spawn(worker);
    }
}

fn worker() {
    let q = queue();
    loop {
        let req = {
            let mut g = q.items.lock();
            loop {
                // najnoviji zahtev prvi (ono što je upravo na ekranu)
                if let Some(r) = g.pop() {
                    break r;
                }
                q.cv.wait(&mut g);
            }
        };
        let res = load(&req.url, req.w, req.h);
        let url = req.url.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let im = images();
            let mut g = im.borrow_mut();
            g.pending.remove(&url);
            if g.suspended {
                return;
            }
            match res {
                Some((buf, src_w, src_h)) => {
                    let bytes = buf.width() as usize * buf.height() as usize * 4;
                    let scale = buf.width() as f64 / src_w.max(1) as f64;
                    let img = Image::from_rgba8(buf);
                    g.tick += 1;
                    let used = g.tick;
                    if let Some(old) = g.cache.insert(url, Entry { img, bytes, used, src_w, src_h, scale }) {
                        g.total -= old.bytes;
                    }
                    g.total += bytes;
                    g.evict();
                    g.schedule_bump();
                }
                None => {
                    g.failed.insert(url);
                }
            }
        });
    }
}

/// Razmera izvora (sw×sh) koja pokriva okvir w×h bez uvećanja; 0 = izvorna veličina do max(w, h).
fn cover_scale(sw: u32, sh: u32, w: u32, h: u32) -> f64 {
    let s = if w == 0 || h == 0 {
        w.max(h) as f64 / sw.max(sh).max(1) as f64
    } else {
        (w as f64 / sw.max(1) as f64).max(h as f64 / sh.max(1) as f64)
    };
    s.min(1.0)
}

/// Preuzimanje + dekodiranje + smanjenje tako da slika pokrije okvir (odnos stranica izvora ostaje;
/// višak seče `image-fit: cover` pri crtanju). Ista slika tako služi za svaki oblik okvira — poster
/// koji je negde i pozadina ne ostaje isečen za drugi oblik. Vraća i veličinu izvora.
fn load(url: &str, w: u32, h: u32) -> Option<(SharedPixelBuffer<Rgba8Pixel>, u32, u32)> {
    let data = if let Some(p) = url.strip_prefix("file://") {
        std::fs::read(p).ok()?
    } else {
        lumo_core::http::get_bytes(url, 20_000, 12 << 20, &[], true).ok()?
    };
    let img = image::load_from_memory(&data).ok()?.to_rgba8();
    let (sw, sh) = img.dimensions();
    if sw == 0 || sh == 0 {
        return None;
    }
    let s = cover_scale(sw, sh, w, h);
    let tw = ((sw as f64 * s).round() as u32).clamp(1, sw);
    let th = ((sh as f64 * s).round() as u32).clamp(1, sh);
    if tw == sw && th == sh {
        // ne uvećava se i ne menja: izvorna veličina
        return Some((SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), sw, sh), sw, sh));
    }
    let src = fast_image_resize::images::Image::from_vec_u8(sw, sh, img.into_raw(), fast_image_resize::PixelType::U8x4).ok()?;
    let mut dst = fast_image_resize::images::Image::new(tw, th, fast_image_resize::PixelType::U8x4);
    let opts = fast_image_resize::ResizeOptions::new()
        .resize_alg(fast_image_resize::ResizeAlg::Convolution(fast_image_resize::FilterType::Bilinear));
    fast_image_resize::Resizer::new().resize(&src, &mut dst, &opts).ok()?;
    Some((SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(dst.buffer(), tw, th), sw, sh))
}

impl Images {
    fn evict(&mut self) -> bool {
        if self.total <= self.cap {
            return false;
        }
        let mut v: Vec<(u64, String)> = self.cache.iter().map(|(k, e)| (e.used, k.clone())).collect();
        v.sort();
        let mut removed = false;
        for (_, k) in v {
            if self.total <= self.cap * 8 / 10 {
                break;
            }
            if let Some(e) = self.cache.remove(&k) {
                self.total -= e.bytes;
                removed = true;
            }
        }
        removed
    }

    fn schedule_bump(&mut self) {
        if self.bump_scheduled {
            return;
        }
        self.bump_scheduled = true;
        // više slika koje stignu zajedno -> jedno osvežavanje
        slint::Timer::single_shot(std::time::Duration::from_millis(30), || {
            let im = images();
            let cb = {
                let mut g = im.borrow_mut();
                g.bump_scheduled = false;
                g.on_version.take()
            };
            if let Some(cb) = cb {
                cb();
                im.borrow_mut().on_version = Some(cb);
            }
        });
    }

    /// Slika iz keša (prazna dok ne stigne).
    pub fn get(&mut self, url: &str) -> Image {
        if url.is_empty() || self.suspended {
            return Image::default();
        }
        self.tick += 1;
        let t = self.tick;
        match self.cache.get_mut(url) {
            Some(e) => {
                e.used = t;
                e.img.clone()
            }
            None => Image::default(),
        }
    }

    pub fn has(&self, url: &str) -> bool {
        self.cache.contains_key(url)
    }

    pub fn is_suspended(&self) -> bool {
        self.suspended
    }

    /// Zahtev za sliku date veličine (fizički pikseli; 0 = izvorna veličina do max).
    pub fn want(&mut self, url: &str, w: u32, h: u32) {
        if self.suspended || url.is_empty() || self.pending.contains(url) || self.failed.contains(url) {
            return;
        }
        let (w, h) = normalize_dims(w, h);
        if let Some(e) = self.cache.get(url) {
            // dovoljno velika za ovaj okvir (bilo kog oblika); ~3 % tolerancije kao ranije 8 px
            if e.scale * 1.03 + 0.001 >= cover_scale(e.src_w, e.src_h, w, h) {
                return;
            }
        }
        self.pending.insert(url.to_string());
        let q = queue();
        let mut g = q.items.lock();
        g.push(Req { url: url.to_string(), w, h });
        // red ne raste bez kraja (brzo listanje): najstariji zahtevi otpadaju
        let limit = if cfg!(target_os = "android") { 160 } else { 400 };
        if g.len() > limit {
            let n = g.len() - limit;
            let drop: Vec<Req> = g.drain(..n).collect();
            for r in drop {
                self.pending.remove(&r.url);
            }
        }
        q.cv.notify_one();
    }

    /// Smanjuje keš na zadati razlomak kapaciteta (npr. 4 = zadrži najnovijih 25 % slika na ekranu).
    pub fn trim_to_fraction(&mut self, denom: usize) {
        let target = if denom == 0 { 0 } else { self.cap / denom };
        if self.total <= target {
            return;
        }
        let mut v: Vec<(u64, String)> = self.cache.iter().map(|(k, e)| (e.used, k.clone())).collect();
        v.sort();
        let mut removed = false;
        for (_, k) in v {
            if self.total <= target {
                break;
            }
            if let Some(e) = self.cache.remove(&k) {
                self.total -= e.bytes;
                removed = true;
            }
        }
        if removed {
            self.schedule_bump();
        }
    }

    pub fn clear(&mut self) {
        let had = !self.cache.is_empty();
        self.cache.clear();
        self.total = 0;
        self.failed.clear();
        if had {
            self.schedule_bump();
        }
    }
}

#[allow(dead_code)]
fn _assert_send() {
    fn s<T: Send>() {}
    s::<SharedPixelBuffer<Rgba8Pixel>>();
    let _ = Arc::new(0);
}
