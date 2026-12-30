//! Detalji (DetailPage.qml): film -> izvori odmah (paralelno sa meta podacima); serija -> sezone
//! i epizode, nastavak tamo gde je stalo. Moja lista, odgledano, preuzeto.

use crate::app::{app, spawn, App, KeyIn, K};
use crate::ui::dialogs::{self, Action};
use crate::ui::playback::{self, Ctx};
use crate::ui::streams::{self, Action2, Owner, StreamsList};
use crate::ui::{format_date, season_label, PItem};
use crate::{DetailState, Episode, MainWindow, Page};
use lumo_core::addon::{Meta, Video};
use lumo_core::downloads as dl;
use lumo_core::library::is_finished;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

static TOKENS: AtomicU64 = AtomicU64::new(1);

pub struct Detail {
    pub meta_type: String,
    pub meta_id: String,
    meta_name: String,
    poster: String,
    background: String,
    pub source: String,
    focus_video_id: String,
    pub meta: Option<Arc<Meta>>,
    status: String,
    episodic: bool,
    streams_started: bool,
    desc_expanded: bool,
    movie_video_id: String,
    pub streams: StreamsList,
    seasons: Vec<(i64, Vec<String>)>,
    season: i64,
    episodes: Vec<Video>,
    ep_model: Rc<VecModel<Episode>>,
    seasons_model: Rc<VecModel<SharedString>>,
    ep_current: i32,
    season_focus: i32,
    /// 0 nazad, 1 dugmad, 2 desno
    zone: i32,
    button: i32,
    /// desno kod epizoda: 0 sezone, 1 lista
    ep_zone: i32,
    center_seq: i32,
    token: u64,
    /// Aktivna pretraga za dugme „Pusti“ (automatski izbor najboljeg izvora).
    play_best_job: u64,
    play_best_busy: bool,
    play_best_wait_streams: bool,
}

impl Default for Detail {
    fn default() -> Self {
        Detail {
            meta_type: "movie".into(),
            meta_id: String::new(),
            meta_name: String::new(),
            poster: String::new(),
            background: String::new(),
            source: String::new(),
            focus_video_id: String::new(),
            meta: None,
            status: String::new(),
            episodic: false,
            streams_started: false,
            desc_expanded: false,
            movie_video_id: String::new(),
            streams: StreamsList::new(Owner::Detail),
            seasons: vec![],
            season: -99999,
            episodes: vec![],
            ep_model: Rc::new(VecModel::default()),
            seasons_model: Rc::new(VecModel::default()),
            ep_current: 0,
            season_focus: 0,
            zone: 1,
            button: 0,
            ep_zone: 1,
            center_seq: 0,
            token: 0,
            play_best_job: 0,
            play_best_busy: false,
            play_best_wait_streams: false,
        }
    }
}

impl Detail {
    fn name(&self) -> String {
        match &self.meta {
            Some(m) if !m.name.is_empty() => m.name.clone(),
            _ => {
                if self.meta_name.is_empty() {
                    self.meta_id.clone()
                } else {
                    self.meta_name.clone()
                }
            }
        }
    }

    pub fn ctx_for(&self, video_id: &str, label: Option<String>) -> Ctx {
        let m = self.meta.as_ref();
        Ctx {
            type_: self.meta_type.clone(),
            meta_id: self.meta_id.clone(),
            video_id: video_id.to_string(),
            name: self.name(),
            poster: m.and_then(|m| m.poster.clone()).filter(|p| !p.is_empty()).unwrap_or_else(|| self.poster.clone()),
            background: m.and_then(|m| m.background.clone()).filter(|p| !p.is_empty()).unwrap_or_else(|| self.background.clone()),
            label,
        }
    }

    fn button_count(&self, a: &App) -> i32 {
        if local_shown(a, self) {
            4
        } else {
            3
        }
    }

    fn video_by_id(&self, id: &str) -> Option<Video> {
        self.meta.as_ref()?.videos.iter().find(|v| v.id == id).cloned()
    }
}

fn local_shown(a: &App, d: &Detail) -> bool {
    !d.episodic && !d.movie_video_id.is_empty() && a.core.downloads.local_path(&d.movie_video_id).is_some()
}

// --- prikaz --------------------------------------------------------------------------------------

fn meta_line(a: &App, d: &Detail) -> String {
    let Some(m) = &d.meta else { return String::new() };
    let mut parts: Vec<String> = vec![];
    for p in [&m.release_info, &m.runtime] {
        if let Some(p) = p.as_ref().filter(|p| !p.is_empty()) {
            parts.push(p.clone());
        }
    }
    if let Some(r) = m.imdb_rating.as_ref().filter(|r| !r.is_empty()) {
        parts.push(format!("★ {r}"));
    }
    if d.meta_type == "movie" {
        let vid = m.default_video_id.clone().unwrap_or_else(|| d.meta_id.clone());
        if let Some(p) = a.core.library.progress(&vid) {
            if is_finished(p[0], p[1]) {
                parts.push(lumo_core::i18n::tr("✓ Watched", "✓ Odgledano").into());
            } else if p[0] > 30_000 {
                parts.push(format!("{} {}", lumo_core::i18n::tr("Resume from", "Nastavi od"), crate::ui::format_time(p[0])));
            }
        }
    }
    parts.join("   ·   ")
}

pub fn episode_mark(a: &App, video_id: &str, playing_id: &str) -> String {
    if video_id == playing_id {
        return lumo_core::i18n::tr("▶ now", "▶ sada").into();
    }
    let Some(p) = a.core.library.progress(video_id) else { return String::new() };
    if p[1] <= 0 {
        return String::new();
    }
    if is_finished(p[0], p[1]) {
        return "✓".into();
    }
    format!("{}%", (p[0] * 100 / p[1]).clamp(1, 99))
}

/// Oznaka preuzimanja na epizodi: (stanje, tekst).
pub fn episode_dl(a: &App, video_id: &str) -> (String, String) {
    let Some(i) = playback::download_info(&a.core, video_id) else { return (String::new(), String::new()) };
    let p = i.progress();
    let text = match i.state.as_str() {
        dl::DONE => lumo_core::i18n::tr("Downloaded", "Preuzeto").to_string(),
        dl::FAILED => "!".into(),
        dl::PAUSED => lumo_core::i18n::tr("paused", "pauza").into(),
        _ => {
            if p >= 0.0 {
                format!("{}%", (p * 100.0) as i64)
            } else {
                "…".into()
            }
        }
    };
    (i.state.clone(), text)
}

pub fn episode_item(a: &App, v: &Video, playing_id: &str) -> Episode {
    let (dl_state, dl_text) = episode_dl(a, &v.id);
    Episode {
        id: v.id.as_str().into(),
        num: v.episode.filter(|e| *e >= 0).map(|e| e.to_string()).unwrap_or_default().into(),
        title: v.title.as_str().into(),
        date: format_date(v.released.as_deref()).into(),
        overview: v.overview.clone().unwrap_or_default().into(),
        mark: episode_mark(a, &v.id, playing_id).into(),
        playing: v.id == playing_id,
        dl_state: dl_state.into(),
        dl_text: dl_text.into(),
    }
}

fn push(a: &App) {
    let ui = a.ui();
    let g = ui.global::<DetailState>();
    let d = a.detail.borrow();
    g.set_name(d.name().into());
    let bg = if d.background.is_empty() { d.poster.clone() } else { d.background.clone() };
    g.set_background(bg.into());
    g.set_meta_line(meta_line(a, &d).into());
    g.set_genres(
        d.meta
            .as_ref()
            .map(|m| m.genres.iter().take(4).map(|x| lumo_core::genres::genre_label(x)).collect::<Vec<_>>().join(" · "))
            .unwrap_or_default()
            .into(),
    );
    g.set_description(d.meta.as_ref().and_then(|m| m.description.clone()).unwrap_or_default().into());
    g.set_desc_expanded(d.desc_expanded);
    g.set_status(d.status.as_str().into());
    g.set_episodic(d.episodic);
    g.set_wl_text(
        if a.core.watchlist.contains(&d.meta_id) {
            lumo_core::i18n::tr("✓ In My list", "✓ Na mojoj listi")
        } else {
            lumo_core::i18n::tr("+ My list", "+ Moja lista")
        }
        .into(),
    );
    g.set_watched_text(
        if a.core.is_title_done(&d.meta_id, &d.meta_type) {
            lumo_core::i18n::tr("✓ Watched", "✓ Odgledano")
        } else {
            lumo_core::i18n::tr("Mark watched", "Označi odgledano")
        }
        .into(),
    );
    let play_label: String = if d.play_best_busy || d.play_best_wait_streams {
        lumo_core::i18n::tr("Finding best stream…", "Tražim najbolji izvor…").into()
    } else if d.episodic {
        let ep = d.episodes.get(d.ep_current.max(0) as usize);
        match ep {
            Some(v) => {
                let resuming = a.core.library.progress(&v.id).is_some_and(|p| p[0] > 30_000 && !is_finished(p[0], p[1]));
                let verb = if resuming { lumo_core::i18n::tr("Resume", "Nastavi") } else { lumo_core::i18n::tr("Play", "Pusti") };
                match (v.season, v.episode) {
                    (Some(s), Some(e)) => format!("{verb} S{s} E{e}"),
                    (_, Some(e)) => format!("{verb} E{e}"),
                    _ => verb.into(),
                }
            }
            None => lumo_core::i18n::tr("Play", "Pusti").into(),
        }
    } else {
        let vid = if !d.movie_video_id.is_empty() { d.movie_video_id.as_str() } else { d.meta_id.as_str() };
        let resuming = a.core.library.progress(vid).is_some_and(|p| p[0] > 30_000 && !is_finished(p[0], p[1]));
        if resuming {
            lumo_core::i18n::tr("Resume", "Nastavi").into()
        } else {
            lumo_core::i18n::tr("Play", "Pusti").into()
        }
    };
    g.set_play_text(play_label.into());
    g.set_play_busy(d.play_best_busy || d.play_best_wait_streams);
    g.set_local_shown(local_shown(a, &d));
    g.set_zone(d.zone);
    g.set_button(d.button);
    if d.episodic {
        g.set_right_zone(d.ep_zone);
    } else {
        g.set_right_zone(d.streams.zone);
    }
    g.set_streams_status(d.streams.status.as_str().into());
    g.set_quality_selected(d.streams.chip_selected());
    g.set_chip_focus(d.streams.chip_focus);
    g.set_stream_current(d.streams.current);
    g.set_season_index(d.seasons.iter().position(|(s, _)| *s == d.season).map(|p| p as i32).unwrap_or(0));
    g.set_season_focus(d.season_focus);
    g.set_episode_current(d.ep_current);
    g.set_center_seq(d.center_seq);
}

/// Oznake epizoda (✓, %, preuzeto) posle promene biblioteke ili preuzimanja.
fn refresh_marks(a: &App) {
    let d = a.detail.borrow();
    for (k, v) in d.episodes.iter().enumerate() {
        let e = episode_item(a, v, "");
        if d.ep_model.row_data(k).as_ref() != Some(&e) {
            d.ep_model.set_row_data(k, e);
        }
    }
}

// --- otvaranje -----------------------------------------------------------------------------------

/// Otvara detalje naslova; `focus_video_id` otvara seriju na toj epizodi (kalendar, preuzimanja).
pub fn open(a: &App, m: &PItem, source: &str, focus_video_id: &str) {
    if a.in_stack(Page::Detail) {
        closed(a);
    }
    let token = TOKENS.fetch_add(1, Ordering::SeqCst);
    {
        let mut d = a.detail.borrow_mut();
        let (ep, se) = (d.ep_model.clone(), d.seasons_model.clone());
        let old_streams = std::mem::replace(&mut d.streams, StreamsList::new(Owner::Detail));
        *d = Detail::default();
        d.streams = old_streams;
        d.streams.cancel();
        d.ep_model = ep;
        d.seasons_model = se;
        d.ep_model.set_vec(vec![]);
        d.seasons_model.set_vec(vec![]);
        d.meta_type = if m.type_.is_empty() { "movie".into() } else { m.type_.clone() };
        d.meta_id = m.id.clone();
        d.meta_name = m.name.clone();
        d.poster = m.poster.clone();
        d.background = m.background.clone();
        d.source = source.to_string();
        d.focus_video_id = focus_video_id.to_string();
        d.status = lumo_core::i18n::tr("Loading…", "Učitavanje…").into();
        d.token = token;
    }
    // prazna lista izvora dok se ne pokrenu
    {
        let mut d = a.detail.borrow_mut();
        d.streams.ctx = Ctx::default();
        d.streams.status = String::new();
    }
    reset_streams_view(a);
    a.push(Page::Detail);
    let (mt, id, src) = {
        let d = a.detail.borrow();
        (d.meta_type.clone(), d.meta_id.clone(), d.source.clone())
    };
    // Filmovi: izvori se traže odmah, paralelno sa meta podacima (brže do "Pusti").
    if mt == "movie" {
        start_streams(a, &id);
    }
    if let Some(cached) = a.core.cache_get(&format!("{mt}:{id}")) {
        bind_meta(a, cached);
    } else {
        let core = a.core.clone();
        spawn(
            lumo_core::pool::net(),
            move || core.meta_fetch(&mt, &id, if src.is_empty() { None } else { Some(&src) }),
            move |m| {
                let a = app();
                if a.detail.borrow().token != token {
                    return;
                }
                match m {
                    Some(m) => bind_meta(&a, m),
                    None => {
                        a.detail.borrow_mut().status = lumo_core::i18n::tr("Details unavailable.", "Detalji nisu dostupni.").into();
                        // Serija bez liste epizoda nema ID epizode za izvore; filmovi/TV mogu dalje.
                        let (started, t, id) = {
                            let d = a.detail.borrow();
                            (d.streams_started, d.meta_type.clone(), d.meta_id.clone())
                        };
                        if !started && t != "series" {
                            start_streams(&a, &id);
                        }
                        push(&a);
                    }
                }
            },
        );
    }
    push(a);
}

fn reset_streams_view(a: &App) {
    let ui = a.ui();
    let g = ui.global::<DetailState>();
    let d = a.detail.borrow();
    g.set_streams(d.streams.items_rc());
    g.set_quality_chips(d.streams.chips_rc());
    g.set_episodes(ModelRc::from(d.ep_model.clone()));
    g.set_seasons(ModelRc::from(d.seasons_model.clone()));
}

fn start_streams(a: &App, video_id: &str) {
    {
        let mut d = a.detail.borrow_mut();
        d.streams_started = true;
        d.movie_video_id = video_id.to_string();
        d.episodic = false;
        let ctx = d.ctx_for(video_id, None);
        d.streams.ctx = ctx;
        d.streams.load(None);
    }
    push(a);
}

fn bind_meta(a: &App, m: Arc<Meta>) {
    let episodic;
    {
        let mut d = a.detail.borrow_mut();
        d.meta_name = m.name.clone();
        if let Some(p) = m.poster.as_ref().filter(|p| !p.is_empty()) {
            d.poster = p.clone();
        }
        if d.background.is_empty() {
            if let Some(b) = m.background.as_ref().filter(|p| !p.is_empty()) {
                d.background = b.clone();
            }
        }
        d.status = String::new();
        d.meta = Some(m.clone());
        if d.meta_type != "movie" {
            a.core.library.refresh_done(&m, true);
        }
        let n = m.videos.len();
        episodic = d.meta_type != "movie" && (n > 1 || (d.meta_type == "series" && n > 0));
    }
    if episodic {
        setup_episodes(a, &m);
    } else {
        let vid = m.default_video_id.clone().unwrap_or_else(|| if m.videos.len() == 1 { m.videos[0].id.clone() } else { m.id.clone() });
        let (started, cur) = {
            let d = a.detail.borrow();
            (d.streams_started, d.streams.ctx.video_id.clone())
        };
        if !started || cur != vid {
            start_streams(a, &vid);
        } else {
            let mut d = a.detail.borrow_mut();
            let ctx = d.ctx_for(&vid, None);
            d.streams.ctx = ctx;
        }
    }
    push(a);
}

fn setup_episodes(a: &App, m: &Arc<Meta>) {
    let (target, start_season) = {
        let mut d = a.detail.borrow_mut();
        d.episodic = true;
        // sezone redom kao u ordered_videos
        let mut seasons: Vec<(i64, Vec<String>)> = vec![];
        for v in m.ordered_videos() {
            let s = v.season.unwrap_or(-1);
            match seasons.iter_mut().find(|(x, _)| *x == s) {
                Some((_, ids)) => ids.push(v.id.clone()),
                None => seasons.push((s, vec![v.id.clone()])),
            }
        }
        d.seasons_model.set_vec(seasons.iter().map(|(s, _)| SharedString::from(season_label(*s))).collect::<Vec<_>>());
        d.seasons = seasons;
        // Nastavi tamo gde je stalo: poslednja epizoda ili sledeća ako je završena.
        let mut target = if d.focus_video_id.is_empty() { None } else { d.video_by_id(&d.focus_video_id) };
        if target.is_none() {
            if let Some(last) = a.core.library.last_for(&d.meta_id) {
                if let Some(v) = d.video_by_id(&last.video_id) {
                    target = Some(v);
                    if last.finished() {
                        if let Some(n) = m.next_after(&last.video_id) {
                            target = Some(n.clone());
                        }
                    }
                }
            }
        }
        let start = match &target {
            Some(t) => t.season.unwrap_or(-1),
            None => d.seasons.iter().find(|(s, _)| *s >= 1).or(d.seasons.first()).map(|(s, _)| *s).unwrap_or(-1),
        };
        d.season = -99999;
        d.focus_video_id.clear();
        (target, start)
    };
    show_season(a, start_season, target.map(|t| t.id));
}

/// Prikazuje sezonu; fokus na datu epizodu (ili prvu).
fn show_season(a: &App, s: i64, focus_video_id: Option<String>) {
    {
        let mut d = a.detail.borrow_mut();
        if s != d.season {
            d.season = s;
            let ids: Vec<String> = d.seasons.iter().find(|(x, _)| *x == s).map(|(_, ids)| ids.clone()).unwrap_or_default();
            let eps: Vec<Video> = ids.iter().filter_map(|id| d.video_by_id(id)).collect();
            let items: Vec<Episode> = eps.iter().map(|v| episode_item(a, v, "")).collect();
            d.ep_model.set_vec(items);
            d.episodes = eps;
        }
        d.ep_current = 0;
        if let Some(f) = focus_video_id {
            if let Some(j) = d.episodes.iter().position(|v| v.id == f) {
                d.ep_current = j as i32;
            }
        }
        d.season_focus = d.seasons.iter().position(|(x, _)| *x == s).map(|p| p as i32).unwrap_or(0);
        d.center_seq += 1;
    }
    push(a);
}

pub fn closed(a: &App) {
    {
        let mut d = a.detail.borrow_mut();
        d.streams.clear();
        d.token = 0;
        d.play_best_job += 1;
        d.play_best_busy = false;
        d.play_best_wait_streams = false;
        d.meta = None;
        d.episodes.clear();
        d.seasons.clear();
        d.ep_model.set_vec(vec![]);
        d.seasons_model.set_vec(vec![]);
        d.poster.clear();
        d.background.clear();
        d.meta_name.clear();
        d.status.clear();
    }
    if let Some(ui) = a.ui.upgrade() {
        let g = ui.global::<DetailState>();
        g.set_background("".into());
        g.set_description("".into());
        g.set_name("".into());
        g.set_meta_line("".into());
        g.set_genres("".into());
        g.set_status("".into());
    }
}

/// Povratak na detalje (iz izvora / plejera): oznake i ✓ se osvežavaju.
pub fn activated(a: &App) {
    let m = {
        let d = a.detail.borrow();
        if d.meta_type != "movie" {
            d.meta.clone()
        } else {
            None
        }
    };
    if let Some(m) = m {
        a.core.library.refresh_done(&m, true);
    }
    refresh_marks(a);
    push(a);
}

pub fn rev_changed(a: &App) {
    if !a.in_stack(Page::Detail) {
        return;
    }
    refresh_marks(a);
    push(a);
}

pub fn dl_changed(a: &App) {
    if !a.in_stack(Page::Detail) {
        return;
    }
    refresh_marks(a);
    // dugme "Pusti preuzeto" se može pojaviti/nestati: fokus ostaje na postojećem dugmetu
    {
        let mut d = a.detail.borrow_mut();
        let n = d.button_count(a);
        if d.zone == 1 && d.button >= n {
            d.button = n - 1;
        }
    }
    push(a);
}

/// Novi izvori (ili stanje pretrage): prvi izvori dobijaju fokus (ili odmah pušta ako čeka Play best).
pub fn streams_changed(a: &App, first: bool) {
    let auto_pick = {
        let mut d = a.detail.borrow_mut();
        if first && !d.episodic && !(d.zone == 2 && d.streams.zone == 1) {
            d.zone = 2;
            d.streams.zone = 1;
        }
        if d.play_best_wait_streams && d.streams.count() > 0 {
            d.play_best_wait_streams = false;
            d.streams.best_entry(a).map(|e| (d.streams.ctx.clone(), e))
        } else {
            None
        }
    };
    if let Some((ctx, e)) = auto_pick {
        push(a);
        streams::play(a, &ctx, &e, false);
        return;
    }
    push(a);
}

/// Jedan klik na „Pusti“: automatski bira najbolji izvor (preuzeto sa diska > direktan HTTP/Debrid >
/// najzdraviji 1080p/4K torrent) bez ručnog biranja sa liste.
fn play_best(a: &App) {
    let (episodic, movie_vid, ep_opt, existing_movie_best) = {
        let mut d = a.detail.borrow_mut();
        if d.play_best_busy {
            return;
        }
        let ep = if d.episodic { d.episodes.get(d.ep_current.max(0) as usize).cloned() } else { None };
        let best = if !d.episodic { d.streams.best_entry(a).map(|e| (d.streams.ctx.clone(), e)) } else { None };
        if !d.episodic && best.is_none() && a.core.downloads.local_path(&d.movie_video_id).is_none() {
            d.play_best_wait_streams = true;
        }
        (d.episodic, d.movie_video_id.clone(), ep, best)
    };

    if !episodic {
        if !movie_vid.is_empty() && a.core.downloads.local_path(&movie_vid).is_some() {
            a.detail.borrow_mut().play_best_wait_streams = false;
            play_local(a, &movie_vid, None);
            return;
        }
        if let Some((ctx, e)) = existing_movie_best {
            streams::play(a, &ctx, &e, false);
            return;
        }
        push(a);
        a.toast(lumo_core::i18n::tr("Waiting for best stream…", "Tražim najbolji izvor…"));
        return;
    }

    let Some(ep) = ep_opt else {
        a.toast(lumo_core::i18n::tr("No episodes available yet.", "Epizode još nisu učitane."));
        return;
    };
    if a.core.downloads.local_path(&ep.id).is_some() {
        play_local(a, &ep.id, Some(ep.label()));
        return;
    }

    let (ctx, job, token, pref_res) = {
        let mut d = a.detail.borrow_mut();
        d.play_best_job += 1;
        d.play_best_busy = true;
        let pref = a.stream_quality.borrow().clone();
        (d.ctx_for(&ep.id, Some(ep.label())), d.play_best_job, d.token, pref)
    };
    push(a);

    let core = a.core.clone();
    let (t, vid) = (ctx.type_.clone(), ctx.video_id.clone());
    spawn(
        lumo_core::pool::bg(),
        move || {
            let addons = lumo_core::addon::api::stream_addons(&core.store, &t, &vid);
            if addons.is_empty() {
                return None;
            }
            let total = addons.len();
            let rx = lumo_core::addon::api::streams(addons, &t, &vid);
            let hidden = core.prefs.hidden_qualities();
            let low = lumo_core::prefs::is_low_ram_android();
            let pref = if pref_res.is_empty() { None } else { Some(pref_res.as_str()) };
            let mut all: Vec<lumo_core::addon::Stream> = vec![];
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
            let mut got = 0usize;
            while got < total {
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                if rem.is_zero() {
                    break;
                }
                match rx.recv_timeout(rem) {
                    Ok(b) => {
                        got += 1;
                        all.extend(b.streams);
                        // Kad imamo bar jedan direktan HTTP/Debrid ili dobar izvor posle 2 s, kreći odmah!
                        if all.iter().any(|s| s.url.is_some() && !s.is_torrent() && lumo_core::quality::allowed(s, &hidden)) {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            lumo_core::quality::pick_best_stream(&all, &hidden, pref, low).cloned()
        },
        move |picked| {
            let a = app();
            let valid = {
                let mut d = a.detail.borrow_mut();
                if d.token != token || d.play_best_job != job {
                    return;
                }
                d.play_best_busy = false;
                true
            };
            push(&a);
            if !valid {
                return;
            }
            match picked {
                Some(s) => {
                    let act = playback::play_action(&a.core, &ctx, &s, false);
                    playback::run_action(&a, &ctx, act);
                }
                None => {
                    a.toast(lumo_core::i18n::tr("No matching stream found — opening list.", "Nije pronađen izvor — otvaram listu."));
                    streams::open(&a, ctx);
                }
            }
        },
    );
}

// --- akcije --------------------------------------------------------------------------------------

fn toggle_watchlist(a: &App) {
    let (id, t, name, poster, bg, src) = {
        let d = a.detail.borrow();
        let bg = d.meta.as_ref().and_then(|m| m.background.clone()).filter(|b| !b.is_empty()).unwrap_or_else(|| d.background.clone());
        (d.meta_id.clone(), d.meta_type.clone(), d.name(), d.poster.clone(), bg, d.source.clone())
    };
    if a.core.watchlist.contains(&id) {
        a.core.watchlist.remove(&id, true);
    } else {
        let it = PItem { id, type_: t, name, poster, background: bg, ..Default::default() };
        crate::ui::menus::wl_add(&it, &src);
    }
    push(a);
}

/// Cela serija (sve izašle epizode) ili film kao (ne)odgledan.
fn toggle_watched(a: &App) {
    let (it, src) = {
        let d = a.detail.borrow();
        (PItem { id: d.meta_id.clone(), type_: d.meta_type.clone(), name: d.name(), poster: d.poster.clone(), ..Default::default() }, d.source.clone())
    };
    let done = a.core.is_title_done(&it.id, &it.type_);
    if done && it.type_ != "movie" {
        use lumo_core::i18n::tr;
        dialogs::confirm(tr("Unwatched", "Neodgledano"), tr("Remove ✓ from all episodes of this series?", "Skinuti ✓ sa svih epizoda serije?"), tr("Remove", "Skini"), move || {
            crate::ui::menus::set_watched(&it, &src, false, Some(|| push(&app())))
        });
    } else {
        crate::ui::menus::set_watched(&it, &src, !done, Some(|| push(&app())));
    }
}

fn play_local(a: &App, video_id: &str, label: Option<String>) {
    let ctx = a.detail.borrow().ctx_for(video_id, label);
    playback::play_local(a, &ctx);
}

fn open_streams(a: &App, v: &Video) {
    let ctx = a.detail.borrow().ctx_for(&v.id, Some(v.label()));
    streams::open(a, ctx);
}

/// Preuzeta epizoda se pušta odmah sa diska; ostale idu na listu izvora.
fn open_episode(a: &App, i: usize) {
    let Some(v) = a.detail.borrow().episodes.get(i).cloned() else { return };
    if a.core.downloads.local_path(&v.id).is_some() {
        play_local(a, &v.id, Some(v.label()));
    } else {
        open_streams(a, &v);
    }
}

fn episode_menu(a: &App, i: usize) {
    use lumo_core::i18n::tr;
    let Some(v) = a.detail.borrow().episodes.get(i).cloned() else { return };
    let label = v.label();
    let watched = a.core.library.progress(&v.id).is_some_and(|p| is_finished(p[0], p[1]));
    let info = playback::download_info(&a.core, &v.id);
    let mut opts: Vec<(String, Action)> = vec![];
    if info.as_ref().is_some_and(|d| d.state == dl::DONE) {
        let (id, l) = (v.id.clone(), label.clone());
        opts.push((tr("Play downloaded", "Pusti preuzeto").into(), Box::new(move || play_local(&app(), &id, Some(l)))));
    }
    {
        let v2 = v.clone();
        opts.push((tr("Streams / Play", "Izvori / pusti").into(), Box::new(move || open_streams(&app(), &v2))));
    }
    {
        let (id, l) = (v.id.clone(), label.clone());
        opts.push((
            if watched { tr("Mark as unwatched", "Označi kao neodgledano") } else { tr("Mark as watched", "Označi kao odgledano") }.into(),
            Box::new(move || {
                let a = app();
                let m = a.detail.borrow().meta.clone();
                if let Some(m) = m {
                    let t = a.detail.borrow().meta_type.clone();
                    a.core.library.set_watched(&m.id, &t, &m.name, m.poster.clone(), &id, Some(l.clone()), !watched);
                    a.core.library.refresh_done(&m, true);
                    refresh_marks(&a);
                    push(&a);
                }
            }),
        ));
    }
    if let Some(d) = info {
        let id = d.id.clone();
        if d.state == dl::RUNNING || d.state == dl::QUEUED {
            let id = id.clone();
            opts.push((tr("Pause download", "Pauziraj preuzimanje").into(), Box::new(move || app().core.downloads.pause(&id))));
        } else if d.state == dl::PAUSED || d.state == dl::FAILED {
            let id = id.clone();
            opts.push((tr("Resume download", "Nastavi preuzimanje").into(), Box::new(move || app().core.downloads.resume(&id))));
        }
        let done = d.state == dl::DONE;
        let l = label.clone();
        opts.push((
            if done { tr("Delete download", "Obriši preuzeto") } else { tr("Cancel download", "Otkaži preuzimanje") }.into(),
            Box::new(move || {
                let msg = if lumo_core::i18n::is_sr() {
                    if done { format!("Obrisati preuzet fajl epizode „{l}“?") } else { format!("Otkazati preuzimanje epizode „{l}“?") }
                } else if done {
                    format!("Delete downloaded file for episode \"{l}\"?")
                } else {
                    format!("Cancel download for episode \"{l}\"?")
                };
                dialogs::confirm(
                    tr("Download", "Preuzimanje"),
                    &msg,
                    if done { tr("Delete", "Obriši") } else { tr("Cancel", "Otkaži") },
                    move || app().core.downloads.remove(&id, true),
                );
            }),
        ));
    }
    dialogs::menu(&label, opts);
}

// --- tasteri i miš ---------------------------------------------------------------------------------

/// Fokus na desnu stranu (lista epizoda ili izvora).
fn focus_right(d: &mut Detail) -> bool {
    if d.episodic {
        if d.episodes.is_empty() {
            return false;
        }
        d.zone = 2;
        d.ep_zone = 1;
        return true;
    }
    if d.streams.count() == 0 {
        return false;
    }
    d.zone = 2;
    d.streams.zone = 1;
    if d.streams.current < 0 {
        d.streams.current = 0;
    }
    true
}

fn click_button(a: &App, b: i32) {
    match b {
        0 => play_best(a),
        1 => toggle_watchlist(a),
        2 => toggle_watched(a),
        3 => {
            let vid = a.detail.borrow().movie_video_id.clone();
            play_local(a, &vid, None);
        }
        _ => {}
    }
}

pub fn key(a: &App, k: KeyIn) -> bool {
    let zone = a.detail.borrow().zone;
    match zone {
        0 => {
            let mut d = a.detail.borrow_mut();
            match k.k {
                K::Down => {
                    d.zone = 1;
                    d.button = 0;
                }
                K::Right => {
                    focus_right(&mut d);
                }
                K::Ok | K::Space => {
                    drop(d);
                    a.back();
                    return true;
                }
                K::Up | K::Left => {}
                _ => return false,
            }
        }
        1 => {
            let n = a.detail.borrow().button_count(a);
            let mut d = a.detail.borrow_mut();
            match k.k {
                K::Left => d.button = (d.button - 1).max(0),
                K::Right => {
                    if d.button == 0 {
                        if !focus_right(&mut d) && n > 1 {
                            d.button = 1;
                        }
                    } else if d.button + 1 < n {
                        d.button += 1;
                    } else if !focus_right(&mut d) {
                        // desno još nema ništa
                    }
                }
                K::Up => {
                    if d.button == 0 {
                        d.zone = 0;
                    } else {
                        d.button = 0;
                    }
                }
                K::Down => {
                    if d.button == 0 && n > 1 {
                        d.button = 1;
                    }
                }
                K::Ok | K::Space => {
                    let b = d.button;
                    drop(d);
                    click_button(a, b);
                    push(a);
                    return true;
                }
                _ => return false,
            }
        }
        _ => {
            let episodic = a.detail.borrow().episodic;
            if episodic {
                return key_episodes(a, k);
            }
            let r = a.detail.borrow_mut().streams.key(&k);
            match r {
                None => return false,
                Some(Action2::Handled) | Some(Action2::UpOut) => {}
                Some(Action2::LeftOut) => {
                    let mut d = a.detail.borrow_mut();
                    d.zone = 1;
                    d.button = 1;
                }
                Some(Action2::Play(i)) => {
                    let (ctx, e) = {
                        let d = a.detail.borrow();
                        (d.streams.ctx.clone(), d.streams.entry(i))
                    };
                    if let Some(e) = e {
                        streams::play(a, &ctx, &e, false);
                    }
                    return true;
                }
                Some(Action2::Menu(i)) => {
                    let (ctx, e) = {
                        let d = a.detail.borrow();
                        (d.streams.ctx.clone(), d.streams.entry(i))
                    };
                    if let Some(e) = e {
                        streams::options(&ctx, &e);
                    }
                    return true;
                }
            }
        }
    }
    push(a);
    true
}

fn key_episodes(a: &App, k: KeyIn) -> bool {
    let ep_zone = a.detail.borrow().ep_zone;
    if ep_zone == 0 {
        let (n, f) = {
            let d = a.detail.borrow();
            (d.seasons.len() as i32, d.season_focus)
        };
        match k.k {
            K::Left | K::Right => {
                let nf = if k.k == K::Left { f - 1 } else { f + 1 };
                if nf < 0 {
                    let mut d = a.detail.borrow_mut();
                    d.zone = 1;
                    d.button = 1;
                } else if nf < n {
                    // promena sezone već na fokus (kao na Androidu)
                    let s = a.detail.borrow().seasons[nf as usize].0;
                    a.detail.borrow_mut().season_focus = nf;
                    show_season(a, s, None);
                }
            }
            K::Down => {
                let mut d = a.detail.borrow_mut();
                if !d.episodes.is_empty() {
                    d.ep_zone = 1;
                }
            }
            K::Ok | K::Space => {
                let s = a.detail.borrow().seasons.get(f as usize).map(|x| x.0);
                if let Some(s) = s {
                    show_season(a, s, None);
                }
            }
            K::Up => {}
            _ => return false,
        }
        push(a);
        return true;
    }
    let (n, cur, has_chips) = {
        let d = a.detail.borrow();
        (d.episodes.len() as i32, d.ep_current, d.seasons.len() > 1)
    };
    match k.k {
        K::Up => {
            let mut d = a.detail.borrow_mut();
            if cur <= 0 {
                if has_chips {
                    d.ep_zone = 0;
                    d.season_focus = d.seasons.iter().position(|(s, _)| *s == d.season).map(|p| p as i32).unwrap_or(0);
                }
            } else {
                d.ep_current -= 1;
            }
        }
        K::Down => {
            let mut d = a.detail.borrow_mut();
            if cur + 1 < n {
                d.ep_current += 1;
            }
        }
        K::PageDown => a.detail.borrow_mut().ep_current = (cur + 6).min(n - 1).max(0),
        K::PageUp => a.detail.borrow_mut().ep_current = (cur - 6).max(0),
        K::Left => {
            let mut d = a.detail.borrow_mut();
            d.zone = 1;
            d.button = 1;
        }
        K::Ok => {
            if cur >= 0 {
                open_episode(a, cur as usize);
            }
            return true;
        }
        K::Menu => {
            if cur >= 0 {
                episode_menu(a, cur as usize);
            }
            return true;
        }
        _ => return false,
    }
    push(a);
    true
}

pub fn bind(ui: &MainWindow) {
    let g = ui.global::<DetailState>();
    g.on_back(|| app().back());
    g.on_play_best(|| {
        let a = app();
        {
            let mut d = a.detail.borrow_mut();
            d.zone = 1;
            d.button = 0;
        }
        play_best(&a);
    });
    g.on_toggle_watchlist(|| {
        let a = app();
        {
            let mut d = a.detail.borrow_mut();
            d.zone = 1;
            d.button = 1;
        }
        toggle_watchlist(&a);
    });
    g.on_toggle_watched(|| {
        let a = app();
        {
            let mut d = a.detail.borrow_mut();
            d.zone = 1;
            d.button = 2;
        }
        toggle_watched(&a);
        push(&a);
    });
    g.on_play_local(|| {
        let a = app();
        let vid = a.detail.borrow().movie_video_id.clone();
        play_local(&a, &vid, None);
    });
    g.on_toggle_desc(|| {
        let a = app();
        {
            let mut d = a.detail.borrow_mut();
            d.desc_expanded = !d.desc_expanded;
        }
        push(&a);
    });
    g.on_stream_play(|i| {
        let a = app();
        let (ctx, e) = {
            let mut d = a.detail.borrow_mut();
            d.zone = 2;
            d.streams.zone = 1;
            d.streams.current = i;
            (d.streams.ctx.clone(), d.streams.entry(i as usize))
        };
        push(&a);
        if let Some(e) = e {
            streams::play(&a, &ctx, &e, false);
        }
    });
    g.on_stream_menu(|i| {
        let a = app();
        let (ctx, e) = {
            let mut d = a.detail.borrow_mut();
            d.streams.current = i;
            (d.streams.ctx.clone(), d.streams.entry(i as usize))
        };
        push(&a);
        if let Some(e) = e {
            streams::options(&ctx, &e);
        }
    });
    g.on_stream_download(|i| {
        let a = app();
        let (ctx, e) = {
            let d = a.detail.borrow();
            (d.streams.ctx.clone(), d.streams.entry(i as usize))
        };
        if let Some(e) = e {
            streams::download(&a, &ctx, &e);
        }
    });
    g.on_quality_pick(|i| {
        let a = app();
        a.detail.borrow_mut().streams.pick_chip(i);
        push(&a);
    });
    g.on_episode_pick(|i| {
        let a = app();
        {
            let mut d = a.detail.borrow_mut();
            d.ep_current = i;
        }
        push(&a);
        open_episode(&a, i as usize);
    });
    g.on_episode_menu(|i| {
        let a = app();
        a.detail.borrow_mut().ep_current = i;
        push(&a);
        episode_menu(&a, i as usize);
    });
    g.on_season_pick(|i| {
        let a = app();
        let s = a.detail.borrow().seasons.get(i as usize).map(|x| x.0);
        if let Some(s) = s {
            show_season(&a, s, None);
        }
    });
    let _ = Rc::new(());
}
