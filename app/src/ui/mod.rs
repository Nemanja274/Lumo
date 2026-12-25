//! Ekrani: zajednički pomoćnici (nazivi, formatiranje, posteri), slike, dijalozi i stranice.

pub mod addons;
pub mod calendar;
pub mod detail;
pub mod dialogs;
pub mod discover;
pub mod downloads;
pub mod home;
pub mod images;
pub mod library;
pub mod menus;
pub mod playback;
pub mod rows;
pub mod search;
pub mod settings;
pub mod streams;
pub mod update;

use crate::app::Core;
use crate::{Images, MainWindow, Poster};
use lumo_core::addon::models::CatalogDef;
use lumo_core::library::is_finished;
use slint::ComponentHandle;

// ------------------------------------------------------------------------------------------------
// Nazivi i formatiranje (backend.py)

pub fn type_label(t: &str) -> String {
    use lumo_core::i18n::tr;
    match t {
        "movie" => tr("Movies", "Filmovi").into(),
        "series" => tr("Series", "Serije").into(),
        "channel" => tr("Channels", "Kanali").into(),
        "tv" => "TV".into(),
        "anime" => "Anime".into(),
        _ => capitalize(t),
    }
}

pub fn capitalize(t: &str) -> String {
    let mut c = t.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

pub fn catalog_name(c: &CatalogDef) -> String {
    let raw = c.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| capitalize(&c.id));
    if !lumo_core::i18n::is_sr() {
        return raw;
    }
    match raw.to_lowercase().as_str() {
        "popular" => "Popularno".into(),
        "new" => "Novo".into(),
        "featured" => "Izdvojeno".into(),
        "top" => "Najbolje".into(),
        "trending" => "U trendu".into(),
        "latest" => "Najnovije".into(),
        "top rated" => "Najbolje ocenjeno".into(),
        _ => raw,
    }
}

pub fn row_title(c: &CatalogDef) -> String {
    format!("{} · {}", catalog_name(c), type_label(&c.type_))
}

pub fn type_order(t: &str) -> i32 {
    match t {
        "series" => 0,
        "movie" => 1,
        _ => 2,
    }
}

pub fn format_time(ms: i64) -> String {
    let total = (ms / 1000).max(0);
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn format_date(iso: Option<&str>) -> String {
    let Some(iso) = iso else { return String::new() };
    if iso.len() < 10 {
        return String::new();
    }
    let parts: Vec<&str> = iso[..10].split('-').collect();
    if parts.len() == 3 {
        format!("{}.{}.{}.", parts[2], parts[1], parts[0])
    } else {
        String::new()
    }
}

pub fn season_label(s: i64) -> String {
    use lumo_core::i18n::tr;
    match s {
        -1 => "Video".into(),
        0 => tr("Specials", "Specijali").into(),
        _ => format!("{} {s}", tr("Season", "Sezona")),
    }
}

// ------------------------------------------------------------------------------------------------
// Posteri

/// Stavka reda (preview_dict / continueItems / watchlistItems).
#[derive(Clone, Debug, Default)]
pub struct PItem {
    pub id: String,
    pub type_: String,
    pub name: String,
    pub poster: String,
    pub shape: String,
    pub background: String,
    pub progress: f64,
    pub source: String,
}

impl PItem {
    pub fn from_preview(m: &lumo_core::addon::MetaPreview) -> PItem {
        PItem {
            id: m.id.clone(),
            type_: m.type_.clone(),
            name: m.name.clone(),
            poster: m.poster.clone().unwrap_or_default(),
            shape: m.poster_shape.clone(),
            background: m.background.clone().unwrap_or_default(),
            progress: m.progress,
            source: String::new(),
        }
    }
}

/// Istorija gledanja na posteru: napredak filma, ✓ za odgledano, poslednja epizoda serije.
pub fn poster_deco(core: &Core, id: &str, type_: &str, progress: f64) -> (String, bool, f32) {
    let lib = &core.library;
    let mut fraction = progress;
    let mut badge: Option<String> = None;
    let short = |label: &str| label.split(" · ").next().unwrap_or("").replace(' ', "");
    if fraction < 0.0 {
        if type_ == "movie" {
            if let Some(p) = lib.progress(id) {
                if is_finished(p[0], p[1]) {
                    badge = Some("✓".into());
                } else if p[1] > 0 {
                    fraction = p[0] as f64 / p[1] as f64;
                }
            }
        } else if let Some(e) = lib.last_for(id) {
            badge = Some(match &e.label {
                Some(l) if !l.is_empty() => short(l),
                _ => "▶".into(),
            });
        }
    } else if let Some(e) = lib.last_for(id) {
        if e.type_ != "movie" {
            if let Some(l) = e.label.as_deref().filter(|l| !l.is_empty()) {
                badge = Some(short(l));
            }
        }
    }
    let done = lib.is_done(id) || badge.as_deref() == Some("✓");
    if done {
        badge = None;
        fraction = -1.0;
    }
    let f = if fraction >= 0.0 { fraction.clamp(0.03, 1.0) as f32 } else { -1.0 };
    (badge.unwrap_or_default(), done, f)
}

pub fn poster_of(core: &Core, it: &PItem) -> Poster {
    let (badge, done, fraction) = poster_deco(core, &it.id, &it.type_, it.progress);
    Poster {
        id: it.id.as_str().into(),
        r#type: it.type_.as_str().into(),
        name: it.name.as_str().into(),
        poster: it.poster.as_str().into(),
        shape: if it.shape.is_empty() { "poster".into() } else { it.shape.as_str().into() },
        badge: badge.into(),
        done,
        fraction,
    }
}

// ------------------------------------------------------------------------------------------------
// Slike

pub fn images_bind(ui: &MainWindow) {
    let g = ui.global::<Images>();
    g.on_get(|url, _v| images::images().borrow_mut().get(url.as_str()));
    let w = ui.as_weak();
    g.on_want(move |url, lw, lh| {
        let f = w.upgrade().map(|u| u.window().scale_factor()).unwrap_or(1.0);
        // Desktop: 1.25× supersampling čuva oštrinu i kad se poster uveća (1.1× fokus/hover)
        let boost = if cfg!(target_os = "android") { 1.0 } else { 1.25 };
        let pw = (lw * f * boost).round().max(1.0) as u32;
        let ph = (lh * f * boost).round().max(1.0) as u32;
        images::images().borrow_mut().want(url.as_str(), pw, ph);
    });
    let w = ui.as_weak();
    images::images().borrow_mut().on_version = Some(Box::new(move || {
        if let Some(u) = w.upgrade() {
            let g = u.global::<Images>();
            g.set_version(g.get_version().wrapping_add(1));
        }
    }));
}
