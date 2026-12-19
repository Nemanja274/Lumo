//! Automatsko ažuriranje putem GitHub Releases API-ja (Windows, CachyOS / Linux, Android).
//!
//! Kada projekat bude objavljen na GitHub-u, dovoljno je upisati `"korisnik/repozitorijum"`
//! (ili pun GitHub URL) u konstantu [`GITHUB_REPO`] ispod. Za probu bez ponovnog kompajliranja
//! može se postaviti i promenljiva okruženja `LUMO_UPDATE_REPO`.

use crate::{http, paths};
use serde_json::Value;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// GitHub repozitorijum u obliku `"vlasnik/repo"` ili `"https://github.com/vlasnik/repo"`.
pub const GITHUB_REPO: &str = "Nemanja274/Lumo";

/// Trenutna verzija aplikacije (iz `Cargo.toml`).
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Podaci o novoj verziji sa GitHub Releases.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    /// Čista verzija bez prefiksa `v`, npr. `"2.1.0"`.
    pub version: String,
    /// Originalni GitHub tag, npr. `"v2.1.0"`.
    pub tag: String,
    /// Naslov izdanja.
    pub name: String,
    /// Opis promena (release notes).
    pub notes: String,
    /// Stranica izdanja na GitHub-u (rezerva ako nema direktnog fajla).
    pub html_url: String,
    /// Naziv izabranog fajla za trenutnu platformu i arhitekturu.
    pub asset_name: Option<String>,
    /// Direktan URL za preuzimanje fajla.
    pub asset_url: Option<String>,
    /// Očekivana veličina fajla u bajtovima (0 ako nije poznata).
    pub asset_size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckResult {
    /// `GITHUB_REPO` još nije podešen.
    NotConfigured,
    /// Instalirana verzija je najnovija (ili novija od objavljene).
    UpToDate(String),
    /// Pronađena je novija verzija.
    Available(ReleaseInfo),
}

/// Normalizuje `"vlasnik/repo"` ili `"https://github.com/vlasnik/repo(.git)"` u `"vlasnik/repo"`.
pub fn normalize_repo(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    for prefix in ["https://github.com/", "http://github.com/", "github.com/", "https://api.github.com/repos/"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
            break;
        }
    }
    s = s.trim_matches('/');
    if let Some(rest) = s.strip_suffix(".git") {
        s = rest;
    }
    let mut parts = s.split('/').filter(|p| !p.is_empty());
    let owner = parts.next()?;
    let repo = parts.next()?;
    if owner.contains(char::is_whitespace) || repo.contains(char::is_whitespace) {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

/// Aktivni GitHub repozitorijum (`LUMO_UPDATE_REPO` ima prednost za testiranje).
pub fn repo() -> Option<String> {
    if let Ok(env_val) = std::env::var("LUMO_UPDATE_REPO") {
        if let Some(r) = normalize_repo(&env_val) {
            return Some(r);
        }
    }
    normalize_repo(GITHUB_REPO)
}

pub fn is_configured() -> bool {
    repo().is_some()
}

/// Parsira verziju oblika `"v2.1.0"`, `"2.1"`, `"2.1.0-beta.1"`, `"release-2.1.0+build"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

pub fn parse_version(raw: &str) -> Option<ParsedVersion> {
    let s = raw.trim();
    let start = s.find(|c: char| c.is_ascii_digit())?;
    let tail = &s[start..];
    // odbaci +build metadata
    let tail = tail.split('+').next().unwrap_or(tail);
    let (core, pre) = match tail.split_once('-') {
        Some((c, p)) => (c, Some(p.trim().to_lowercase()).filter(|p| !p.is_empty())),
        None => (tail, None),
    };
    let mut nums = core.split('.');
    let major = nums.next()?.parse::<u64>().ok()?;
    let minor = nums.next().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
    let patch = nums.next().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
    Some(ParsedVersion { major, minor, patch, pre })
}

/// Vraća `true` ako je `latest` strogo novija verzija od `current`.
pub fn is_newer(latest: &str, current: &str) -> bool {
    let (Some(l), Some(c)) = (parse_version(latest), parse_version(current)) else {
        return false;
    };
    let lt = (l.major, l.minor, l.patch);
    let ct = (c.major, c.minor, c.patch);
    if lt != ct {
        return lt > ct;
    }
    // ista numerička verzija: stabilna (None) je novija od prerelease (Some)
    match (&l.pre, &c.pre) {
        (None, Some(_)) => true,
        (Some(_), None) => false,
        (Some(lp), Some(cp)) => lp > cp,
        (None, None) => false,
    }
}

/// Da li je na Linuxu (CachyOS / Arch) izvršni fajl pod kontrolom `pacman`-a.
fn linux_pacman_managed() -> bool {
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        std::process::Command::new("pacman")
            .args(["-Qo"])
            .arg(&exe)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(not(all(target_os = "linux", not(target_os = "android"))))]
    {
        false
    }
}

fn is_ignored_asset(lower: &str) -> bool {
    for ext in [".sha256", ".sha512", ".sha1", ".md5", ".sig", ".asc", ".txt", ".md", ".json", ".yml", ".yaml", ".blockmap"] {
        if lower.ends_with(ext) {
            return true;
        }
    }
    false
}

/// Bira najprikladniji fajl iz GitHub izdanja za datu platformu, arhitekturu i način instalacije.
pub fn select_asset<'a>(assets: &'a [Asset], os: &str, arch: &str, prefer_pacman: bool) -> Option<&'a Asset> {
    let valid: Vec<(&Asset, String)> = assets
        .iter()
        .filter(|a| !a.url.is_empty() && !a.name.is_empty())
        .map(|a| (a, a.name.to_lowercase()))
        .filter(|(_, l)| !is_ignored_asset(l))
        .collect();

    match os {
        "windows" => {
            // 1. Setup/Installer .exe (npr. Lumo-2.0.0-Setup.exe)
            if let Some((a, _)) = valid.iter().find(|(_, l)| l.ends_with(".exe") && (l.contains("setup") || l.contains("install"))) {
                return Some(a);
            }
            // 2. .msi ili bilo koji .exe
            if let Some((a, _)) = valid.iter().find(|(_, l)| l.ends_with(".exe") || l.ends_with(".msi")) {
                return Some(a);
            }
            None
        }
        "linux" => {
            let is_pkg = |l: &str| l.ends_with(".pkg.tar.zst") || l.ends_with(".pkg.tar.xz") || l.ends_with(".pkg.tar.gz");
            let is_tar = |l: &str| (l.ends_with(".tar.gz") || l.ends_with(".tgz")) && !is_pkg(l);
            let arch_ok = |l: &str| match arch {
                "x86_64" => l.contains("x86_64") || l.contains("x86-64") || l.contains("amd64") || l.contains("x64"),
                "aarch64" => l.contains("aarch64") || l.contains("arm64"),
                _ => true,
            };
            // Ako je instalirano preko pacman/PKGBUILD (CachyOS / Arch) i postoji .pkg.tar.zst, ima prednost.
            if prefer_pacman {
                if let Some((a, _)) = valid.iter().find(|(_, l)| is_pkg(l) && arch_ok(l)) {
                    return Some(a);
                }
                if let Some((a, _)) = valid.iter().find(|(_, l)| is_pkg(l)) {
                    return Some(a);
                }
            }
            // Standardni Lumo Linux paket: lumo-X.Y.Z-linux-x86_64.tar.gz (sadrži install.sh + v3/osnovni binarni)
            if let Some((a, _)) = valid.iter().find(|(_, l)| is_tar(l) && l.contains("linux") && arch_ok(l)) {
                return Some(a);
            }
            if let Some((a, _)) = valid.iter().find(|(_, l)| is_tar(l) && l.contains("linux")) {
                return Some(a);
            }
            if let Some((a, _)) = valid.iter().find(|(_, l)| is_tar(l) && !l.contains("win") && !l.contains("android") && !l.contains("mac") && !l.contains("darwin")) {
                return Some(a);
            }
            // Rezerva: .pkg.tar.zst ili AppImage
            if let Some((a, _)) = valid.iter().find(|(_, l)| is_pkg(l)) {
                return Some(a);
            }
            if let Some((a, _)) = valid.iter().find(|(_, l)| l.ends_with(".appimage") && arch_ok(l)) {
                return Some(a);
            }
            if let Some((a, _)) = valid.iter().find(|(_, l)| l.ends_with(".appimage")) {
                return Some(a);
            }
            None
        }
        "android" => {
            let apks: Vec<(&Asset, &str)> = valid.iter().filter(|(_, l)| l.ends_with(".apk")).map(|(a, l)| (*a, l.as_str())).collect();
            if apks.is_empty() {
                return None;
            }
            match arch {
                "aarch64" => {
                    if let Some((a, _)) = apks.iter().find(|(_, l)| l.contains("arm64-v8a") || l.contains("arm64") || l.contains("aarch64") || l.contains("64bit")) {
                        return Some(a);
                    }
                    if let Some((a, _)) = apks.iter().find(|(_, l)| l.contains("universal")) {
                        return Some(a);
                    }
                    if let Some((a, _)) = apks.iter().find(|(_, l)| !l.contains("armeabi") && !l.contains("armv7") && !l.contains("32bit") && !l.contains("x86")) {
                        return Some(a);
                    }
                }
                "arm" => {
                    if let Some((a, _)) = apks.iter().find(|(_, l)| l.contains("armeabi-v7a") || l.contains("armeabi") || l.contains("armv7") || l.contains("32bit")) {
                        return Some(a);
                    }
                    if let Some((a, _)) = apks.iter().find(|(_, l)| l.contains("universal")) {
                        return Some(a);
                    }
                    if let Some((a, _)) = apks.iter().find(|(_, l)| !l.contains("arm64") && !l.contains("aarch64") && !l.contains("64bit") && !l.contains("x86")) {
                        return Some(a);
                    }
                }
                "x86_64" => {
                    if let Some((a, _)) = apks.iter().find(|(_, l)| l.contains("x86_64") || l.contains("x64")) {
                        return Some(a);
                    }
                    if let Some((a, _)) = apks.iter().find(|(_, l)| l.contains("universal")) {
                        return Some(a);
                    }
                }
                _ => {
                    if let Some((a, _)) = apks.iter().find(|(_, l)| l.contains("universal")) {
                        return Some(a);
                    }
                }
            }
            apks.first().map(|(a, _)| *a)
        }
        _ => None,
    }
}

fn current_os() -> &'static str {
    if cfg!(target_os = "android") {
        "android"
    } else if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        std::env::consts::OS
    }
}

/// Parsira GitHub API JSON za `/releases/latest` u [`ReleaseInfo`].
pub fn parse_release_json(v: &Value, os: &str, arch: &str, prefer_pacman: bool) -> Result<ReleaseInfo, String> {
    let tag = v.get("tag_name").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if tag.is_empty() {
        return Err(crate::i18n::tr("GitHub release has no version tag.", "GitHub izdanje nema oznaku verzije.").into());
    }
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    let name = v.get("name").and_then(Value::as_str).unwrap_or(&tag).trim().to_string();
    let notes = v.get("body").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let html_url = v.get("html_url").and_then(Value::as_str).unwrap_or("").trim().to_string();

    let mut assets = vec![];
    if let Some(arr) = v.get("assets").and_then(Value::as_array) {
        for item in arr {
            let aname = item.get("name").and_then(Value::as_str).unwrap_or("").trim();
            let aurl = item.get("browser_download_url").and_then(Value::as_str).unwrap_or("").trim();
            let asize = item.get("size").and_then(Value::as_u64).unwrap_or(0);
            if !aname.is_empty() && !aurl.is_empty() {
                assets.push(Asset { name: aname.to_string(), url: aurl.to_string(), size: asize });
            }
        }
    }
    let picked = select_asset(&assets, os, arch, prefer_pacman);
    let display_name = if name.is_empty() { format!("Lumo {tag}") } else { name };
    Ok(ReleaseInfo {
        version,
        tag,
        name: display_name,
        notes,
        html_url,
        asset_name: picked.map(|a| a.name.clone()),
        asset_url: picked.map(|a| a.url.clone()),
        asset_size: picked.map(|a| a.size).unwrap_or(0),
    })
}

/// Proverava GitHub Releases za najnoviju verziju (blokirajuće; pozivati na pozadinskoj niti).
pub fn check_latest() -> Result<CheckResult, String> {
    let Some(r) = repo() else {
        return Ok(CheckResult::NotConfigured);
    };
    let url = format!("https://api.github.com/repos/{r}/releases/latest");
    let headers = [
        ("Accept", "application/vnd.github+json"),
        ("X-GitHub-Api-Version", "2022-11-28"),
    ];
    let v = match http::get_json_h(&url, 12_000, false, &headers) {
        Ok(v) => v,
        Err(http::HttpError::Status(404)) => return Ok(CheckResult::UpToDate(CURRENT_VERSION.to_string())),
        Err(http::HttpError::Status(403 | 429)) => {
            return Err(crate::i18n::tr("GitHub rate limit reached — please try again later.", "GitHub ograničenje zahteva — probaj ponovo kasnije.").into())
        }
        Err(e) => return Err(e.to_string()),
    };
    if v.get("draft").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(CheckResult::UpToDate(CURRENT_VERSION.to_string()));
    }
    let info = parse_release_json(&v, current_os(), std::env::consts::ARCH, linux_pacman_managed())?;
    if is_newer(&info.tag, CURRENT_VERSION) {
        Ok(CheckResult::Available(info))
    } else {
        Ok(CheckResult::UpToDate(CURRENT_VERSION.to_string()))
    }
}

/// Folder u kešu gde se preuzimaju instalacioni fajlovi (isti koristi i Android `UpdateFileProvider`).
pub fn update_dir() -> PathBuf {
    let d = paths::cache_dir().join("update");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "lumo-update.bin".into());
    let clean: String = base
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    if clean.is_empty() || clean == "." || clean == ".." {
        "lumo-update.bin".into()
    } else {
        clean
    }
}

/// Preuzima instalacioni fajl u `<cache>/update/<filename>` sa prijavom napretka i mogućnošću otkazivanja.
/// Ako isti fajl sa očekivanom veličinom već postoji u kešu, vraća ga odmah (korisno posle dodele dozvole na Androidu).
pub fn download_asset(
    url: &str,
    filename: &str,
    expected_size: u64,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<PathBuf, String> {
    let dir = update_dir();
    let safe = sanitize_filename(filename);
    let dest = dir.join(&safe);

    // Ako je fajl već kompletno preuzet (npr. korisnik je upravo dozvolio instalaciju na Androidu)
    if expected_size > 0 {
        if let Ok(meta) = std::fs::metadata(&dest) {
            if meta.is_file() && meta.len() == expected_size {
                on_progress(expected_size, expected_size);
                return Ok(dest);
            }
        }
    }

    // Očisti stare fajlove / raspakovane foldere pre novog preuzimanja
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                let _ = std::fs::remove_dir_all(&p);
            } else {
                let _ = std::fs::remove_file(&p);
            }
        }
    }

    if cancel.load(Ordering::Relaxed) {
        return Err(crate::i18n::tr("Download cancelled.", "Preuzimanje je otkazano.").into());
    }

    let resp = http::open_stream(url, &[("Accept", "application/octet-stream")]).map_err(|e| e.to_string())?;
    let total = resp
        .header("content-length")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(expected_size);

    let part = dir.join(format!("{safe}.part"));
    let mut out = std::fs::File::create(&part).map_err(|e| format!("{}: {e}", crate::i18n::tr("Could not create file", "Nije moguće napraviti fajl")))?;
    let mut reader = resp.reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    let mut last_cb = Instant::now();
    on_progress(0, total);

    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(out);
            let _ = std::fs::remove_file(&part);
            return Err(crate::i18n::tr("Download cancelled.", "Preuzimanje je otkazano.").into());
        }
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                drop(out);
                let _ = std::fs::remove_file(&part);
                return Err(format!("{}: {e}", crate::i18n::tr("Download interrupted", "Prekid preuzimanja")));
            }
        };
        if let Err(e) = out.write_all(&buf[..n]) {
            drop(out);
            let _ = std::fs::remove_file(&part);
            return Err(format!("{}: {e}", crate::i18n::tr("Disk write error", "Greška pri upisu na disk")));
        }
        done += n as u64;
        if last_cb.elapsed() >= Duration::from_millis(120) {
            last_cb = Instant::now();
            on_progress(done, total);
        }
    }

    if let Err(e) = out.flush() {
        drop(out);
        let _ = std::fs::remove_file(&part);
        return Err(format!("{}: {e}", crate::i18n::tr("Failed to save file", "Greška pri čuvanju fajla")));
    }
    drop(out);

    if expected_size > 0 && done != expected_size {
        let _ = std::fs::remove_file(&part);
        return Err(crate::i18n::tr("Downloaded file is incomplete — please try again.", "Preuzeti fajl je nepotpun — probaj ponovo.").into());
    }

    let _ = std::fs::remove_file(&dest);
    if let Err(e) = std::fs::rename(&part, &dest) {
        let _ = std::fs::remove_file(&part);
        return Err(format!("{}: {e}", crate::i18n::tr("Failed to move file", "Greška pri premeštanju fajla")));
    }
    on_progress(done, total.max(done));
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalize_repos() {
        assert_eq!(normalize_repo(""), None);
        assert_eq!(normalize_repo("   "), None);
        assert_eq!(normalize_repo("owner/Lumo"), Some("owner/Lumo".into()));
        assert_eq!(normalize_repo("https://github.com/owner/Lumo/"), Some("owner/Lumo".into()));
        assert_eq!(normalize_repo("https://github.com/owner/Lumo.git"), Some("owner/Lumo".into()));
        assert_eq!(normalize_repo("github.com/owner/Lumo/releases"), Some("owner/Lumo".into()));
    }

    #[test]
    fn version_compare() {
        assert!(is_newer("v2.0.1", "2.0.0"));
        assert!(is_newer("2.1.0", "2.0.9"));
        assert!(is_newer("v3.0.0", "2.9.9"));
        assert!(!is_newer("v2.0.0", "2.0.0"));
        assert!(!is_newer("v1.9.9", "2.0.0"));
        assert!(is_newer("2.1.0", "2.1.0-beta.1"));
        assert!(!is_newer("2.1.0-beta.1", "2.1.0"));
        assert!(is_newer("2.1.0-rc.1", "2.1.0-beta.2"));
    }

    #[test]
    fn asset_selection_all_platforms() {
        let assets = vec![
            Asset { name: "Lumo-2.1.0-Setup.exe".into(), url: "https://x/setup.exe".into(), size: 10 },
            Asset { name: "Lumo-2.1.0-Setup.exe.sha256".into(), url: "https://x/sha".into(), size: 1 },
            Asset { name: "lumo-2.1.0-linux-x86_64.tar.gz".into(), url: "https://x/linux.tar.gz".into(), size: 20 },
            Asset { name: "lumo-2.1.0-1-x86_64.pkg.tar.zst".into(), url: "https://x/pkg.zst".into(), size: 21 },
            Asset { name: "Lumo-2.1.0-arm64-v8a.apk".into(), url: "https://x/arm64.apk".into(), size: 30 },
            Asset { name: "Lumo-2.1.0-armeabi-v7a.apk".into(), url: "https://x/armv7.apk".into(), size: 28 },
        ];

        assert_eq!(select_asset(&assets, "windows", "x86_64", false).unwrap().name, "Lumo-2.1.0-Setup.exe");
        assert_eq!(select_asset(&assets, "linux", "x86_64", false).unwrap().name, "lumo-2.1.0-linux-x86_64.tar.gz");
        assert_eq!(select_asset(&assets, "linux", "x86_64", true).unwrap().name, "lumo-2.1.0-1-x86_64.pkg.tar.zst");
        assert_eq!(select_asset(&assets, "android", "aarch64", false).unwrap().name, "Lumo-2.1.0-arm64-v8a.apk");
        assert_eq!(select_asset(&assets, "android", "arm", false).unwrap().name, "Lumo-2.1.0-armeabi-v7a.apk");
    }

    #[test]
    fn parse_github_release() {
        let raw = json!({
            "tag_name": "v2.1.0",
            "name": "Lumo 2.1.0",
            "body": "- Popravke i ubrzanja",
            "html_url": "https://github.com/user/LumoRS/releases/tag/v2.1.0",
            "assets": [
                { "name": "Lumo-2.1.0-Setup.exe", "browser_download_url": "https://example.com/Lumo-2.1.0-Setup.exe", "size": 123456 }
            ]
        });
        let info = parse_release_json(&raw, "windows", "x86_64", false).unwrap();
        assert_eq!(info.version, "2.1.0");
        assert_eq!(info.asset_name.as_deref(), Some("Lumo-2.1.0-Setup.exe"));
        assert_eq!(info.asset_size, 123456);
    }
}
