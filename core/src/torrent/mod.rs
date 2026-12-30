//! Ugrađeni torrent engine nad librqbit-om (isto ponašanje kao TorrentEngine.kt / engine.py):
//! preuzima se samo izabrani fajl i to samo "klizni prozor" ispred pozicije gledanja, redom; lokalni
//! HTTP server (127.0.0.1) servira fajl plejeru sa podrškom za Range. Podaci se brišu posle gledanja.

pub mod engine;
pub mod server;

use std::path::Path;
use std::sync::OnceLock;

pub use engine::{engine, PreparedFile, Stage, TorrentError, TorrentStatus};

pub const VIDEO_EXT: [&str; 12] = ["mkv", "mp4", "m4v", "avi", "mov", "webm", "ts", "m2ts", "wmv", "flv", "mpg", "mpeg"];

pub const DEFAULT_TRACKERS: [&str; 7] = [
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.demonii.com:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://exodus.desync.com:6969/announce",
    "udp://explodie.org:6969/announce",
    "udp://tracker.openbittorrent.com:6969/announce",
];

/// Javni HTTP/HTTPS trackeri za SOCKS5 proxy režim (UDP trackeri se ne koriste jer bi zaobišli proxy).
pub const DEFAULT_HTTP_TRACKERS: [&str; 7] = [
    "http://tracker.opentrackr.org:1337/announce",
    "https://tracker.tamersunion.org:443/announce",
    "http://tracker.openbittorrent.com:80/announce",
    "http://tracker.gbitt.info:80/announce",
    "http://open.acgnxtracker.com:80/announce",
    "https://tracker.bt4g.com:443/announce",
    "http://tracker.mywaifu.best:6969/announce",
];

/// Zajednički tokio runtime za torrent (gledanje i preuzimanja).
pub fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        let low = crate::prefs::is_low_ram_android();
        let n = if low {
            1
        } else if cfg!(target_os = "android") {
            2
        } else {
            std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(2, 4)
        };
        let mut b = tokio::runtime::Builder::new_multi_thread();
        b.worker_threads(n)
            .thread_name("lumo-torrent")
            .max_blocking_threads(if low { 2 } else if cfg!(target_os = "android") { 6 } else { 16 })
            .enable_all();
        if cfg!(target_os = "android") {
            b.thread_stack_size(if low { 256 * 1024 } else { 512 * 1024 });
        }
        b.build().expect("tokio runtime")
    })
}

/// Normalizuje infoHash na 40 hex znakova (Stremio addoni ponekad šalju base32).
pub fn normalize_hash(raw: &str) -> String {
    let h = raw.trim();
    if h.len() == 40 {
        return h.to_lowercase();
    }
    if h.len() == 32 {
        const ALPHA: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let (mut buffer, mut bits) = (0u64, 0u32);
        let mut out = String::new();
        for c in h.to_uppercase().chars() {
            let Some(v) = ALPHA.find(c) else { return h.to_lowercase() };
            buffer = ((buffer << 5) | v as u64) & 0xFFFF_FFFF_FFFF;
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                out.push_str(&format!("{:02x}", (buffer >> bits) & 0xFF));
            }
        }
        return out;
    }
    h.to_lowercase()
}

/// Kao urllib.parse.quote_plus.
fn quote_plus(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || "_.-~".contains(c) {
            out.push(c);
        } else if c == ' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn magnet(hash: &str, trackers: &[String], name: Option<&str>) -> String {
    let mut sb = format!("magnet:?xt=urn:btih:{hash}");
    if let Some(n) = name.filter(|n| !n.trim().is_empty()) {
        sb.push_str(&format!("&dn={}", quote_plus(n)));
    }
    let socks_only = crate::privacy::active_socks_proxy().is_some();
    let defaults: &[&str] = if socks_only { &DEFAULT_HTTP_TRACKERS } else { &DEFAULT_TRACKERS };
    let mut seen: Vec<String> = vec![];
    for t in trackers.iter().map(|s| s.as_str()).chain(defaults.iter().copied()) {
        if socks_only && !t.starts_with("http://") && !t.starts_with("https://") {
            continue;
        }
        if !seen.iter().any(|x| x == t) {
            seen.push(t.to_string());
        }
    }
    for t in seen {
        sb.push_str(&format!("&tr={}", quote_plus(&t)));
    }
    sb
}

/// Trackeri iz Stremio "sources" ("tracker:udp://…", "dht:…").
pub fn trackers_from_sources(sources: &[String]) -> Vec<String> {
    sources.iter().filter_map(|s| s.strip_prefix("tracker:").map(String::from)).collect()
}

pub struct FileEntry {
    pub name: String,
    pub size: u64,
    pub pad: bool,
}

pub fn ext_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, e)) => e.to_lowercase(),
        None => String::new(),
    }
}

/// Izbor fajla: zadati indeks, pa ime iz izvora, pa najveći video fajl.
pub fn choose_file(files: &[FileEntry], file_idx: Option<i64>, hint: Option<&str>) -> Option<usize> {
    if let Some(i) = file_idx {
        if i >= 0 && (i as usize) < files.len() && !files[i as usize].pad {
            return Some(i as usize);
        }
    }
    if let Some(h) = hint.filter(|h| !h.trim().is_empty()) {
        let hl = h.to_lowercase();
        if let Some(i) = files.iter().position(|f| !f.pad && f.name.to_lowercase() == hl) {
            return Some(i);
        }
    }
    let (mut best, mut best_size, mut best_video) = (None, 0u64, false);
    for (i, f) in files.iter().enumerate() {
        if f.pad {
            continue;
        }
        let video = VIDEO_EXT.contains(&ext_of(&f.name).as_str());
        if best.is_none() || (video && !best_video) || (video == best_video && f.size > best_size) {
            best = Some(i);
            best_size = f.size;
            best_video = video;
        }
    }
    best
}

/// Slobodan prostor na disku (0 ako nije poznato).
pub fn free_space(path: &Path) -> u64 {
    let mut p = path.to_path_buf();
    while !p.exists() {
        if !p.pop() {
            return 0;
        }
    }
    sys_free_space(&p)
}

#[cfg(unix)]
fn sys_free_space(p: &Path) -> u64 {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) else { return 0 };
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut st) == 0 {
            st.f_bavail as u64 * st.f_frsize as u64
        } else {
            0
        }
    }
}

#[cfg(windows)]
fn sys_free_space(p: &Path) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    let w: Vec<u16> = p.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free: u64 = 0;
    unsafe {
        if windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(w.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) != 0 {
            free
        } else {
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hashes() {
        assert_eq!(normalize_hash("ABCDEF0123456789ABCDEF0123456789ABCDEF01"), "abcdef0123456789abcdef0123456789abcdef01");
        // base32 "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" = 20 nula
        assert_eq!(normalize_hash("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"), "0".repeat(40));
        let m = magnet("ab", &["udp://x:1/announce".into()], Some("A B"));
        assert!(m.starts_with("magnet:?xt=urn:btih:ab&dn=A+B&tr=udp%3A%2F%2Fx%3A1%2Fannounce"));
    }

    #[test]
    fn single_worker_multi_thread_supports_block_in_place() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let v = rt.block_on(async { tokio::task::block_in_place(|| 42u32) });
        assert_eq!(v, 42);
    }
}
