//! Podešavanja (isti ključevi kao Prefs.kt i prefs.json Python verzije).

use parking_lot::RwLock;
use serde_json::{Map, Value};
use std::path::PathBuf;

use crate::{durable, paths};

pub const SUB_SIZE_NAMES: [&str; 5] = ["Vrlo mala", "Mala", "Srednja", "Velika", "Vrlo velika"];
pub const SUB_SIZE_NAMES_EN: [&str; 5] = ["Very small", "Small", "Medium", "Large", "Very large"];
/// Visina slova u pikselima za 1080p sliku (plejer skalira prema stvarnoj visini).
pub const SUB_SIZES: [f32; 5] = [18.0, 22.0, 28.0, 34.0, 42.0];

pub const INTRO_OFF: i64 = 0;
pub const INTRO_BUTTON: i64 = 1;
pub const INTRO_AUTO: i64 = 2;
pub const INTRO_NAMES: [&str; 3] = ["Isključeno", "Dugme „Preskoči uvod“", "Automatski"];
pub const INTRO_NAMES_EN: [&str; 3] = ["Off", "\"Skip intro\" button", "Automatic"];

/// Bafer za video (mpv keš unapred). 0 = automatski.
pub const BUFFER_OPTIONS_MB: [i64; 5] = [0, 64, 150, 400, 1024];

pub const HWDEC_VALUES: [&str; 3] = ["auto-safe", "auto-copy-safe", "no"];
pub const HWDEC_NAMES: [&str; 3] = ["Automatski (preporučeno)", "Kompatibilni režim (kopiranje)", "Isključeno (procesor)"];
pub const HWDEC_NAMES_EN: [&str; 3] = ["Automatic (recommended)", "Compatibility mode (copy-back)", "Off (CPU)"];

pub fn sub_size_names() -> [&'static str; 5] {
    if crate::i18n::is_sr() { SUB_SIZE_NAMES } else { SUB_SIZE_NAMES_EN }
}
pub fn intro_names() -> [&'static str; 3] {
    if crate::i18n::is_sr() { INTRO_NAMES } else { INTRO_NAMES_EN }
}
pub fn hwdec_names() -> [&'static str; 3] {
    if crate::i18n::is_sr() { HWDEC_NAMES } else { HWDEC_NAMES_EN }
}

pub struct Prefs {
    path: PathBuf,
    d: RwLock<Map<String, Value>>,
}

impl Prefs {
    pub fn open() -> Prefs {
        Self::open_at(paths::config_dir().join("prefs.json"))
    }

    pub fn open_at(path: PathBuf) -> Prefs {
        let d = match durable::read_json(&path) {
            Ok(Some(Value::Object(m))) => m,
            _ => Map::new(),
        };
        let p = Prefs { path, d: RwLock::new(d) };
        crate::i18n::set_lang(&p.ui_lang());
        crate::privacy::configure(p.privacy_mode(), &p.proxy_url(), p.block_direct_p2p());
        p
    }

    fn get(&self, key: &str) -> Option<Value> {
        self.d.read().get(key).filter(|v| !v.is_null()).cloned()
    }

    fn set(&self, key: &str, v: Value) {
        let data = {
            let mut d = self.d.write();
            if d.get(key) == Some(&v) {
                return;
            }
            d.insert(key.to_string(), v);
            serde_json::to_string_pretty(&*d).unwrap_or_default()
        };
        durable::write_atomic(&self.path, &data, false);
    }

    pub fn contains(&self, key: &str) -> bool {
        self.d.read().contains_key(key)
    }

    fn get_bool(&self, key: &str, def: bool) -> bool {
        match self.get(key) {
            Some(Value::Bool(b)) => b,
            Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(def),
            Some(Value::String(s)) => !s.is_empty(),
            _ => def,
        }
    }

    fn get_int(&self, key: &str, def: i64) -> i64 {
        match self.get(key) {
            Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(def),
            Some(Value::String(s)) => s.trim().parse().unwrap_or(def),
            Some(Value::Bool(b)) => b as i64,
            _ => def,
        }
    }

    fn get_str(&self, key: &str, def: &str) -> String {
        match self.get(key) {
            Some(Value::String(s)) => s,
            _ => def.to_string(),
        }
    }

    // --- vrednosti -------------------------------------------------------------------------

    /// Jezik korisničkog interfejsa ("en" podrazumevano, ili "sr").
    pub fn ui_lang(&self) -> String {
        let v = self.get_str("ui_lang", "en").to_lowercase();
        if crate::i18n::LANGS.contains(&v.as_str()) { v } else { "en".into() }
    }
    pub fn set_ui_lang(&self, v: &str) {
        let clean = if crate::i18n::LANGS.contains(&v) { v } else { "en" };
        self.set("ui_lang", Value::from(clean));
        crate::i18n::set_lang(clean);
    }

    /// Jezici titlova po prioritetu, podrazumevano "eng".
    pub fn sub_langs(&self) -> String {
        self.get_str("sub_langs", "eng")
    }
    pub fn set_sub_langs(&self, v: &str) {
        self.set("sub_langs", Value::from(v));
    }
    pub fn sub_lang_list(&self) -> Vec<String> {
        self.sub_langs().split([',', ' ', ';']).map(|x| x.trim().to_lowercase()).filter(|x| !x.is_empty()).collect()
    }

    pub fn auto_subs(&self) -> bool {
        self.get_bool("auto_subs", true)
    }
    pub fn set_auto_subs(&self, v: bool) {
        self.set("auto_subs", Value::from(v));
    }

    /// Indeks u SUB_SIZE_NAMES (0 = vrlo mala … 4 = vrlo velika).
    pub fn sub_size(&self) -> usize {
        self.get_int("sub_size2", 2).clamp(0, SUB_SIZES.len() as i64 - 1) as usize
    }
    pub fn set_sub_size(&self, v: usize) {
        self.set("sub_size2", Value::from(v.min(SUB_SIZES.len() - 1)));
    }
    pub fn sub_size_px(&self) -> f32 {
        SUB_SIZES[self.sub_size()]
    }

    /// URL Stremio streaming servera (npr. http://192.168.1.10:11470) za torrent izvore.
    pub fn server_url(&self) -> String {
        self.get_str("server_url", "")
    }
    pub fn set_server_url(&self, v: &str) {
        self.set("server_url", Value::from(v));
    }

    /// 0 = automatski, inače MB keša unapred u plejeru.
    pub fn buffer_mb(&self) -> i64 {
        self.get_int("buffer_mb2", 0)
    }
    pub fn set_buffer_mb(&self, v: i64) {
        self.set("buffer_mb2", Value::from(v));
    }
    pub fn buffer_bytes(&self) -> u64 {
        let mut mb = self.buffer_mb();
        if mb <= 0 {
            mb = auto_buffer_mb();
        }
        (mb as u64) << 20
    }

    pub fn torrentio_added(&self) -> bool {
        self.get_bool("torrentio_added", false)
    }
    pub fn set_torrentio_added(&self, v: bool) {
        self.set("torrentio_added", Value::from(v));
    }

    /// Kvaliteti izvora koji se ne prikazuju (vidi quality::OPTIONS).
    pub fn hidden_qualities(&self) -> std::collections::BTreeSet<String> {
        self.get_str("hidden_q", "").split(',').filter(|x| !x.is_empty()).map(String::from).collect()
    }
    pub fn set_hidden_qualities(&self, v: &std::collections::BTreeSet<String>) {
        self.set("hidden_q", Value::from(v.iter().cloned().collect::<Vec<_>>().join(",")));
    }

    /// Kratka obaveštenja na ekranu. Podrazumevano isključena (greške se prikazuju uvek).
    pub fn notifications(&self) -> bool {
        self.get_bool("notifications", false)
    }
    pub fn set_notifications(&self, v: bool) {
        self.set("notifications", Value::from(v));
    }

    /// Automatska sinhronizacija titla sa govorom (podrazumevano isključena).
    pub fn auto_sub_sync(&self) -> bool {
        self.get_bool("auto_sub_sync", false)
    }
    pub fn set_auto_sub_sync(&self, v: bool) {
        self.set("auto_sub_sync", Value::from(v));
    }

    /// 0 = isključeno, 1 = dugme „Preskoči uvod“ (podrazumevano), 2 = automatski.
    pub fn intro_mode(&self) -> i64 {
        self.get_int("intro_mode", INTRO_BUTTON).clamp(0, 2)
    }
    pub fn set_intro_mode(&self, v: i64) {
        self.set("intro_mode", Value::from(v.clamp(0, 2)));
    }

    /// Bez ijedne animacije.
    pub fn ultra_performance(&self) -> bool {
        self.get_bool("ultra_perf", false)
    }
    pub fn set_ultra_performance(&self, v: bool) {
        self.set("ultra_perf", Value::from(v));
    }

    pub fn external_player(&self) -> bool {
        self.get_bool("external_player", false)
    }
    pub fn set_external_player(&self, v: bool) {
        self.set("external_player", Value::from(v));
    }

    pub fn hwdec(&self) -> String {
        let v = self.get_str("hwdec", "auto-safe");
        if HWDEC_VALUES.contains(&v.as_str()) {
            v
        } else {
            "auto-safe".into()
        }
    }
    pub fn set_hwdec(&self, v: &str) {
        self.set("hwdec", Value::from(if HWDEC_VALUES.contains(&v) { v } else { "auto-safe" }));
    }

    pub fn volume(&self) -> i64 {
        self.get_int("volume", 100).clamp(0, 130)
    }
    pub fn set_volume(&self, v: i64) {
        self.set("volume", Value::from(v.clamp(0, 130)));
    }

    /// Folder za preuzimanja ("" = podrazumevani Video/Lumo).
    pub fn downloads_dir(&self) -> String {
        self.get_str("downloads_dir", "")
    }
    pub fn set_downloads_dir(&self, v: &str) {
        self.set("downloads_dir", Value::from(v));
    }

    pub fn window_geometry(&self) -> Map<String, Value> {
        match self.get("window") {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        }
    }
    pub fn set_window_geometry(&self, v: Map<String, Value>) {
        self.set("window", Value::Object(v));
    }

    /// Režim privatnosti (enkriptovani DNS, anoniman identitet, bez seedovanja i LAN/UPnP curenja).
    pub fn privacy_mode(&self) -> bool {
        self.get_bool("privacy_mode", true)
    }
    pub fn set_privacy_mode(&self, v: bool) {
        self.set("privacy_mode", Value::from(v));
        crate::privacy::configure(v, &self.proxy_url(), self.block_direct_p2p());
        crate::torrent::engine().reload_privacy();
    }

    /// Opcioni SOCKS5 / HTTP proxy za skrivanje IP adrese i lokacije.
    pub fn proxy_url(&self) -> String {
        self.get_str("proxy_url", "")
    }
    pub fn set_proxy_url(&self, v: &str) {
        let clean = v.trim();
        self.set("proxy_url", Value::from(clean));
        crate::privacy::configure(self.privacy_mode(), clean, self.block_direct_p2p());
        crate::torrent::engine().reload_privacy();
    }

    /// Blokiraj direktne P2P torrente kada nije zadat SOCKS5 proxy (štiti od curenja IP adrese).
    pub fn block_direct_p2p(&self) -> bool {
        self.get_bool("block_direct_p2p", false)
    }
    pub fn set_block_direct_p2p(&self, v: bool) {
        self.set("block_direct_p2p", Value::from(v));
        crate::privacy::configure(self.privacy_mode(), &self.proxy_url(), v);
    }

    /// Verzija aplikacije u kojoj je korisnik kliknuo X na obaveštenju o ažuriranju.
    /// Dok je trenutna verzija jednaka ovoj vrednosti, obaveštenje pri pokretanju se ne prikazuje ponovo.
    pub fn update_dismissed_from(&self) -> String {
        self.get_str("update_dismissed_from", "")
    }
    pub fn set_update_dismissed_from(&self, v: &str) {
        self.set("update_dismissed_from", Value::from(v));
    }

    /// Opšte vrednosti (npr. za migraciju i ključeve koje drugi delovi čuvaju sami).
    pub fn raw(&self, key: &str) -> Option<Value> {
        self.get(key)
    }
    pub fn set_raw(&self, key: &str, v: Value) {
        self.set(key, v);
    }
}

/// True na 32-bitnom Androidu ili Android uređajima sa <= 1,5 GB RAM-a (projektori, TV stick-ovi).
pub fn is_low_ram_android() -> bool {
    if !cfg!(target_os = "android") {
        return false;
    }
    if cfg!(target_pointer_width = "32") {
        return true;
    }
    let total = total_ram_bytes();
    total > 0 && total < (3 << 29)
}

/// Automatski bafer prema količini RAM-a (Android štedi memoriju za sistem i MediaCodec; ručni izbor u podešavanjima se ne menja).
pub fn auto_buffer_mb() -> i64 {
    let total = total_ram_bytes();
    if cfg!(target_os = "android") {
        if total == 0 {
            return if cfg!(target_pointer_width = "32") { 16 } else { 64 };
        }
        if cfg!(target_pointer_width = "32") {
            // 32-bit projektori / TV box-ovi (1–2 GB RAM): manji bafer čuva RAM za MediaCodec i GLES
            return if total >= 5 << 29 {
                32
            } else if total >= 3 << 29 {
                20
            } else {
                12
            };
        }
        // MemTotal na 2 GB uređajima je ~1.8 GiB (< 2.5 GiB), na 4 GB ~3.7 GiB (< 5.5 GiB)
        return if total >= 11 << 29 {
            96
        } else if total >= 5 << 29 {
            64
        } else {
            32
        };
    }
    if total == 0 {
        return 150;
    }
    if total >= 15 << 30 {
        400
    } else if total >= 7 << 30 {
        250
    } else if total >= 3 << 30 {
        150
    } else {
        64
    }
}

pub fn total_ram_bytes() -> u64 {
    static RAM: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *RAM.get_or_init(|| {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            if let Ok(t) = std::fs::read_to_string("/proc/meminfo") {
                for l in t.lines() {
                    if let Some(v) = l.strip_prefix("MemTotal:") {
                        let kb: u64 = v.trim().trim_end_matches("kB").trim().parse().unwrap_or(0);
                        return kb * 1024;
                    }
                }
            }
            0
        }
        #[cfg(windows)]
        {
            #[repr(C)]
            struct MemoryStatusEx {
                len: u32,
                load: u32,
                total_phys: u64,
                avail_phys: u64,
                total_page: u64,
                avail_page: u64,
                total_virt: u64,
                avail_virt: u64,
                avail_ext: u64,
            }
            #[link(name = "kernel32")]
            extern "system" {
                fn GlobalMemoryStatusEx(p: *mut MemoryStatusEx) -> i32;
            }
            let mut st: MemoryStatusEx = unsafe { std::mem::zeroed() };
            st.len = std::mem::size_of::<MemoryStatusEx>() as u32;
            if unsafe { GlobalMemoryStatusEx(&mut st) } != 0 {
                return st.total_phys;
            }
            0
        }
        #[cfg(not(any(target_os = "linux", target_os = "android", windows)))]
        {
            0
        }
    })
}
