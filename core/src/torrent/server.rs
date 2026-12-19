//! Lokalni HTTP server (samo 127.0.0.1) koji plejeru servira fajl iz torrenta sa podrškom za Range
//! (kao TorrentServer.kt / server.py). Čitanje čeka da traženi deo stigne i pomera prozor.
//!
//! `?peek=1` — čitač za analizu zvuka (uvod, sinhronizacija titla) čita isti fajl ali NE pomera
//! prozor i ne smeta plejeru; ako traženi deo nije u planu preuzimanja, prekida.

use super::engine::{engine, Active};
use super::{normalize_hash, rt};
use std::io::SeekFrom;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const PIECE_WAIT_TIMEOUT_MS: u64 = 120_000;
const CHUNK: usize = 64 * 1024;

pub struct TorrentServer {
    port: AtomicU16,
    active: AtomicUsize,
    last_activity: parking_lot::Mutex<Instant>,
    start: parking_lot::Mutex<()>,
}

pub fn server() -> &'static TorrentServer {
    static S: OnceLock<TorrentServer> = OnceLock::new();
    S.get_or_init(|| TorrentServer { port: AtomicU16::new(0), active: AtomicUsize::new(0), last_activity: parking_lot::Mutex::new(Instant::now()), start: parking_lot::Mutex::new(()) })
}

pub fn mime(name: &str) -> &'static str {
    match super::ext_of(name).as_str() {
        "mkv" => "video/x-matroska",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "mov" => "video/quicktime",
        "ts" | "m2ts" => "video/mp2t",
        _ => "application/octet-stream",
    }
}

impl TorrentServer {
    pub fn is_idle_for(&self, ms: u64) -> bool {
        self.active.load(Ordering::SeqCst) == 0 && self.last_activity.lock().elapsed() > Duration::from_millis(ms)
    }

    pub fn port(&self) -> u16 {
        self.ensure_started()
    }

    pub fn url(&self, hash: &str, file_index: usize, peek: bool) -> String {
        let u = format!("http://127.0.0.1:{}/t/{}/{}", self.ensure_started(), normalize_hash(hash), file_index);
        if peek {
            u + "?peek=1"
        } else {
            u
        }
    }

    fn ensure_started(&self) -> u16 {
        let _g = self.start.lock();
        let p = self.port.load(Ordering::SeqCst);
        if p != 0 {
            return p;
        }
        let l = rt().block_on(TcpListener::bind("127.0.0.1:0")).expect("torrent http");
        let port = l.local_addr().map(|a| a.port()).unwrap_or(0);
        self.port.store(port, Ordering::SeqCst);
        rt().spawn(async move {
            while let Ok((c, _)) = l.accept().await {
                tokio::spawn(async move {
                    let s = server();
                    s.active.fetch_add(1, Ordering::SeqCst);
                    *s.last_activity.lock() = Instant::now();
                    let _ = handle(c).await;
                    s.active.fetch_sub(1, Ordering::SeqCst);
                    *s.last_activity.lock() = Instant::now();
                });
            }
        });
        port
    }
}

async fn read_head(c: &mut TcpStream) -> Option<Vec<String>> {
    let mut data = Vec::with_capacity(1024);
    let mut buf = [0u8; 4096];
    loop {
        if data.windows(4).any(|w| w == b"\r\n\r\n") || data.windows(2).any(|w| w == b"\n\n") {
            break;
        }
        let n = tokio::time::timeout(Duration::from_secs(30), c.read(&mut buf)).await.ok()?.ok()?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        if data.len() > 16384 {
            return None;
        }
    }
    if data.is_empty() {
        return None;
    }
    let text: String = data.iter().map(|b| *b as char).collect(); // latin-1
    Some(text.split('\n').map(|l| l.trim_end_matches('\r').to_string()).collect())
}

async fn error(c: &mut TcpStream, code: u16) -> std::io::Result<()> {
    let text = if code == 404 { "404 Not Found" } else { "503 Service Unavailable" };
    c.write_all(format!("HTTP/1.1 {text}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await
}

async fn handle(mut c: TcpStream) -> std::io::Result<()> {
    let _ = c.set_nodelay(true);
    let Some(lines) = read_head(&mut c).await else { return Ok(()) };
    let mut rng: Option<String> = None;
    for line in lines.iter().skip(1) {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("range") {
                rng = Some(v.trim().to_string());
            }
        }
    }
    let parts: Vec<&str> = lines[0].split(' ').collect();
    let method = parts.first().copied().unwrap_or("GET").to_string();
    let target = parts.get(1).copied().unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let peek = query.split('&').any(|q| q == "peek=1");
    let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
    if seg.len() != 3 || seg[0] != "t" {
        return error(&mut c, 404).await;
    }
    let Some(a) = engine().find(seg[1]) else { return error(&mut c, 404).await };
    let Ok(idx) = seg[2].parse::<i64>() else { return error(&mut c, 404).await };
    let sel = a.sel.lock().clone();
    if sel.file_index != idx {
        return error(&mut c, 404).await;
    }
    let size = sel.file_size;
    let Some(fpath) = sel.path.clone() else { return error(&mut c, 503).await };

    let (mut start, mut end, mut partial) = (0u64, size.saturating_sub(1), false);
    if let Some(spec) = rng.as_deref().and_then(|r| r.strip_prefix("bytes=")) {
        let spec = spec.split(',').next().unwrap_or("").trim();
        if let Some(dash) = spec.find('-') {
            let (a1, b1) = (spec[..dash].trim(), spec[dash + 1..].trim());
            if a1.is_empty() {
                // bytes=-N : poslednjih N bajtova
                let n: u64 = b1.parse().unwrap_or(0);
                start = size.saturating_sub(n);
            } else {
                start = a1.parse().unwrap_or(0);
                if !b1.is_empty() {
                    if let Ok(b) = b1.parse::<u64>() {
                        end = end.min(b);
                    }
                }
            }
            partial = true;
        }
    }
    if size == 0 || start >= size || start > end {
        let head = format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{size}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return c.write_all(head.as_bytes()).await;
    }
    let length = end - start + 1;
    let name = fpath.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut sb = String::from(if partial { "HTTP/1.1 206 Partial Content\r\n" } else { "HTTP/1.1 200 OK\r\n" });
    sb.push_str(&format!("Content-Type: {}\r\nAccept-Ranges: bytes\r\nContent-Length: {length}\r\n", mime(&name)));
    if partial {
        sb.push_str(&format!("Content-Range: bytes {start}-{end}/{size}\r\n"));
    }
    sb.push_str("Cache-Control: no-store\r\nConnection: close\r\n\r\n");
    c.write_all(sb.as_bytes()).await?;
    if method == "HEAD" {
        return Ok(());
    }
    if peek {
        let _ = stream_peek(&a, idx, &fpath, start, end, &mut c).await;
    } else {
        let gen = a.next_gen();
        let _ = stream_main(&a, idx, start, end, &mut c, gen).await;
    }
    Ok(())
}

fn piece_of(a: &Active, pos: u64) -> u32 {
    let s = a.sel.lock();
    ((s.abs_offset + pos) / s.piece_len.max(1)) as u32
}

/// Plejer: librqbit stream (prioritet delova od pozicije čitanja) + klizni prozor.
async fn stream_main(a: &Arc<Active>, idx: i64, start: u64, end: u64, c: &mut TcpStream, gen: u64) -> anyhow::Result<()> {
    let mut fs = a.handle.clone().stream(idx as usize).await?;
    fs.seek(SeekFrom::Start(start)).await?;
    let mut buf = vec![0u8; CHUNK];
    let mut pos = start;
    while pos <= end {
        // Torrent uklonjen ili je izabran drugi fajl (sledeća epizoda iz istog paketa): prekid.
        if !a.valid() || a.sel.lock().file_index != idx {
            return Ok(());
        }
        let piece = piece_of(a, pos);
        if gen == a.gen() {
            engine().on_read(a, piece);
        }
        let want = ((end - pos + 1) as usize).min(CHUNK);
        let waited = Instant::now();
        let n = loop {
            match tokio::time::timeout(Duration::from_secs(1), fs.read(&mut buf[..want])).await {
                Ok(r) => break r?,
                Err(_) => {
                    let w = waited.elapsed();
                    if !a.valid() || a.sel.lock().file_index != idx || w > Duration::from_millis(PIECE_WAIT_TIMEOUT_MS) {
                        return Ok(());
                    }
                    // Napušten zahtev (plejer je u međuvremenu skočio negde drugde): ne čekaj uzalud.
                    if gen != a.gen() && w > Duration::from_secs(5) {
                        return Ok(());
                    }
                    // Pun disk i slične greške: prekini odmah, plejer prikazuje grešku.
                    if a.error().is_some() {
                        return Ok(());
                    }
                }
            }
        };
        if n == 0 {
            return Ok(());
        }
        c.write_all(&buf[..n]).await?;
        pos += n as u64;
    }
    Ok(())
}

/// Analiza zvuka: čita samo preuzete delove sa diska, ne pomera prozor.
async fn stream_peek(a: &Arc<Active>, idx: i64, path: &std::path::Path, start: u64, end: u64, c: &mut TcpStream) -> anyhow::Result<()> {
    let mut pos = start;
    let mut f: Option<tokio::fs::File> = None;
    let mut buf = vec![0u8; CHUNK];
    while pos <= end {
        if !a.valid() || a.sel.lock().file_index != idx {
            return Ok(());
        }
        let piece = piece_of(a, pos);
        let waited = Instant::now();
        while !a.have(piece) {
            let w = waited.elapsed();
            if !a.valid() || a.sel.lock().file_index != idx || w > Duration::from_millis(PIECE_WAIT_TIMEOUT_MS) {
                return Ok(());
            }
            // Analiza ne sme da traži delove van plana preuzimanja (ne bi nikad stigli).
            if w > Duration::from_secs(1) && !a.planned(piece) {
                return Ok(());
            }
            if a.error().is_some() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        let (abs, plen) = {
            let s = a.sel.lock();
            (s.abs_offset, s.piece_len.max(1))
        };
        let piece_end_abs = (piece as u64 + 1) * plen; // apsolutni kraj dela
        let until = end.min(piece_end_abs.saturating_sub(abs).saturating_sub(1));
        if f.is_none() {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match tokio::fs::File::open(path).await {
                    Ok(h) => {
                        f = Some(h);
                        break;
                    }
                    Err(_) if Instant::now() < deadline => tokio::time::sleep(Duration::from_millis(50)).await,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        let fh = f.as_mut().unwrap();
        fh.seek(SeekFrom::Start(pos)).await?;
        let mut stalls = 0;
        while pos <= until {
            let want = ((until - pos + 1) as usize).min(CHUNK);
            let n = fh.read(&mut buf[..want]).await?;
            if n == 0 {
                // Upis na disk kasni za "have piece": kratko sačekaj (najviše ~10 s).
                stalls += 1;
                if stalls > 200 {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                fh.seek(SeekFrom::Start(pos)).await?;
                continue;
            }
            stalls = 0;
            c.write_all(&buf[..n]).await?;
            pos += n as u64;
        }
    }
    Ok(())
}
