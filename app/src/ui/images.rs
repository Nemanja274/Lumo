//! Slike (posteri, pozadine): preuzimanje preko HTTP keša jezgra, dekodiranje i smanjenje na
//! veličinu prikaza u pozadinskim nitima, keš u memoriji (najduže nekorišćene se izbacuju).
//! Slint traži sliku sa Images.get(url, verzija); kad stigne nova slika (ili se keš isprazni)
//! verzija raste tako da Slint i Skia oslobode stare bafere.

use parking_lot::{Condvar, Mutex};
use slint::{ComponentHandle, Image, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};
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
        160 << 20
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
        (4, 1 << 20)
    };
    for i in 0..n {
        let _ = std::thread::Builder::new().name(format!("lumo-img-{i}")).stack_size(stack).spawn(worker);
    }
}

enum Decoded {
    Rgb(SharedPixelBuffer<Rgb8Pixel>),
    Rgba(SharedPixelBuffer<Rgba8Pixel>),
}

impl Decoded {
    fn into_image_and_meta(self) -> (Image, u32, usize) {
        match self {
            Decoded::Rgb(buf) => {
                let w = buf.width();
                let bytes = w as usize * buf.height() as usize * 3;
                (Image::from_rgb8(buf), w, bytes)
            }
            Decoded::Rgba(buf) => {
                let w = buf.width();
                let bytes = w as usize * buf.height() as usize * 4;
                (Image::from_rgba8(buf), w, bytes)
            }
        }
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
                Some((decoded, src_w, src_h)) => {
                    let (img, w, bytes) = decoded.into_image_and_meta();
                    let scale = w as f64 / src_w.max(1) as f64;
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

/// Podizanje URL-ova poznatih servisa (metahub.space, TMDB, IMDb/Amazon) na najviši kvalitet,
/// uz automatski fallback na srednju i originalnu adresu ako veća slika ne postoji.
fn candidate_urls(url: &str, req_w: u32, req_h: u32) -> Vec<String> {
    candidate_urls_for(url, req_w, req_h, lumo_core::prefs::is_low_ram_android())
}

fn candidate_urls_for(url: &str, req_w: u32, req_h: u32, low_ram: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(3);
    let mut push_unique = |s: String| {
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    };
    let req_max = req_w.max(req_h);
    // Na slabom Androidu za male kartice (<= 420 px) traži najbližu oštru rezoluciju (500–600 px > 420 px):
    // vizuelno 100% jednako oštro na ekranu, a ~2,5–3× manji privremeni RAM/CPU pri dekodiranju.
    let compact_card = low_ram && req_max > 0 && req_max <= 420;

    if url.contains("metahub.space/") {
        if url.contains("/poster/small/") {
            push_unique(url.replacen("/poster/small/", "/poster/large/", 1));
            push_unique(url.replacen("/poster/small/", "/poster/medium/", 1));
        } else if url.contains("/poster/medium/") {
            push_unique(url.replacen("/poster/medium/", "/poster/large/", 1));
        } else if url.contains("/background/small/") {
            push_unique(url.replacen("/background/small/", "/background/large/", 1));
            push_unique(url.replacen("/background/small/", "/background/medium/", 1));
        } else if url.contains("/background/medium/") {
            push_unique(url.replacen("/background/medium/", "/background/large/", 1));
        } else if url.contains("/logo/small/") {
            push_unique(url.replacen("/logo/small/", "/logo/large/", 1));
            push_unique(url.replacen("/logo/small/", "/logo/medium/", 1));
        }
    } else if url.contains("image.tmdb.org/t/p/") {
        for small in ["/w92/", "/w154/", "/w185/", "/w300/", "/w342/", "/w500/"] {
            if url.contains(small) {
                if compact_card {
                    if small != "/w500/" {
                        push_unique(url.replacen(small, "/w500/", 1));
                    }
                } else {
                    if req_max > 780 {
                        push_unique(url.replacen(small, "/w1280/", 1));
                    }
                    push_unique(url.replacen(small, "/w780/", 1));
                }
                break;
            }
        }
    } else if (url.contains("m.media-amazon.com/images/") || url.contains("ia.media-imdb.com/images/")) && url.contains("._V1_") {
        if let Some(v1_pos) = url.find("._V1_") {
            let tail = &url[v1_pos + 5..];
            if let Some(dot_rel) = tail.rfind('.') {
                let params = &tail[..dot_rel];
                let ext = &tail[dot_rel..];
                if !params.is_empty() && !params.contains("SX1000") && !params.contains("SY1000") && !params.contains("UX1000") {
                    if compact_card {
                        if !params.contains("SX600") && !params.contains("SY600") && !params.contains("UX600") {
                            push_unique(format!("{}._V1_SX600{}", &url[..v1_pos], ext));
                        }
                    } else {
                        push_unique(format!("{}._V1_SX1000{}", &url[..v1_pos], ext));
                    }
                }
            }
        }
    }

    push_unique(url.to_string());
    out
}

/// Preuzimanje + dekodiranje + smanjenje tako da slika pokrije okvir (odnos stranica izvora ostaje;
/// višak seče `image-fit: cover` pri crtanju). Neprozirne slike (JPEG i sl.) čuvamo u RGB8 (25% manje
/// RAM-a i 25% brži resize bez ikakve vizuelne razlike), a slike sa providnošću u RGBA8.
fn load(url: &str, w: u32, h: u32) -> Option<(Decoded, u32, u32)> {
    let dyn_img = if let Some(p) = url.strip_prefix("file://") {
        let data = std::fs::read(p).ok()?;
        image::load_from_memory(&data).ok()?
    } else {
        let mut decoded = None;
        for cand in candidate_urls(url, w, h) {
            if let Ok(data) = lumo_core::http::get_bytes(&cand, 20_000, 12 << 20, &[], true) {
                if let Ok(im) = image::load_from_memory(&data) {
                    decoded = Some(im);
                    break;
                }
            }
        }
        decoded?
    };
    // Desktop (FemtoVG) koristi RGB8 direktno (25% manje RAM-a i brži resize za neprozirne slike);
    // Android (Skia) ne podržava 3-bajtni RGB888 i interno bi pravio dodatnu RGBA8 kopiju, pa na
    // Androidu uvek čuvamo zero-copy RGBA8.
    let use_rgb8 = !cfg!(target_os = "android") && !dyn_img.color().has_alpha();
    let filter = if lumo_core::prefs::is_low_ram_android() {
        fast_image_resize::FilterType::CatmullRom
    } else {
        fast_image_resize::FilterType::Lanczos3
    };
    let opts = fast_image_resize::ResizeOptions::new().resize_alg(fast_image_resize::ResizeAlg::Convolution(filter));

    if use_rgb8 {
        let img = dyn_img.to_rgb8();
        let (sw, sh) = img.dimensions();
        if sw == 0 || sh == 0 {
            return None;
        }
        let s = cover_scale(sw, sh, w, h);
        let tw = ((sw as f64 * s).round() as u32).clamp(1, sw);
        let th = ((sh as f64 * s).round() as u32).clamp(1, sh);
        if tw == sw && th == sh {
            return Some((Decoded::Rgb(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(img.as_raw(), sw, sh)), sw, sh));
        }
        let src = fast_image_resize::images::Image::from_vec_u8(sw, sh, img.into_raw(), fast_image_resize::PixelType::U8x3).ok()?;
        let mut dst = fast_image_resize::images::Image::new(tw, th, fast_image_resize::PixelType::U8x3);
        fast_image_resize::Resizer::new().resize(&src, &mut dst, &opts).ok()?;
        return Some((Decoded::Rgb(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(dst.buffer(), tw, th)), sw, sh));
    }

    let img = dyn_img.to_rgba8();
    let (sw, sh) = img.dimensions();
    if sw == 0 || sh == 0 {
        return None;
    }
    let s = cover_scale(sw, sh, w, h);
    let tw = ((sw as f64 * s).round() as u32).clamp(1, sw);
    let th = ((sh as f64 * s).round() as u32).clamp(1, sh);
    if tw == sw && th == sh {
        return Some((Decoded::Rgba(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), sw, sh)), sw, sh));
    }
    let src = fast_image_resize::images::Image::from_vec_u8(sw, sh, img.into_raw(), fast_image_resize::PixelType::U8x4).ok()?;
    let mut dst = fast_image_resize::images::Image::new(tw, th, fast_image_resize::PixelType::U8x4);
    fast_image_resize::Resizer::new().resize(&src, &mut dst, &opts).ok()?;
    Some((Decoded::Rgba(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(dst.buffer(), tw, th)), sw, sh))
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
    s::<SharedPixelBuffer<Rgb8Pixel>>();
    s::<SharedPixelBuffer<Rgba8Pixel>>();
    let _ = Arc::new(0);
}

#[cfg(test)]
mod tests {
    use super::{candidate_urls, candidate_urls_for, load, Decoded};

    #[test]
    fn upgrades_metahub_posters_and_backgrounds() {
        let p = candidate_urls("https://images.metahub.space/poster/small/tt0141842/img", 300, 450);
        assert_eq!(
            p,
            vec![
                "https://images.metahub.space/poster/large/tt0141842/img",
                "https://images.metahub.space/poster/medium/tt0141842/img",
                "https://images.metahub.space/poster/small/tt0141842/img",
            ]
        );
        let pm = candidate_urls("https://images.metahub.space/poster/medium/tt0141842/img", 300, 450);
        assert_eq!(
            pm,
            vec![
                "https://images.metahub.space/poster/large/tt0141842/img",
                "https://images.metahub.space/poster/medium/tt0141842/img",
            ]
        );
        let bg = candidate_urls("https://images.metahub.space/background/small/tt0141842/img", 1920, 1080);
        assert_eq!(
            bg,
            vec![
                "https://images.metahub.space/background/large/tt0141842/img",
                "https://images.metahub.space/background/medium/tt0141842/img",
                "https://images.metahub.space/background/small/tt0141842/img",
            ]
        );
    }

    #[test]
    fn upgrades_tmdb_and_imdb() {
        let t1 = candidate_urls("https://image.tmdb.org/t/p/w185/abc.jpg", 300, 450);
        assert_eq!(t1, vec!["https://image.tmdb.org/t/p/w780/abc.jpg", "https://image.tmdb.org/t/p/w185/abc.jpg"]);

        let t2 = candidate_urls("https://image.tmdb.org/t/p/w300/bg.jpg", 1920, 1080);
        assert_eq!(
            t2,
            vec![
                "https://image.tmdb.org/t/p/w1280/bg.jpg",
                "https://image.tmdb.org/t/p/w780/bg.jpg",
                "https://image.tmdb.org/t/p/w300/bg.jpg",
            ]
        );

        let im = candidate_urls("https://m.media-amazon.com/images/M/MV5B._V1_SX300.jpg", 300, 450);
        assert_eq!(
            im,
            vec![
                "https://m.media-amazon.com/images/M/MV5B._V1_SX1000.jpg",
                "https://m.media-amazon.com/images/M/MV5B._V1_SX300.jpg",
            ]
        );
    }

    #[test]
    fn low_ram_compact_card_urls_and_rgb_vs_rgba_decode() {
        let t_small = candidate_urls_for("https://image.tmdb.org/t/p/w185/abc.jpg", 220, 330, true);
        assert_eq!(t_small, vec!["https://image.tmdb.org/t/p/w500/abc.jpg", "https://image.tmdb.org/t/p/w185/abc.jpg"]);
        let t_big = candidate_urls_for("https://image.tmdb.org/t/p/w185/abc.jpg", 768, 432, true);
        assert_eq!(t_big, vec!["https://image.tmdb.org/t/p/w780/abc.jpg", "https://image.tmdb.org/t/p/w185/abc.jpg"]);
        let im_small = candidate_urls_for("https://m.media-amazon.com/images/M/MV5B._V1_SX300.jpg", 220, 330, true);
        assert_eq!(im_small, vec!["https://m.media-amazon.com/images/M/MV5B._V1_SX600.jpg", "https://m.media-amazon.com/images/M/MV5B._V1_SX300.jpg"]);

        let dir = std::env::temp_dir().join(format!("lumo-img-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let rgb_path = dir.join("opaque.png");
        let rgba_path = dir.join("alpha.png");
        image::RgbImage::from_pixel(64, 96, image::Rgb([12, 34, 56])).save(&rgb_path).unwrap();
        image::RgbaImage::from_pixel(64, 96, image::Rgba([12, 34, 56, 128])).save(&rgba_path).unwrap();

        let (dec_rgb, sw, sh) = load(&format!("file://{}", rgb_path.display()), 32, 48).unwrap();
        assert_eq!((sw, sh), (64, 96));
        assert!(matches!(dec_rgb, Decoded::Rgb(ref b) if b.width() == 32 && b.height() == 48));

        let (dec_rgba, sw2, sh2) = load(&format!("file://{}", rgba_path.display()), 32, 48).unwrap();
        assert_eq!((sw2, sh2), (64, 96));
        assert!(matches!(dec_rgba, Decoded::Rgba(ref b) if b.width() == 32 && b.height() == 48));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
