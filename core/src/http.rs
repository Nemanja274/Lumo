//! Minimalan HTTP klijent (isto ponašanje kao Http.kt / http.py).
//!
//! - Prati preusmeravanja (i http -> https), User-Agent "Lumo/1.0 (...)".
//! - Disk keš za GET odgovore (kao Androidov HttpResponseCache): poštuje Cache-Control/Expires,
//!   ETag/Last-Modified (uslovni zahtevi), 64 MB, najstarije stavke se brišu. Isti format fajlova
//!   kao Python verzija (sha1(url).json + .body), pa postojeći keš ostaje važeći.
//! - Bez interneta vraća poslednji sačuvani odgovor (ako postoji), da početni ekran ne bude prazan.
//! - TLS: rustls (ring) sa ugrađenim Mozilla sertifikatima; SSL_CERT_FILE (kao kod OpenSSL-a)
//!   zamenjuje spisak — za mreže sa sopstvenim sertifikatom (firme, proxy).

use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::paths;

pub const HTTP_CACHE_BYTES: u64 = 64 * 1024 * 1024;

pub fn user_agent() -> &'static str {
    crate::privacy::user_agent()
}

#[derive(Debug)]
pub enum HttpError {
    Status(u16),
    Timeout,
    TooLarge,
    Io(String),
    Json(String),
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::i18n::tr;
        match self {
            HttpError::Status(c) => write!(f, "HTTP {c}"),
            HttpError::Timeout => f.write_str(tr("Request timed out", "Isteklo vreme za odgovor")),
            HttpError::TooLarge => f.write_str(tr("Response is too large", "Odgovor je prevelik")),
            HttpError::Io(e) => write!(f, "{e}"),
            HttpError::Json(e) => write!(f, "{}: {e}", tr("Invalid response", "Neispravan odgovor")),
        }
    }
}

impl std::error::Error for HttpError {}

impl HttpError {
    pub fn code(&self) -> Option<u16> {
        match self {
            HttpError::Status(c) => Some(*c),
            _ => None,
        }
    }
    fn from_ureq(e: ureq::Error) -> HttpError {
        match e {
            ureq::Error::StatusCode(c) => HttpError::Status(c),
            ureq::Error::Timeout(_) => HttpError::Timeout,
            ureq::Error::BodyExceedsLimit(_) => HttpError::TooLarge,
            other => HttpError::Io(other.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, HttpError>;

fn root_certs() -> ureq::tls::RootCerts {
    if let Some(p) = std::env::var_os("SSL_CERT_FILE") {
        if let Ok(pem) = std::fs::read(&p) {
            let certs: Vec<ureq::tls::Certificate<'static>> = ureq::tls::parse_pem(&pem)
                .filter_map(|i| match i {
                    Ok(ureq::tls::PemItem::Certificate(c)) => Some(c),
                    _ => None,
                })
                .collect();
            if !certs.is_empty() {
                return ureq::tls::RootCerts::new_with_certs(&certs);
            }
        }
    }
    ureq::tls::RootCerts::WebPki
}

pub fn tls_config() -> ureq::tls::TlsConfig {
    #[allow(deprecated)]
    let crypto = Arc::new(rustls::crypto::ring::default_provider());
    ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(crypto)
        .root_certs(root_certs())
        .build()
}

/// Enkriptovani DNS-over-HTTPS resolver (Cloudflare 1.1.1.1 + rezerva 1.0.0.1 direktno po IP-u,
/// bez ikakvih neenkriptovanih DNS upita ka ISP-u) sa kešom u memoriji.
#[derive(Debug)]
struct DoHResolver {
    cache: Mutex<HashMap<String, (Instant, Vec<IpAddr>)>>,
}

impl DoHResolver {
    fn new() -> Self {
        Self { cache: Mutex::new(HashMap::new()) }
    }

    fn doh_agent() -> &'static ureq::Agent {
        static DOH: OnceLock<ureq::Agent> = OnceLock::new();
        DOH.get_or_init(|| {
            ureq::Agent::config_builder()
                .tls_config(tls_config())
                .user_agent(crate::privacy::user_agent())
                .http_status_as_error(false)
                .max_redirects(0)
                .timeout_connect(Some(Duration::from_secs(3)))
                .timeout_global(Some(Duration::from_secs(4)))
                .build()
                .new_agent()
        })
    }

    fn query_doh(&self, host: &str) -> Option<(Vec<IpAddr>, u64)> {
        let q = enc(host);
        for endpoint in ["https://1.1.1.1/dns-query", "https://1.0.0.1/dns-query"] {
            let url = format!("{endpoint}?name={q}&type=A");
            let Ok(mut resp) = Self::doh_agent().get(&url).header("Accept", "application/dns-json").call() else {
                continue;
            };
            if resp.status().as_u16() != 200 {
                continue;
            }
            let Ok(raw) = resp.body_mut().with_config().limit(64 * 1024).read_to_vec() else {
                continue;
            };
            let Ok(v) = serde_json::from_slice::<Value>(&raw) else {
                continue;
            };
            let Some(arr) = v.get("Answer").and_then(|x| x.as_array()) else {
                continue;
            };
            let mut ips = Vec::new();
            let mut min_ttl = 300u64;
            for ans in arr {
                let ty = ans.get("type").and_then(|x| x.as_u64()).unwrap_or(0);
                if ty == 1 || ty == 28 {
                    if let Some(ip) = ans.get("data").and_then(|x| x.as_str()).and_then(|s| s.parse::<IpAddr>().ok()) {
                        ips.push(ip);
                        if let Some(ttl) = ans.get("TTL").and_then(|x| x.as_u64()) {
                            min_ttl = min_ttl.min(ttl);
                        }
                    }
                }
            }
            if !ips.is_empty() {
                return Some((ips, min_ttl.clamp(60, 600)));
            }
        }
        None
    }
}

impl ureq::unversioned::resolver::Resolver for DoHResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> std::result::Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let Some(authority) = uri.authority() else {
            return ureq::unversioned::resolver::DefaultResolver::default().resolve(uri, config, timeout);
        };
        let host = authority.host();
        let host_clean = host.trim_matches(['[', ']']);
        // Lokalni i direktni IP zahtevi ne idu na javni DoH
        if host_clean.parse::<IpAddr>().is_ok()
            || host_clean.eq_ignore_ascii_case("localhost")
            || host_clean.ends_with(".local")
            || host_clean.ends_with(".lan")
            || host_clean.ends_with(".internal")
        {
            return ureq::unversioned::resolver::DefaultResolver::default().resolve(uri, config, timeout);
        }
        let port = authority.port_u16().unwrap_or_else(|| match uri.scheme_str() {
            Some("https") => 443,
            _ => 80,
        });
        let key = host_clean.to_ascii_lowercase();
        let cached = {
            let g = self.cache.lock();
            g.get(&key).and_then(|(exp, ips)| if Instant::now() < *exp { Some(ips.clone()) } else { None })
        };
        let ips = if let Some(ips) = cached {
            Some(ips)
        } else if let Some((ips, ttl)) = self.query_doh(&key) {
            let mut g = self.cache.lock();
            if g.len() > 256 {
                let now = Instant::now();
                g.retain(|_, (exp, _)| *exp > now);
            }
            g.insert(key, (Instant::now() + Duration::from_secs(ttl), ips.clone()));
            Some(ips)
        } else {
            None
        };
        if let Some(ips) = ips {
            let mut out = self.empty();
            for ip in ips.into_iter().take(16) {
                out.push(SocketAddr::new(ip, port));
            }
            if !out.is_empty() {
                return Ok(out);
            }
        }
        ureq::unversioned::resolver::DefaultResolver::default().resolve(uri, config, timeout)
    }
}

fn build_agent() -> Arc<ureq::Agent> {
    let priv_on = crate::privacy::is_enabled();
    let proxy = crate::privacy::active_proxy().and_then(|p| ureq::Proxy::new(&p).ok());
    let mut cb = ureq::Agent::config_builder()
        .tls_config(tls_config())
        .user_agent(user_agent())
        .http_status_as_error(false)
        .max_redirects(6)
        .timeout_connect(Some(Duration::from_secs(10)))
        .max_idle_connections(24)
        .max_idle_connections_per_host(4);
    if let Some(p) = proxy {
        cb = cb.proxy(Some(p));
    }
    let cfg = cb.build();
    if priv_on {
        Arc::new(ureq::Agent::with_parts(
            cfg,
            ureq::unversioned::transport::DefaultConnector::default(),
            DoHResolver::new(),
        ))
    } else {
        Arc::new(cfg.new_agent())
    }
}

/// Deljeni klijent (veze se ponovo koriste; automatski se obnavlja pri promeni režima privatnosti / proxija).
pub fn agent() -> Arc<ureq::Agent> {
    static A: OnceLock<RwLock<(u64, Arc<ureq::Agent>)>> = OnceLock::new();
    let gen = crate::privacy::generation();
    let lock = A.get_or_init(|| RwLock::new((gen, build_agent())));
    {
        let r = lock.read();
        if r.0 == gen {
            return r.1.clone();
        }
    }
    let mut w = lock.write();
    if w.0 != gen {
        *w = (gen, build_agent());
    }
    w.1.clone()
}

fn now_s() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

// ------------------------------------------------------------------------------------------------
// Disk keš

struct DiskCache {
    dir: OnceLock<PathBuf>,
    writes: Mutex<u64>,
}

static CACHE: DiskCache = DiskCache { dir: OnceLock::new(), writes: Mutex::new(0) };

impl DiskCache {
    fn dir(&self) -> &PathBuf {
        self.dir.get_or_init(|| {
            let d = paths::cache_dir().join("http");
            let _ = std::fs::create_dir_all(&d);
            d
        })
    }

    fn key(url: &str) -> String {
        use sha1::Digest;
        let h = sha1::Sha1::digest(url.as_bytes());
        h.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn load(&self, url: &str) -> Option<(Value, Vec<u8>)> {
        let k = Self::key(url);
        let meta: Value = serde_json::from_slice(&std::fs::read(self.dir().join(format!("{k}.json"))).ok()?).ok()?;
        if meta.get("url").and_then(|v| v.as_str()) != Some(url) {
            return None;
        }
        let body = std::fs::read(self.dir().join(format!("{k}.body"))).ok()?;
        Some((meta, body))
    }

    fn store(&self, url: &str, meta: &Value, body: &[u8]) {
        let k = Self::key(url);
        let d = self.dir();
        let ok = (|| -> std::io::Result<()> {
            let tmp = d.join(format!("{k}.body.tmp"));
            std::fs::write(&tmp, body)?;
            std::fs::rename(&tmp, d.join(format!("{k}.body")))?;
            let tmpm = d.join(format!("{k}.json.tmp"));
            std::fs::write(&tmpm, meta.to_string())?;
            std::fs::rename(&tmpm, d.join(format!("{k}.json")))
        })();
        if ok.is_err() {
            return;
        }
        let mut w = self.writes.lock();
        *w += 1;
        if *w % 40 == 1 {
            std::thread::spawn(|| CACHE.trim());
        }
    }

    fn touch(&self, url: &str, meta: &Value) {
        let k = Self::key(url);
        let _ = std::fs::write(self.dir().join(format!("{k}.json")), meta.to_string());
    }

    fn trim(&self) {
        let Ok(rd) = std::fs::read_dir(self.dir()) else { return };
        let mut files = vec![];
        let mut total = 0u64;
        for e in rd.flatten() {
            if let Ok(m) = e.metadata() {
                let t = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs_f64()).unwrap_or(0.0);
                total += m.len();
                files.push((t, m.len(), e.path()));
            }
        }
        if total <= HTTP_CACHE_BYTES {
            return;
        }
        files.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        for (_, size, p) in files {
            if total as f64 <= HTTP_CACHE_BYTES as f64 * 0.8 {
                break;
            }
            if std::fs::remove_file(&p).is_ok() {
                total -= size;
            }
        }
    }

    fn clear(&self) {
        if let Ok(rd) = std::fs::read_dir(self.dir()) {
            for e in rd.flatten() {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

pub fn clear_cache() {
    CACHE.clear();
}

fn parse_cache_control(v: Option<&str>) -> Vec<(String, String)> {
    let mut out = vec![];
    for part in v.unwrap_or("").split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.split_once('=') {
            Some((k, val)) => out.push((k.trim().to_lowercase(), val.trim().trim_matches('"').to_string())),
            None => out.push((part.to_lowercase(), String::new())),
        }
    }
    out
}

fn http_date(v: Option<&str>) -> Option<f64> {
    let t = httpdate::parse_http_date(v?.trim()).ok()?;
    t.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs_f64())
}

fn freshness_seconds(url: &str, h: &dyn Fn(&str) -> Option<String>) -> f64 {
    let cc = parse_cache_control(h("cache-control").as_deref());
    let get = |k: &str| cc.iter().find(|(a, _)| a == k).map(|(_, b)| b.clone());
    if get("no-store").is_some() {
        return -1.0;
    }
    if get("no-cache").is_some() {
        return 0.0;
    }
    if let Some(ma) = get("max-age") {
        return ma.parse::<f64>().map(|v| v.max(0.0)).unwrap_or(0.0);
    }
    let date = http_date(h("date").as_deref()).unwrap_or_else(now_s);
    if let Some(exp) = http_date(h("expires").as_deref()) {
        return (exp - date).max(0.0);
    }
    if let Some(lm) = http_date(h("last-modified").as_deref()) {
        if !url.contains('?') {
            return ((date - lm) / 10.0).max(0.0);
        }
    }
    0.0
}

// ------------------------------------------------------------------------------------------------
// zahtevi

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub url: String,
    body: ureq::Body,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone())
    }
    pub fn reader(self) -> Box<dyn Read + Send + 'static> {
        Box::new(self.body.into_reader())
    }
    pub fn bytes(mut self, max: u64) -> Result<Vec<u8>> {
        self.body.with_config().limit(max).read_to_vec().map_err(HttpError::from_ureq)
    }
}

/// Otvara zahtev i vraća odgovor; greška za status >= 400 (osim ako `allow_error`).
pub fn open(url: &str, method: &str, timeout_ms: u64, headers: &[(&str, &str)], body: Option<&[u8]>) -> Result<Response> {
    let a = agent();
    let mut req = match method {
        "POST" => a.post(url).config().timeout_global(Some(Duration::from_millis(timeout_ms))).build(),
        "HEAD" => {
            let mut r = a.head(url).config().timeout_global(Some(Duration::from_millis(timeout_ms))).build();
            for (k, v) in headers {
                r = r.header(*k, *v);
            }
            return finish(r.call(), url);
        }
        _ => {
            let mut r = a.get(url).config().timeout_global(Some(Duration::from_millis(timeout_ms))).build();
            for (k, v) in headers {
                r = r.header(*k, *v);
            }
            return finish(r.call(), url);
        }
    };
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    if body.is_some() && !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
        req = req.header("Content-Type", "application/json");
    }
    finish(req.send(body.unwrap_or(&[])), url)
}

/// Kao `open`, bez ukupnog vremenskog ograničenja (dugo preuzimanje): samo za povezivanje i odgovor.
pub fn open_stream(url: &str, headers: &[(&str, &str)]) -> Result<Response> {
    let mut r = agent()
        .get(url)
        .config()
        .timeout_global(None)
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(60)))
        .build();
    for (k, v) in headers {
        r = r.header(*k, *v);
    }
    finish(r.call(), url)
}

fn finish(r: std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>, url: &str) -> Result<Response> {
    let resp = r.map_err(HttpError::from_ureq)?;
    let status = resp.status().as_u16();
    let final_url = {
        use ureq::ResponseExt;
        resp.get_uri().to_string()
    };
    let headers = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
        .collect();
    let body = resp.into_body();
    if status >= 400 {
        return Err(HttpError::Status(status));
    }
    let _ = url;
    Ok(Response { status, headers, url: final_url, body })
}

pub fn get_bytes(url: &str, timeout_ms: u64, max_bytes: u64, headers: &[(&str, &str)], use_cache: bool) -> Result<Vec<u8>> {
    let cached = if use_cache { CACHE.load(url) } else { None };
    let now = now_s();
    if let Some((meta, body)) = &cached {
        let stored = meta.get("stored").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let fresh = meta.get("fresh").and_then(|v| v.as_f64()).unwrap_or(0.0);
        if now - stored < fresh {
            return Ok(body.clone());
        }
    }
    let mut h: Vec<(&str, &str)> = headers.to_vec();
    let (etag, lm) = match &cached {
        Some((m, _)) => (
            m.get("etag").and_then(|v| v.as_str()).map(String::from),
            m.get("last_modified").and_then(|v| v.as_str()).map(String::from),
        ),
        None => (None, None),
    };
    if let Some(e) = &etag {
        h.push(("If-None-Match", e));
    }
    if let Some(l) = &lm {
        h.push(("If-Modified-Since", l));
    }
    let resp = match open(url, "GET", timeout_ms, &h, None) {
        Ok(r) => r,
        Err(HttpError::Status(304)) if cached.is_some() => {
            let (mut meta, body) = cached.unwrap();
            meta["stored"] = json!(now);
            CACHE.touch(url, &meta);
            return Ok(body);
        }
        Err(e @ (HttpError::Io(_) | HttpError::Timeout)) => {
            // bez mreže: poslednji sačuvani odgovor
            return match cached {
                Some((_, body)) => Ok(body),
                None => Err(e),
            };
        }
        Err(e) => return Err(e),
    };
    if resp.status == 304 {
        if let Some((mut meta, body)) = cached {
            meta["stored"] = json!(now);
            CACHE.touch(url, &meta);
            return Ok(body);
        }
    }
    let hv: Vec<(String, String)> = resp.headers.iter().map(|(k, v)| (k.to_lowercase(), v.clone())).collect();
    let hget = |k: &str| hv.iter().find(|(a, _)| a == k).map(|(_, b)| b.clone());
    let data = match resp.bytes(max_bytes) {
        Ok(d) => d,
        Err(HttpError::TooLarge) => return Err(HttpError::TooLarge),
        Err(e) => {
            return match cached {
                Some((_, body)) => Ok(body),
                None => Err(e),
            }
        }
    };
    if use_cache {
        let fresh = freshness_seconds(url, &hget);
        if fresh >= 0.0 && (fresh > 0.0 || hget("etag").is_some() || hget("last-modified").is_some()) {
            CACHE.store(
                url,
                &json!({"url": url, "stored": now, "fresh": fresh, "etag": hget("etag"), "last_modified": hget("last-modified")}),
                &data,
            );
        }
    }
    Ok(data)
}

pub fn get_text(url: &str, timeout_ms: u64, use_cache: bool) -> Result<String> {
    let b = get_bytes(url, timeout_ms, 16 << 20, &[], use_cache)?;
    Ok(String::from_utf8_lossy(&b).into_owned())
}

pub fn get_json(url: &str, timeout_ms: u64, use_cache: bool) -> Result<Value> {
    get_json_h(url, timeout_ms, use_cache, &[])
}

pub fn get_json_h(url: &str, timeout_ms: u64, use_cache: bool, headers: &[(&str, &str)]) -> Result<Value> {
    let b = get_bytes(url, timeout_ms, 16 << 20, headers, use_cache)?;
    serde_json::from_slice(&b).map_err(|e| HttpError::Json(e.to_string()))
}

pub fn get_json_object(url: &str, timeout_ms: u64, use_cache: bool) -> Result<Value> {
    let v = get_json(url, timeout_ms, use_cache)?;
    if !v.is_object() {
        return Err(HttpError::Json(crate::i18n::tr("Expected JSON object", "Očekivan JSON objekat").into()));
    }
    Ok(v)
}

pub fn post_json(url: &str, obj: &Value, timeout_ms: u64, headers: &[(&str, &str)]) -> Result<Value> {
    let body = serde_json::to_vec(obj).unwrap_or_default();
    let resp = open(url, "POST", timeout_ms, headers, Some(&body))?;
    let raw = resp.bytes(8 << 20)?;
    serde_json::from_slice(&raw).map_err(|e| HttpError::Json(e.to_string()))
}

/// Kao JavaScript encodeURIComponent (Stremio addoni očekuju baš to kodiranje).
pub fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3 / 2);
    for b in s.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || "-_.!~*'()".contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encode() {
        assert_eq!(enc("Kum Šarić & co/1"), "Kum%20%C5%A0ari%C4%87%20%26%20co%2F1");
        assert_eq!(enc("a-b_c.d!e~f*g'h(i)"), "a-b_c.d!e~f*g'h(i)");
    }
    #[test]
    fn freshness() {
        let h = |k: &str| match k {
            "cache-control" => Some("public, max-age=3600".to_string()),
            _ => None,
        };
        assert_eq!(freshness_seconds("x", &h), 3600.0);
        let h2 = |k: &str| match k {
            "cache-control" => Some("no-store".to_string()),
            _ => None,
        };
        assert_eq!(freshness_seconds("x", &h2), -1.0);
        assert_eq!(DiskCache::key("https://a/b"), "6ceea27924608c9ae55f8592999de10cf8e00eb7");
    }
}
