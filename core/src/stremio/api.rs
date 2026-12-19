//! Stremio API (api.strem.io), isto kao stremio-core: POST /api/<metod> sa JSON telom;
//! odgovor je {"result": ...} ili {"error": {"message", "code"}}.

use crate::http;
use crate::json::*;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub const COLLECTION: &str = "libraryItem";

fn api_base() -> &'static str {
    static A: OnceLock<String> = OnceLock::new();
    A.get_or_init(|| std::env::var("LUMO_STREMIO_API").unwrap_or_else(|_| "https://api.strem.io/api/".into()))
}

// Razlika sata servera i računara (iz zaglavlja Date): vremena izmene koja Lumo šalje moraju da
// se slažu sa ostalim uređajima i kad sat računara kasni ili žuri.
static OFFSET_MS: AtomicI64 = AtomicI64::new(0);

/// Koliko je sat Stremio servera ispred lokalnog (ms); 0 ako je razlika zanemarljiva ili nepoznata.
pub fn server_offset_ms() -> i64 {
    let o = OFFSET_MS.load(Ordering::Relaxed);
    if o.abs() >= 5000 {
        o
    } else {
        0
    }
}

#[derive(Debug, Clone)]
pub struct StremioError {
    pub message: String,
    pub code: i64,
    /// greška mreže / neispravan odgovor (nije poruka Stremio servera)
    pub network: bool,
}

impl std::fmt::Display for StremioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for StremioError {}

impl StremioError {
    pub fn new(m: impl Into<String>) -> StremioError {
        StremioError { message: m.into(), code: 0, network: false }
    }
    /// kao stremio-core: kod 1 = sesija ne postoji (odjavljen na drugom mestu / istekla)
    pub fn session_expired(&self) -> bool {
        self.code == 1 || self.message.to_lowercase().contains("session")
    }
}

impl From<http::HttpError> for StremioError {
    fn from(e: http::HttpError) -> Self {
        StremioError { message: e.to_string(), code: 0, network: true }
    }
}

/// Poruke servera prevedene gde je jasno šta znače.
pub fn friendly(message: &str) -> String {
    use crate::i18n::tr;
    let m = message.to_lowercase();
    if m.contains("passphrase") || m.contains("password") {
        return tr("Wrong password", "Pogrešna lozinka").into();
    }
    if m.contains("user not found") || m.contains("no such user") {
        return tr("No Stremio account exists with that e-mail", "Ne postoji Stremio nalog sa tim e-mailom").into();
    }
    message.to_string()
}

fn now_s() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn post(url: &str, body: &Value, timeout_ms: u64) -> Result<Value, StremioError> {
    let data = serde_json::to_vec(body).unwrap_or_default();
    let t0 = now_s();
    let i0 = Instant::now();
    let resp = http::open(url, "POST", timeout_ms, &[("Content-Type", "application/json")], Some(&data))?;
    let dt = i0.elapsed().as_secs_f64(); // zaglavlja su stigla (telo odgovora se tek čita)
    let date = resp.header("date");
    let raw = resp.bytes(32 * 1024 * 1024)?;
    // samo brz zahtev daje pouzdanu procenu (greška do pola trajanja + 1 s zaokruživanja zaglavlja)
    if let Some(d) = date {
        if dt < 4.0 && data.len() < 64 * 1024 {
            if let Ok(t) = httpdate::parse_http_date(d.trim()) {
                if let Ok(srv) = t.duration_since(UNIX_EPOCH) {
                    let mid = t0 + dt / 2.0;
                    OFFSET_MS.store(((srv.as_secs_f64() - mid) * 1000.0) as i64, Ordering::Relaxed);
                }
            }
        }
    }
    serde_json::from_slice(&raw).map_err(|_| StremioError {
        message: crate::i18n::tr("Invalid response from Stremio server", "Neispravan odgovor Stremio servera").into(),
        code: 0,
        network: true,
    })
}

pub fn call(method: &str, body: Value, timeout_ms: u64) -> Result<Value, StremioError> {
    let o = post(&format!("{}{method}", api_base()), &body, timeout_ms)?;
    if !o.is_object() {
        return Err(StremioError::new(crate::i18n::tr("Invalid response from Stremio server", "Neispravan odgovor Stremio servera")));
    }
    match o.get("error") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => {}
        Some(Value::String(s)) if s.is_empty() => {}
        Some(err @ Value::Object(_)) => {
            let code = err.get("code").and_then(|c| c.as_f64()).map(|c| c as i64).unwrap_or(0);
            return Err(StremioError {
                message: friendly(&jstr(err, "message").unwrap_or_else(|| crate::i18n::tr("Stremio server error", "Greška Stremio servera").into())),
                code,
                network: false,
            });
        }
        Some(Value::String(s)) => return Err(StremioError::new(s.clone())),
        Some(other) => return Err(StremioError::new(other.to_string())),
    }
    Ok(o.get("result").cloned().unwrap_or(Value::Null))
}

/// (authKey, email naloga). Lozinka se šalje samo ovde i nigde se ne čuva.
pub fn login(email: &str, password: &str) -> Result<(String, String), StremioError> {
    let r = call("login", json!({"type": "Login", "email": email.trim(), "password": password, "facebook": false}), 30_000)?;
    let key = jstr(&r, "authKey").ok_or_else(|| StremioError::new(crate::i18n::tr("Sign in failed", "Prijava nije uspela")))?;
    let em = jobjv(&r, "user").and_then(|u| jstr(u, "email")).unwrap_or_else(|| email.trim().to_string());
    Ok((key, em))
}

pub fn logout(auth_key: &str) -> Result<(), StremioError> {
    call("logout", json!({"type": "Logout", "authKey": auth_key}), 10_000).map(|_| ())
}

/// (transportUrl, manifest) addona sa naloga (bez lokalnih addona Stremio servera).
pub fn addon_collection(auth_key: &str) -> Result<Vec<(String, Value)>, StremioError> {
    let r = call("addonCollectionGet", json!({"type": "AddonCollectionGet", "authKey": auth_key, "update": true}), 30_000)?;
    let mut out = vec![];
    for o in jarr(&r, "addons").map(|a| a.as_slice()).unwrap_or(&[]) {
        let (Some(u), Some(m)) = (jstr(o, "transportUrl"), jobjv(o, "manifest")) else { continue };
        if !u.starts_with("http") || u.contains("127.0.0.1") || u.contains("localhost") {
            continue;
        }
        out.push((u, m.clone()));
    }
    Ok(out)
}

/// Uvoz addona sa naloga bez prijave u Lumo: prijava -> kolekcija -> odjava; lozinka se ne čuva.
pub fn fetch_addons(email: &str, password: &str) -> Result<Vec<(String, Value)>, StremioError> {
    let (key, _) = login(email, password)?;
    let r = addon_collection(&key);
    let _ = logout(&key);
    r
}

/// id -> vreme poslednje izmene (ms) za sve stavke biblioteke na nalogu.
pub fn datastore_meta(auth_key: &str) -> Result<Vec<(String, i64)>, StremioError> {
    let r = call("datastoreMeta", json!({"authKey": auth_key, "collection": COLLECTION}), 30_000)?;
    let mut out = vec![];
    for e in r.as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        let Some(a) = e.as_array() else { continue };
        if a.len() < 2 {
            continue;
        }
        let Some(id) = a[0].as_str() else { continue };
        let t = match &a[1] {
            Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
            Value::String(s) => s.trim().parse::<i64>().ok(),
            Value::Bool(b) => Some(*b as i64),
            _ => None,
        };
        if let Some(t) = t {
            out.push((id.to_string(), t));
        }
    }
    Ok(out)
}

pub fn datastore_get(auth_key: &str, ids: &[String]) -> Result<Vec<Value>, StremioError> {
    let mut out = vec![];
    for chunk in ids.chunks(100) {
        let r = call("datastoreGet", json!({"authKey": auth_key, "collection": COLLECTION, "ids": chunk, "all": false}), 30_000)?;
        for x in r.as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
            if x.get("_id").map(|v| v.is_string()).unwrap_or(false) {
                out.push(x.clone());
            }
        }
    }
    Ok(out)
}

pub fn datastore_put(auth_key: &str, items: &[Value]) -> Result<(), StremioError> {
    for chunk in items.chunks(50) {
        call("datastorePut", json!({"authKey": auth_key, "collection": COLLECTION, "changes": chunk}), 30_000)?;
    }
    Ok(())
}
