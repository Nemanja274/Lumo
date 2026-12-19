//! Upis fajlova koji preživljava nestanak struje i čuvanje kopije fajla koji ne može da se pročita.
//!
//! Biblioteka, Moja lista i stanje Stremio sinhronizacije se upisuju preko privremenog fajla koji
//! se pre zamene zapiše na disk (fsync): posle pada sistema ostaje ili stara ili nova verzija, nikad
//! prazan/odsečen fajl. Ako se fajl ipak ne može pročitati, pravi se kopija "<ime>.bad".

use std::io::Write;
use std::path::Path;

/// Upisuje bajtove u fajl (preko .tmp + fsync + zamena). private: samo za korisnika (0600).
pub fn write_atomic_bytes(path: &Path, data: &[u8], private: bool) -> bool {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    #[cfg(not(unix))]
    let _ = private; // na Windows-u su fajlovi u korisnikovom profilu (%APPDATA%), već privatni
    let res = (|| -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(if private { 0o600 } else { 0o644 });
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.flush()?;
        f.sync_all()?;
        drop(f);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        replace(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

pub fn write_atomic(path: &Path, data: &str, private: bool) -> bool {
    write_atomic_bytes(path, data.as_bytes(), private)
}

#[cfg(not(windows))]
fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}

#[cfg(windows)]
fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    // std::fs::rename na Windowsu zamenjuje postojeći fajl (MoveFileExW + REPLACE_EXISTING)
    std::fs::rename(from, to)
}

/// Fajl postoji, ali nije ispravan: kopija pored njega pre nego što ga prvi upis zameni.
pub fn keep_bad_copy(path: &Path) {
    let mut bad = path.as_os_str().to_owned();
    bad.push(".bad");
    let _ = std::fs::copy(path, std::path::PathBuf::from(bad));
}

/// JSON iz fajla; None ako fajla nema; Err(()) ako postoji ali nije ispravan JSON.
pub fn read_json(path: &Path) -> Result<Option<serde_json::Value>, ()> {
    match std::fs::read(path) {
        Ok(b) => serde_json::from_slice(&b).map(Some).map_err(|_| ()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

/// Jedna pozadinska nit za upise jednog skladišta (redosled upisa je očuvan; kao
/// ThreadPoolExecutor(max_workers=1) u Python verziji).
pub struct SerialIo {
    tx: crossbeam_channel::Sender<Box<dyn FnOnce() + Send>>,
}

impl SerialIo {
    pub fn new(name: &str) -> SerialIo {
        let (tx, rx) = crossbeam_channel::unbounded::<Box<dyn FnOnce() + Send>>();
        let _ = std::thread::Builder::new().name(name.to_string()).stack_size(256 * 1024).spawn(move || {
            while let Ok(f) = rx.recv() {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            }
        });
        SerialIo { tx }
    }
    pub fn submit(&self, f: impl FnOnce() + Send + 'static) {
        let _ = self.tx.send(Box::new(f));
    }
    /// Sačeka da se završi sve što je do sada poslato.
    pub fn flush(&self, timeout: std::time::Duration) -> bool {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.submit(move || {
            let _ = tx.send(());
        });
        rx.recv_timeout(timeout).is_ok()
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Kao `_long` u Python verziji: broj ili string sa brojem, inače 0.
pub fn jlong(o: &serde_json::Value, k: &str) -> i64 {
    match o.get(k) {
        Some(serde_json::Value::Number(n)) => n.as_i64().unwrap_or_else(|| n.as_f64().map(|f| f as i64).unwrap_or(0)),
        Some(serde_json::Value::String(s)) => s.trim().parse::<f64>().map(|f| f as i64).unwrap_or(0),
        _ => 0,
    }
}
