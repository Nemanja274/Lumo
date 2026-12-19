//! Režim privatnosti: enkriptovani DNS (DoH), anoniman User-Agent i BitTorrent otisak,
//! zabrana seedovanja (disable_upload), bez UPnP/LAN/dolaznih portova, opcioni SOCKS5/HTTP proxy
//! i blokada direktnog P2P-a bez proxija.

use parking_lot::RwLock;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const ANON_UA: &str = "Mozilla/5.0 (Windows NT 10.0; rv:128.0) Gecko/20100101 Firefox/128.0";

static ENABLED: AtomicBool = AtomicBool::new(true);
static BLOCK_P2P: AtomicBool = AtomicBool::new(false);
static GEN: AtomicU64 = AtomicU64::new(1);
static PEER_SEQ: AtomicU64 = AtomicU64::new(1);

fn proxy_lock() -> &'static RwLock<String> {
    static P: OnceLock<RwLock<String>> = OnceLock::new();
    P.get_or_init(|| RwLock::new(String::new()))
}

pub fn configure(enabled: bool, proxy: &str, block_p2p: bool) {
    let clean = proxy.trim().to_string();
    let changed = {
        let mut p = proxy_lock().write();
        let prev_en = ENABLED.swap(enabled, Ordering::SeqCst);
        let prev_bp = BLOCK_P2P.swap(block_p2p, Ordering::SeqCst);
        let prev_pr = std::mem::replace(&mut *p, clean);
        prev_en != enabled || prev_bp != block_p2p || prev_pr != *p
    };
    if changed {
        GEN.fetch_add(1, Ordering::SeqCst);
    }
}

#[inline]
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

#[inline]
pub fn block_direct_p2p() -> bool {
    BLOCK_P2P.load(Ordering::Relaxed)
}

#[inline]
pub fn generation() -> u64 {
    GEN.load(Ordering::Acquire)
}

pub fn raw_proxy() -> String {
    proxy_lock().read().clone()
}

/// Aktivni proxy URL (primenjuje se kad je režim privatnosti uključen).
/// `socks5://` se automatski pretvara u `socks5h://` da DNS upiti ne bi cureli mimo proxija.
pub fn active_proxy() -> Option<String> {
    if !is_enabled() {
        return None;
    }
    let raw = proxy_lock().read().clone();
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix("socks5://") {
        Some(format!("socks5h://{rest}"))
    } else if let Some(rest) = s.strip_prefix("SOCKS5://") {
        Some(format!("socks5h://{rest}"))
    } else {
        Some(s.to_string())
    }
}

/// Aktivni SOCKS5 proxy za librqbit torrent engine (samo `socks5://` / `socks5h://`).
pub fn active_socks_proxy() -> Option<String> {
    let p = active_proxy()?;
    let l = p.to_lowercase();
    if l.starts_with("socks5://") || l.starts_with("socks5h://") {
        Some(p)
    } else {
        None
    }
}

/// Aktivni HTTP/HTTPS proxy za mpv (`http-proxy`).
pub fn active_http_proxy() -> Option<String> {
    let p = active_proxy()?;
    let l = p.to_lowercase();
    if l.starts_with("http://") || l.starts_with("https://") {
        Some(p)
    } else {
        None
    }
}

/// Da li treba blokirati direktne P2P torrent izvore (bez SOCKS5 proxija i bez spoljnog Stremio servera).
pub fn should_block_p2p(external_server_url: &str) -> bool {
    is_enabled() && block_direct_p2p() && active_socks_proxy().is_none() && external_server_url.trim().is_empty()
}

/// Anoniman User-Agent u režimu privatnosti (sakriva aplikaciju, OS i tip uređaja).
pub fn user_agent() -> &'static str {
    if is_enabled() {
        return ANON_UA;
    }
    static DEFAULT_UA: OnceLock<String> = OnceLock::new();
    DEFAULT_UA.get_or_init(|| {
        if cfg!(target_os = "android") {
            "Lumo/1.0 (Linux; Android)".to_string()
        } else {
            format!("Lumo/1.0 ({}; Desktop)", crate::paths::platform_name())
        }
    })
}

/// Nasumičan efemerni BitTorrent peer_id (menja se pri svakoj sesiji, sakriva Lumo/rqbit otisak).
pub fn random_peer_id() -> [u8; 20] {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let seq = PEER_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let mut h = Sha256::new();
    h.update(nanos.to_le_bytes());
    h.update(seq.to_le_bytes());
    h.update(pid.to_le_bytes());
    let stack_addr = &seq as *const u64 as usize;
    h.update(stack_addr.to_le_bytes());
    let digest = h.finalize();
    const ALPH: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut out = [0u8; 20];
    // Neutralan standardni Azureus-style prefiks prihvaćen od svih trackera
    out[..8].copy_from_slice(b"-qB4650-");
    for i in 0..12 {
        out[8 + i] = ALPH[digest[i] as usize % ALPH.len()];
    }
    out
}

/// Validira i normalizuje proxy URL (prazno = isključeno; podržava socks5h://, socks5://, http://, https://).
pub fn validate_proxy(raw: &str) -> Result<String, String> {
    use crate::i18n::tr;
    let s = raw.trim();
    if s.is_empty() {
        return Ok(String::new());
    }
    let normalized = if s.contains("://") {
        s.to_string()
    } else {
        format!("socks5h://{s}")
    };
    let Some((scheme, rest)) = normalized.split_once("://") else {
        return Err(tr("Invalid proxy URL.", "Neispravna adresa proxija.").into());
    };
    let scheme_l = scheme.to_ascii_lowercase();
    if !matches!(scheme_l.as_str(), "socks5" | "socks5h" | "http" | "https") {
        return Err(tr("Supported schemes: socks5h://, socks5://, http://, https://", "Podržani protokoli: socks5h://, socks5://, http://, https://").into());
    }
    let rest_clean = rest.trim_end_matches('/');
    let host_port = match rest_clean.rsplit_once('@') {
        Some((_, hp)) => hp,
        None => rest_clean,
    };
    if host_port.is_empty() || host_port.contains('/') || host_port.contains(' ') {
        return Err(tr("Invalid proxy host or port (example: socks5h://127.0.0.1:9050).", "Neispravan host ili port proxija (primer: socks5h://127.0.0.1:9050).").into());
    }
    let (host, port_s) = if let Some(after) = host_port.strip_prefix('[') {
        let Some((h, tail)) = after.split_once("]:") else {
            return Err(tr("Specify proxy port (example: socks5h://[::1]:9050).", "Navedi port proxija (primer: socks5h://[::1]:9050).").into());
        };
        (h, tail)
    } else {
        let Some((h, p)) = host_port.rsplit_once(':') else {
            return Err(tr("Specify proxy port (example: socks5h://127.0.0.1:9050).", "Navedi port proxija (primer: socks5h://127.0.0.1:9050).").into());
        };
        (h, p)
    };
    let port: u16 = port_s.parse().map_err(|_| tr("Proxy port must be a number between 1 and 65535.", "Port proxija mora biti broj između 1 i 65535.").to_string())?;
    if host.is_empty() || port == 0 {
        return Err(tr("Invalid proxy host or port.", "Neispravan host ili port proxija.").into());
    }
    let out_scheme = if scheme_l == "socks5" { "socks5h" } else { scheme_l.as_str() };
    Ok(format!("{out_scheme}://{rest_clean}"))
}

/// Maskira lozinku iz proxy URL-a za prikaz u podešavanjima.
pub fn display_proxy(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    if let Some((scheme, rest)) = s.split_once("://") {
        if let Some((_, hp)) = rest.rsplit_once('@') {
            return format!("{scheme}://•••@{hp}");
        }
    }
    s.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_validation_and_masking() {
        assert_eq!(validate_proxy("").unwrap(), "");
        assert_eq!(validate_proxy("127.0.0.1:9050").unwrap(), "socks5h://127.0.0.1:9050");
        assert_eq!(validate_proxy("socks5://user:secret@10.64.0.1:1080").unwrap(), "socks5h://user:secret@10.64.0.1:1080");
        assert_eq!(validate_proxy("http://proxy.local:8080/").unwrap(), "http://proxy.local:8080");
        assert!(validate_proxy("ftp://1.2.3.4:21").is_err());
        assert!(validate_proxy("socks5h://127.0.0.1").is_err());
        assert_eq!(display_proxy("socks5h://user:secret@10.64.0.1:1080"), "socks5h://•••@10.64.0.1:1080");
        assert_eq!(display_proxy("socks5h://127.0.0.1:9050"), "socks5h://127.0.0.1:9050");
    }

    #[test]
    fn peer_id_unique_and_valid() {
        let a = random_peer_id();
        let b = random_peer_id();
        assert_eq!(&a[..8], b"-qB4650-");
        assert_ne!(a, b);
    }
}
