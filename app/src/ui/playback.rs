//! Puštanje izvora (Playback.play / s_playAction): ugrađeni plejer, eksterni plejer, torrent,
//! YouTube, spoljni link; preuzimanje izvora i preuzeti fajlovi.

use crate::app::{App, Core};
use lumo_core::addon::Stream;
use lumo_core::downloads::{self as dl, Item as DlItem};
use serde_json::{json, Value};
use std::path::Path;

/// Kontekst sadržaja (ctx iz QML-a): naslov, epizoda, slike.
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    pub type_: String,
    pub meta_id: String,
    pub video_id: String,
    pub name: String,
    pub poster: String,
    pub background: String,
    pub label: Option<String>,
}

pub fn display_title(ctx: &Ctx) -> String {
    match &ctx.label {
        Some(l) if !l.is_empty() => format!("{} – {}", ctx.name, l),
        _ => ctx.name.clone(),
    }
}

pub enum PlayAction {
    Toast(String),
    Nothing,
    Player { stream: Stream, external_after_prepare: bool },
}

// --- spoljni programi --------------------------------------------------------------------------

/// Otvara link u podrazumevanom programu sistema (pregledač, torrent klijent...).
pub fn open_url(url: &str) -> bool {
    #[cfg(target_os = "android")]
    {
        return crate::android::open_url(url);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        return std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .creation_flags(0x08000000)
            .spawn()
            .is_ok();
    }
    #[cfg(all(unix, not(target_os = "android")))]
    {
        for opener in ["xdg-open", "gio", "open"] {
            let mut c = std::process::Command::new(opener);
            if opener == "gio" {
                c.arg("open");
            }
            c.arg(url).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
            if c.spawn().is_ok() {
                return true;
            }
        }
        false
    }
}

fn which(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
        if cfg!(windows) {
            let p = dir.join(format!("{name}.exe"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Eksterni plejeri (mpv / VLC / Celluloid…; na Windowsu i VLC iz Program Files).
fn external_candidates() -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    let names: &[&str] = if cfg!(windows) {
        &["mpv", "vlc", "mpc-hc64", "mpc-hc", "PotPlayerMini64"]
    } else {
        &["mpv", "vlc", "celluloid", "haruna", "smplayer", "totem", "mplayer"]
    };
    for n in names {
        if let Some(p) = which(n) {
            out.push(p);
        }
    }
    if cfg!(windows) {
        for base in [std::env::var_os("ProgramFiles"), std::env::var_os("ProgramFiles(x86)")].into_iter().flatten() {
            for rel in ["VideoLAN\\VLC\\vlc.exe", "MPC-HC\\mpc-hc64.exe", "DAUM\\PotPlayer\\PotPlayerMini64.exe"] {
                let p = Path::new(&base).join(rel);
                if p.exists() {
                    out.push(p);
                }
            }
        }
    }
    out
}

/// Poruka kad eksterni plejer nije pronađen.
pub fn no_external() -> &'static str {
    if cfg!(target_os = "android") {
        lumo_core::i18n::tr("No external player found (e.g. VLC or Just Player).", "Nije pronađen eksterni plejer (npr. VLC ili Just Player).")
    } else {
        lumo_core::i18n::tr("No external player found (e.g. mpv or VLC).", "Nije pronađen eksterni plejer (npr. mpv ili VLC).")
    }
}

pub fn open_external(url: &str, title: &str, headers: &[(String, String)]) -> bool {
    #[cfg(target_os = "android")]
    {
        let ok = crate::android::open_video(url, title, headers);
        // torrent sa lokalnog servera: proces mora da ostane živ dok eksterni plejer čita
        let local = format!("http://127.0.0.1:{}/", lumo_core::torrent::server::server().port());
        if ok && url.starts_with(&local) {
            crate::platform::torrent_service(true);
        }
        return ok;
    }
    #[allow(unreachable_code)]
    for exe in external_candidates() {
        let name = exe.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        let mut args: Vec<String> = vec![];
        let mut after: Vec<String> = vec![];
        if name.starts_with("mpv") {
            args.push(format!("--force-media-title={title}"));
            // jedno zaglavlje po opciji (vrednost sme da sadrži zarez)
            for (k, v) in headers {
                args.push(format!("--http-header-fields-append={k}: {v}"));
            }
        } else if name.starts_with("vlc") {
            args.push(format!("--meta-title={title}"));
            if let Some((_, ua)) = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("User-Agent")) {
                after.push(format!(":http-user-agent={ua}"));
            }
        }
        args.push(url.to_string());
        args.extend(after);
        let mut c = std::process::Command::new(&exe);
        c.args(&args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x00000008);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            c.process_group(0);
        }
        if c.spawn().is_ok() {
            return true;
        }
    }
    open_url(url)
}

// --- izbor izvora ------------------------------------------------------------------------------

/// Stream koji plejer može da pusti: HTTP URL, torrent preko Stremio servera ili ugrađeni engine.
pub fn resolve(core: &Core, s: &Stream) -> Option<Stream> {
    if s.url.is_some() {
        return Some(s.clone());
    }
    let h = s.info_hash.as_ref()?;
    let mut server = core.prefs.server_url().trim().trim_end_matches('/').to_string();
    if !server.is_empty() && !server.contains("://") {
        server = format!("http://{server}");
    }
    if !server.is_empty() {
        let mut u = format!("{server}/{h}/{}", s.file_idx.unwrap_or(-1));
        let trackers = lumo_core::torrent::trackers_from_sources(&s.sources);
        if !trackers.is_empty() {
            u.push('?');
            u.push_str(&trackers.iter().map(|t| format!("tr={}", lumo_core::http::enc(t))).collect::<Vec<_>>().join("&"));
        }
        return Some(s.with_url(&u));
    }
    lumo_core::torrent::engine().is_available().then(|| s.clone())
}

/// Šta raditi sa izabranim izvorom (isto kao Playback.play na Androidu).
pub fn play_action(core: &Core, ctx: &Ctx, s: &Stream, force_external: bool) -> PlayAction {
    if s.url.is_none() && s.info_hash.is_some() && lumo_core::privacy::should_block_p2p(&core.prefs.server_url()) {
        return PlayAction::Toast(
            lumo_core::i18n::tr(
                "Direct P2P torrent blocked by Privacy mode — pick an HTTPS/Debrid source or set a SOCKS5 proxy in Advanced settings.",
                "Direktan P2P torrent je blokiran režimom privatnosti — izaberi HTTPS/Debrid izvor ili podesi SOCKS5 proxy u Naprednim podešavanjima.",
            )
            .into(),
        );
    }
    let external = force_external || core.prefs.external_player();
    let title = display_title(ctx);
    if let Some(r) = resolve(core, s) {
        if let (Some(url), true) = (&r.url, external) {
            if !open_external(url, &title, &r.headers) {
                return PlayAction::Toast(no_external().into());
            }
            return PlayAction::Nothing;
        }
        let ext_after = external && r.url.is_none();
        return PlayAction::Player { stream: r, external_after_prepare: ext_after };
    }
    if let Some(h) = &s.info_hash {
        let magnet = format!("magnet:?xt=urn:btih:{h}&dn={}", lumo_core::http::enc(&title));
        if !open_url(&magnet) {
            return PlayAction::Toast(lumo_core::i18n::tr("Torrent engine is unavailable.", "Torrent engine nije dostupan.").into());
        }
        return PlayAction::Nothing;
    }
    if let Some(y) = &s.yt_id {
        open_url(&format!("https://www.youtube.com/watch?v={y}"));
        return PlayAction::Nothing;
    }
    if let Some(e) = &s.external_url {
        if !e.starts_with("http") || !open_url(e) {
            return PlayAction::Toast(lumo_core::i18n::tr("This link cannot be opened.", "Ovaj link nije moguće otvoriti.").into());
        }
        return PlayAction::Nothing;
    }
    PlayAction::Toast(lumo_core::i18n::tr("Unsupported stream source.", "Izvor nije podržan.").into())
}

/// Izvršava odluku: poruka ili plejer.
pub fn run_action(a: &App, ctx: &Ctx, act: PlayAction) {
    match act {
        PlayAction::Toast(t) => a.toast(&t),
        PlayAction::Nothing => {}
        PlayAction::Player { stream, external_after_prepare } => crate::player::page::open(a, ctx.clone(), stream, external_after_prepare),
    }
}

// --- preuzeti fajlovi ---------------------------------------------------------------------------

/// Stream objekat za preuzeti fajl (plejer ga pušta direktno sa diska).
pub fn local_stream(path: &str) -> Stream {
    let name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut hints = json!({ "filename": name });
    if size > 0 {
        hints["videoSize"] = Value::from(size);
    }
    let dl_label = lumo_core::i18n::tr("Downloaded", "Preuzeto");
    Stream::new(json!({ "url": path, "name": dl_label, "description": name, "behaviorHints": hints }), dl_label)
}

/// Puštanje preuzetog fajla (bez interneta i bez liste izvora).
pub fn play_local(a: &App, ctx: &Ctx) {
    let Some(path) = a.core.downloads.local_path(&ctx.video_id) else {
        a.toast(lumo_core::i18n::tr("Downloaded file not found.", "Preuzeti fajl nije pronađen."));
        return;
    };
    // Android: drugi programi ne mogu da čitaju fajlove aplikacije -> uvek ugrađeni plejer
    if a.core.prefs.external_player() && !cfg!(target_os = "android") {
        if !open_external(&path, &display_title(ctx), &[]) {
            a.toast(no_external());
        }
        return;
    }
    crate::player::page::open(a, ctx.clone(), local_stream(&path), false);
}

// --- preuzimanje ---------------------------------------------------------------------------------

/// (sezona, epizoda, naslov) iz keširane liste epizoda, ili iz ID-a ("tt123:1:2").
fn episode_info(core: &Core, ctx: &Ctx) -> (i64, i64, String) {
    let vid = &ctx.video_id;
    if let Some(m) = core.cache_get(&format!("{}:{}", ctx.type_, ctx.meta_id)) {
        if let Some(v) = m.videos.iter().find(|x| &x.id == vid) {
            return (v.season.unwrap_or(-1), v.episode.unwrap_or(-1), v.title.clone());
        }
    }
    let parts: Vec<&str> = vid.split(':').collect();
    if parts.len() >= 3 {
        let (s, e) = (parts[parts.len() - 2], parts[parts.len() - 1]);
        if let (Ok(s), Ok(e)) = (s.parse::<i64>(), e.parse::<i64>()) {
            let label = ctx.label.clone().unwrap_or_default();
            let title = label.split_once(" · ").map(|x| x.1.to_string()).unwrap_or_default();
            return (s, e, title);
        }
    }
    (-1, -1, String::new())
}

/// "Preuzmi" iz liste izvora: direktan link (i debrid) ili torrent.
pub fn download_start(core: &Core, ctx: &Ctx, s: &Stream) -> (bool, String) {
    let mut kind = "http";
    let mut url = s.url.clone();
    if url.is_none() && s.info_hash.is_some() {
        if lumo_core::privacy::should_block_p2p(&core.prefs.server_url()) {
            return (
                false,
                lumo_core::i18n::tr(
                    "Direct P2P torrent download is blocked by Privacy mode — use an HTTPS/Debrid source or set a SOCKS5 proxy.",
                    "Direktno P2P preuzimanje torrenta je blokirano režimom privatnosti — koristi HTTPS/Debrid izvor ili podesi SOCKS5 proxy.",
                )
                .into(),
            );
        }
        if lumo_core::torrent::engine().is_available() {
            kind = "torrent";
        } else {
            url = resolve(core, s).and_then(|r| r.url);
            if url.is_none() {
                return (false, lumo_core::i18n::tr("Torrent engine is unavailable.", "Torrent engine nije dostupan.").into());
            }
        }
    } else if url.is_none() {
        return (
            false,
            lumo_core::i18n::tr(
                "This source cannot be downloaded (not a direct link or torrent).",
                "Ovaj izvor ne može da se preuzme (nije direktan link ni torrent).",
            )
            .into(),
        );
    }
    let type_ = if ctx.type_.is_empty() { "movie".to_string() } else { ctx.type_.clone() };
    let (season, episode, title) = if type_ != "movie" { episode_info(core, ctx) } else { (-1, -1, String::new()) };
    let mut it = DlItem::new();
    it.meta_id = ctx.meta_id.clone();
    it.type_ = type_;
    it.video_id = if ctx.video_id.is_empty() { ctx.meta_id.clone() } else { ctx.video_id.clone() };
    it.name = ctx.name.clone();
    it.label = ctx.label.clone().unwrap_or_default();
    it.season = season;
    it.episode = episode;
    it.title = title;
    it.poster = ctx.poster.clone();
    it.background = ctx.background.clone();
    it.source = core.wl_source(&ctx.meta_id);
    it.kind = kind.into();
    it.url = url.unwrap_or_default();
    if kind == "http" {
        for (k, v) in &s.headers {
            it.headers.insert(k.clone(), Value::String(v.clone()));
        }
    }
    it.info_hash = s.info_hash.clone().unwrap_or_default();
    it.file_idx = s.file_idx.unwrap_or(-1);
    it.file_hint = s.filename.clone().unwrap_or_default();
    it.trackers = s.sources.iter().filter_map(|x| x.strip_prefix("tracker:")).map(|t| Value::String(t.to_string())).collect();
    it.stream_name = s.name.clone().unwrap_or_else(|| s.addon_name.clone()).replace('\n', " ");
    it.expected = s.video_size.unwrap_or(0) as i64;
    core.downloads.add(it)
}

/// Stanje preuzimanja za prikaz (_dl_status).
pub fn dl_status(i: &DlItem) -> String {
    use lumo_core::i18n::{is_sr, tr};
    let p = i.progress();
    let pct = if p >= 0.0 { format!("{} %", (p * 100.0) as i64) } else { String::new() };
    match i.state.as_str() {
        dl::DONE => {
            if !Path::new(&i.path).exists() {
                return tr("Unavailable (drive disconnected or folder deleted)", "Nije dostupno (disk nije povezan ili je folder obrisan)").into();
            }
            format!("{} · {}", tr("Downloaded", "Preuzeto"), dl::human_size(i.size.max(0) as u64))
        }
        dl::RUNNING => {
            if !i.phase.is_empty() {
                return if !pct.is_empty() && i.done > 0 { format!("{} · {pct}", i.phase) } else { i.phase.clone() };
            }
            let mut parts = vec![if pct.is_empty() { dl::human_size(i.done.max(0) as u64) } else { pct }];
            if i.size > 0 {
                parts.push(format!("{} {} {}", dl::human_size(i.done.max(0) as u64), tr("of", "od"), dl::human_size(i.size as u64)));
            }
            if i.speed > 0 {
                parts.push(format!("{}/s", dl::human_size(i.speed as u64)));
            }
            if i.kind == "torrent" {
                parts.push(if is_sr() { format!("peer-ova: {}", i.peers) } else { format!("peers: {}", i.peers) });
            }
            format!("{} {}", tr("Downloading", "Preuzimanje"), parts.join(" · "))
        }
        dl::QUEUED => {
            if i.done > 0 && !pct.is_empty() {
                format!("{} · {pct}", tr("Queued", "Na čekanju"))
            } else {
                tr("Queued", "Na čekanju").into()
            }
        }
        dl::PAUSED => {
            if pct.is_empty() {
                tr("Paused", "Pauzirano").into()
            } else {
                format!("{} · {pct}", tr("Paused", "Pauzirano"))
            }
        }
        _ => format!(
            "{}: {}",
            tr("Error", "Greška"),
            if i.error.is_empty() { tr("download failed", "preuzimanje nije uspelo") } else { &i.error }
        ),
    }
}

/// Oznaka na epizodi/filmu: preuzeto ili koliko je preuzeto (None = nema preuzimanja).
pub fn download_info(core: &Core, video_id: &str) -> Option<DlItem> {
    let i = core.downloads.by_video(video_id)?;
    if i.state == dl::DONE && !Path::new(&i.path).exists() {
        return None;
    }
    Some(i)
}
