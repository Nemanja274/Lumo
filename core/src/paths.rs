//! Gde Lumo čuva podatke.
//!
//! Linux (CachyOS): podešavanja i biblioteka u ~/.config/lumo, keš u ~/.cache/lumo
//! Windows:         podešavanja u %APPDATA%\Lumo, keš u %LOCALAPPDATA%\Lumo\cache
//! Android:         interni folder aplikacije (postavlja se pri pokretanju, `init`)
//!
//! Isti folderi kao Python verzija za računar — podešavanja, biblioteka i Moja lista se preuzimaju
//! bez ikakve konverzije. LUMO_HOME (testovi, prenosiva instalacija) sve smešta u jedan folder.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static OVERRIDE: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();

/// Android (i testovi): eksplicitni folderi za podatke i keš.
pub fn init(config: PathBuf, cache: PathBuf) {
    let _ = OVERRIDE.set((config, cache));
}

fn ensure(p: PathBuf) -> PathBuf {
    let _ = std::fs::create_dir_all(&p);
    p
}

fn home() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(h) = std::env::var_os("USERPROFILE") {
            return PathBuf::from(h);
        }
    }
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

fn home_override() -> Option<PathBuf> {
    std::env::var_os("LUMO_HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Trajni podaci (Android: SharedPreferences + filesDir).
pub fn config_dir() -> PathBuf {
    if let Some((c, _)) = OVERRIDE.get() {
        return ensure(c.clone());
    }
    if let Some(o) = home_override() {
        return ensure(o.join("config"));
    }
    if cfg!(windows) {
        let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| home().join("AppData").join("Roaming"));
        return ensure(base.join("Lumo"));
    }
    if cfg!(target_os = "macos") {
        return ensure(home().join("Library").join("Application Support").join("Lumo"));
    }
    let base = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".config"));
    ensure(base.join("lumo"))
}

/// Isto što i Android filesDir (biblioteka, lista, uvodi…).
pub fn files_dir() -> PathBuf {
    config_dir()
}

/// Keš koji sme da se obriše (HTTP, slike, torrent delovi).
pub fn cache_dir() -> PathBuf {
    if let Some((_, c)) = OVERRIDE.get() {
        return ensure(c.clone());
    }
    if let Some(o) = home_override() {
        return ensure(o.join("cache"));
    }
    if cfg!(windows) {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| home().join("AppData").join("Local"));
        return ensure(base.join("Lumo").join("cache"));
    }
    if cfg!(target_os = "macos") {
        return ensure(home().join("Library").join("Caches").join("Lumo"));
    }
    let base = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".cache"));
    ensure(base.join("lumo"))
}

pub fn platform_name() -> &'static str {
    if cfg!(target_os = "android") {
        "Android"
    } else if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "Linux"
    }
}

pub fn is_android() -> bool {
    cfg!(target_os = "android")
}

static DEFAULT_DOWNLOADS: OnceLock<PathBuf> = OnceLock::new();

/// Android: Android/data/rs.lumo.tv/files/Movies/Lumo (kao Kotlin verzija, bez posebnih dozvola).
pub fn set_default_downloads_dir(p: PathBuf) {
    let _ = DEFAULT_DOWNLOADS.set(p);
}

/// Podrazumevani folder za preuzimanja (Video/Lumo ili Videos\Lumo).
pub fn default_downloads_dir() -> PathBuf {
    if let Some(o) = home_override() {
        return o.join("downloads");
    }
    if let Some(p) = DEFAULT_DOWNLOADS.get() {
        return p.clone();
    }
    if cfg!(target_os = "android") {
        return files_dir().join("Movies").join("Lumo");
    }
    if cfg!(windows) {
        return home().join("Videos").join("Lumo");
    }
    // XDG_VIDEOS_DIR iz user-dirs.dirs, ako postoji
    let cfg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"));
    if let Ok(t) = std::fs::read_to_string(cfg.join("user-dirs.dirs")) {
        for line in t.lines() {
            if let Some(v) = line.strip_prefix("XDG_VIDEOS_DIR=") {
                let v = v.trim().trim_matches('"').replace("$HOME", &home().to_string_lossy());
                if !v.is_empty() {
                    return Path::new(&v).join("Lumo");
                }
            }
        }
    }
    home().join("Videos").join("Lumo")
}
