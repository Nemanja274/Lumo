//! Stranica plejera (PlayerPage.qml): prikaz stanja, tasteri, miš, kontrole (sakrivanje posle 2 s,
//! kursor se sklanja zajedno sa njima), lista epizoda, ceo ekran.

use super::controller::{with_player, Focus, Player};
use crate::app::{app, App, KeyIn, K};
use crate::ui::detail::episode_item;
use crate::ui::playback::Ctx;
use crate::ui::{format_time, season_label};
use crate::{Episode, MainWindow, Page, PlayerState, Span as SSpan, SubLine};
use lumo_core::addon::{Meta, Stream, Video};
use lumo_core::prefs::SUB_SIZES;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// Lista epizoda u plejeru (EpisodesBrowser u panelu desno).
pub struct EpPanel {
    seasons: Vec<(i64, Vec<String>)>,
    season: i64,
    episodes: Vec<Video>,
    model: Rc<VecModel<Episode>>,
    seasons_model: Rc<VecModel<SharedString>>,
    current: i32,
    /// 0 sezone, 1 lista
    zone: i32,
    season_focus: i32,
    center_seq: i32,
    playing_id: String,
    title: String,
    meta: Option<Arc<Meta>>,
}

impl Default for EpPanel {
    fn default() -> Self {
        EpPanel {
            seasons: vec![],
            season: -99999,
            episodes: vec![],
            model: Rc::new(VecModel::default()),
            seasons_model: Rc::new(VecModel::default()),
            current: 0,
            zone: 1,
            season_focus: 0,
            center_seq: 0,
            playing_id: String::new(),
            title: lumo_core::i18n::tr("Episodes", "Epizode").into(),
            meta: None,
        }
    }
}

thread_local! {
    static EP: std::cell::RefCell<EpPanel> = std::cell::RefCell::new(EpPanel::default());
}

fn ui_of(p: &Player) -> Option<MainWindow> {
    p.ui.upgrade()
}

// --- prikaz --------------------------------------------------------------------------------------

pub fn push(p: &Player) {
    let Some(ui) = ui_of(p) else { return };
    let g = ui.global::<PlayerState>();
    g.set_active(p.active);
    g.set_title(p.title.as_str().into());
    g.set_subtitle(p.subtitle.as_str().into());
    g.set_playing(!p.paused);
    g.set_buffering(p.buffering);
    g.set_seekable(p.seekable);
    g.set_torrent_status(p.torrent_status.as_str().into());
    g.set_stats_text(p.stats.as_str().into());
    g.set_has_next(p.has_next);
    g.set_has_episodes(p.has_episodes);
    g.set_volume(p.volume as i32);
    g.set_muted(p.muted);
    g.set_external_mode(p.external_mode);
    g.set_controls_visible(p.controls_visible);
    let hidden = p.active && !p.controls_visible && !p.episodes_open;
    g.set_cursor_hidden(hidden);
    set_cursor_visible(&ui, !hidden);
    g.set_fullscreen(ui.window().is_fullscreen());
    g.set_focus(p.focus.code());
    g.set_episodes_open(p.episodes_open);
}

pub fn push_position(p: &Player) {
    let Some(ui) = ui_of(p) else { return };
    let g = ui.global::<PlayerState>();
    let pos = p.position_shown();
    g.set_position(pos.min(i32::MAX as i64) as i32);
    g.set_duration(p.dur.min(i32::MAX as i64) as i32);
    g.set_buffered(p.buffered.min(i32::MAX as i64) as i32);
    g.set_position_text(format_time(pos).into());
    g.set_duration_text(if p.dur > 0 { format_time(p.dur) } else { "--:--".into() }.into());
}

pub fn push_hint(p: &Player) {
    if let Some(ui) = ui_of(p) {
        ui.global::<PlayerState>().set_hint(p.hint.as_str().into());
    }
}

pub fn push_intro(p: &Player) {
    let Some(ui) = ui_of(p) else { return };
    let g = ui.global::<PlayerState>();
    g.set_intro_start(p.intro_a);
    g.set_intro_end(p.intro_b);
    g.set_skip_visible(p.skip_visible);
    g.set_focus(p.focus.code());
}

fn parse_color(c: &str) -> Option<slint::Color> {
    let c = c.trim().to_lowercase();
    if let Some(h) = c.strip_prefix('#') {
        let v = u32::from_str_radix(h, 16).ok()?;
        return match h.len() {
            6 => Some(slint::Color::from_rgb_u8((v >> 16) as u8, (v >> 8) as u8, v as u8)),
            3 => {
                let (r, g, b) = (((v >> 8) & 0xf) as u8, ((v >> 4) & 0xf) as u8, (v & 0xf) as u8);
                Some(slint::Color::from_rgb_u8(r * 17, g * 17, b * 17))
            }
            8 => Some(slint::Color::from_argb_u8((v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8)),
            _ => None,
        };
    }
    let rgb = match c.as_str() {
        "white" => (255, 255, 255),
        "yellow" => (255, 255, 0),
        "red" => (255, 0, 0),
        "green" => (0, 128, 0),
        "lime" => (0, 255, 0),
        "blue" => (0, 0, 255),
        "cyan" | "aqua" => (0, 255, 255),
        "magenta" | "fuchsia" => (255, 0, 255),
        "orange" => (255, 165, 0),
        "gray" | "grey" => (128, 128, 128),
        "silver" => (192, 192, 192),
        "black" => (0, 0, 0),
        "pink" => (255, 192, 203),
        "purple" => (128, 0, 128),
        _ => return None,
    };
    Some(slint::Color::from_rgb_u8(rgb.0, rgb.1, rgb.2))
}

pub fn push_subs(p: &Player) {
    let Some(ui) = ui_of(p) else { return };
    let g = ui.global::<PlayerState>();
    let lines: Vec<SubLine> = p
        .sub_lines
        .iter()
        .map(|line| {
            // susedni delovi istog stila se spajaju; jedan stil = jedan tekst sa prelamanjem
            let mut spans: Vec<lumo_core::subs::subtitles::Span> = vec![];
            for s in line {
                if s.text.is_empty() {
                    continue;
                }
                match spans.last_mut() {
                    Some(l) if l.bold == s.bold && l.italic == s.italic && l.underline == s.underline && l.color == s.color => l.text.push_str(&s.text),
                    _ => spans.push(s.clone()),
                }
            }
            let plain: String = spans.iter().map(|s| s.text.as_str()).collect();
            let single = spans.len() <= 1;
            let items: Vec<SSpan> = spans
                .iter()
                .map(|s| {
                    let c = s.color.as_deref().and_then(parse_color);
                    SSpan {
                        text: s.text.as_str().into(),
                        bold: s.bold,
                        italic: s.italic,
                        underline: s.underline,
                        color: c.unwrap_or(slint::Color::from_rgb_u8(255, 255, 255)),
                        has_color: c.is_some(),
                    }
                })
                .collect();
            SubLine { spans: ModelRc::new(VecModel::from(items)), plain: plain.into(), single }
        })
        .filter(|l| !l.plain.is_empty())
        .collect();
    g.set_sub_lines(ModelRc::new(VecModel::from(lines)));
    let size = SUB_SIZES[p.core.prefs.sub_size().min(SUB_SIZES.len() - 1)];
    g.set_sub_size_factor(size * 2.0 / 1080.0);
}

fn push_episodes(ui: &MainWindow) {
    let g = ui.global::<PlayerState>();
    EP.with(|e| {
        let e = e.borrow();
        g.set_episodes_title(e.title.as_str().into());
        g.set_seasons(ModelRc::from(e.seasons_model.clone()));
        g.set_episodes(ModelRc::from(e.model.clone()));
        g.set_season_index(e.seasons.iter().position(|(s, _)| *s == e.season).map(|x| x as i32).unwrap_or(0));
        g.set_ep_zone(e.zone);
        g.set_season_focus(e.season_focus);
        g.set_ep_current(e.current);
        g.set_center_seq(e.center_seq);
    });
}

#[cfg(not(target_os = "android"))]
fn set_cursor_visible(ui: &MainWindow, v: bool) {
    use slint::winit_030::WinitWindowAccessor;
    thread_local! {
        static LAST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    }
    if LAST.with(|l| l.get()) == Some(v) {
        return;
    }
    LAST.with(|l| l.set(Some(v)));
    ui.window().with_winit_window(|w| w.set_cursor_visible(v));
}

#[cfg(target_os = "android")]
fn set_cursor_visible(_ui: &MainWindow, _v: bool) {}

// --- kontrole ------------------------------------------------------------------------------------

/// Kontrole i kursor se sklanjaju 2 s posle poslednjeg pomeranja miša / tastera.
pub fn schedule_hide(p: &mut Player) {
    p.timers.hide.stop();
    if !p.paused {
        p.timers.hide.start(slint::TimerMode::SingleShot, Duration::from_millis(2000), || {
            if let Some(a) = crate::app::try_app() {
                if let Ok(mut p) = a.player.try_borrow_mut() {
                    if p.pointer_busy {
                        schedule_hide(&mut p);
                    } else {
                        hide_controls(&mut p);
                    }
                }
            }
        });
    }
}

/// Tasteri za medije sa daljinskog (Android: stižu preko LumoActivity jer ih Slint ne prepoznaje):
/// pusti/pauza, premotavanje ±30 s, sledeća epizoda, titlovi.
pub fn media_key(a: &App, code: i32) {
    if a.top() != Page::Player {
        return;
    }
    with_player(|p| match code {
        // KEYCODE_MEDIA_PLAY_PAUSE, _PLAY, _PAUSE
        85 => {
            p.toggle_play();
            show_controls(p);
        }
        126 => {
            p.play();
            show_controls(p);
        }
        127 => {
            p.pause();
            show_controls(p);
        }
        // KEYCODE_MEDIA_FAST_FORWARD, _REWIND
        90 => p.scrub(30_000, true),
        89 => p.scrub(-30_000, true),
        // KEYCODE_MEDIA_NEXT
        87 => p.play_next(),
        // KEYCODE_CAPTIONS
        175 => p.show_subtitle_menu(),
        _ => {}
    });
}

pub fn show_controls(p: &mut Player) {
    if p.external_mode || p.external_after_prepare {
        return;
    }
    if !p.controls_visible {
        p.set_controls_visible(true);
        if !p.episodes_open {
            p.focus = Focus::Seek;
        }
        push(p);
    }
    schedule_hide(p);
}

pub fn hide_controls(p: &mut Player) {
    if !p.controls_visible {
        return;
    }
    p.set_controls_visible(false);
    p.timers.hide.stop();
    // fokus sa (skrivenih) kontrola na stranicu: strelice premotavaju, OK preskače uvod / pauzira
    if !matches!(p.focus, Focus::Finish) {
        p.focus = Focus::Page;
    }
    push(p);
}

/// Samo stvarna promena pauza <-> puštanje pomera sakrivanje kontrola.
pub fn playing_changed(p: &mut Player) {
    if p.paused {
        p.timers.hide.stop();
    } else if p.controls_visible {
        schedule_hide(p);
    }
}

fn toggle_fullscreen(p: &mut Player) {
    let Some(ui) = ui_of(p) else { return };
    let w = ui.window();
    let on = !w.is_fullscreen();
    crate::app::set_fullscreen(&ui, on);
    p.made_fullscreen = on;
    push(p);
}

fn step(repeat: i32) -> i64 {
    if repeat > 20 {
        60_000
    } else if repeat > 6 {
        30_000
    } else {
        10_000
    }
}

fn key_scrub(p: &mut Player, dir: i64, is_repeat: bool) {
    p.repeat_count = if is_repeat { p.repeat_count + 1 } else { 0 };
    let d = dir * step(p.repeat_count);
    p.scrub(d, true);
}

// --- lista epizoda --------------------------------------------------------------------------------

pub fn open_episodes(p: &mut Player, m: &Arc<Meta>) {
    hide_controls(p);
    p.set_episodes_open(true);
    let playing = p.ctx.video_id.clone();
    EP.with(|e| {
        let mut e = e.borrow_mut();
        e.title = if m.name.is_empty() {
            lumo_core::i18n::tr("Episodes", "Epizode").into()
        } else {
            m.name.clone()
        };
        e.meta = Some(m.clone());
        e.playing_id = playing.clone();
        let mut seasons: Vec<(i64, Vec<String>)> = vec![];
        for v in m.ordered_videos() {
            let s = v.season.unwrap_or(-1);
            match seasons.iter_mut().find(|(x, _)| *x == s) {
                Some((_, ids)) => ids.push(v.id.clone()),
                None => seasons.push((s, vec![v.id.clone()])),
            }
        }
        e.seasons_model.set_vec(seasons.iter().map(|(s, _)| SharedString::from(season_label(*s))).collect::<Vec<_>>());
        e.seasons = seasons;
        e.season = -99999;
    });
    let cur_season = m.videos.iter().find(|v| v.id == playing).map(|v| v.season.unwrap_or(-1));
    let first = EP.with(|e| e.borrow().seasons.first().map(|x| x.0).unwrap_or(-1));
    show_season(cur_season.unwrap_or(first), Some(&playing));
    EP.with(|e| e.borrow_mut().zone = 1);
    push(p);
    if let Some(ui) = ui_of(p) {
        push_episodes(&ui);
    }
}

fn show_season(s: i64, focus_id: Option<&str>) {
    let a = app();
    EP.with(|e| {
        let mut e = e.borrow_mut();
        if s != e.season {
            e.season = s;
            let ids: Vec<String> = e.seasons.iter().find(|(x, _)| *x == s).map(|(_, ids)| ids.clone()).unwrap_or_default();
            let eps: Vec<Video> = match &e.meta {
                Some(m) => ids.iter().filter_map(|id| m.videos.iter().find(|v| &v.id == id).cloned()).collect(),
                None => vec![],
            };
            let items: Vec<Episode> = eps.iter().map(|v| episode_item(&a, v, &e.playing_id)).collect();
            e.model.set_vec(items);
            e.episodes = eps;
        }
        e.current = 0;
        if let Some(f) = focus_id {
            if let Some(j) = e.episodes.iter().position(|v| v.id == f) {
                e.current = j as i32;
            }
        }
        e.season_focus = e.seasons.iter().position(|(x, _)| *x == s).map(|x| x as i32).unwrap_or(0);
        e.center_seq += 1;
    });
    push_episodes(&a.ui());
}

fn clear_episodes(ui: Option<&MainWindow>) {
    EP.with(|e| {
        let mut e = e.borrow_mut();
        e.meta = None;
        e.seasons.clear();
        e.episodes.clear();
        e.model.set_vec(vec![]);
        e.seasons_model.set_vec(vec![]);
        e.season = -99999;
        e.playing_id.clear();
    });
    if let Some(ui) = ui {
        push_episodes(ui);
    }
}

pub fn close_episodes(p: &mut Player, show_after: bool) {
    if !p.episodes_open {
        return;
    }
    p.set_episodes_open(false);
    let ui = ui_of(p);
    clear_episodes(ui.as_ref());
    if show_after {
        show_controls(p);
        p.focus = Focus::Act(5);
    } else {
        p.focus = Focus::Page;
    }
    push(p);
}

fn pick_episode(p: &mut Player, i: usize) {
    let id = EP.with(|e| e.borrow().episodes.get(i).map(|v| v.id.clone()));
    if let Some(id) = id {
        close_episodes(p, false);
        p.pick_episode(&id);
    }
}

fn key_episodes(p: &mut Player, k: &KeyIn) -> bool {
    if matches!(k.k, K::Back | K::Backspace) {
        close_episodes(p, true);
        return true;
    }
    let (zone, n, cur, nseasons, sf) = EP.with(|e| {
        let e = e.borrow();
        (e.zone, e.episodes.len() as i32, e.current, e.seasons.len() as i32, e.season_focus)
    });
    if zone == 0 {
        match k.k {
            K::Left | K::Right => {
                let nf = if k.k == K::Left { sf - 1 } else { sf + 1 };
                if nf >= 0 && nf < nseasons {
                    let s = EP.with(|e| e.borrow().seasons[nf as usize].0);
                    show_season(s, None);
                }
            }
            K::Down => {
                if n > 0 {
                    EP.with(|e| e.borrow_mut().zone = 1);
                }
            }
            _ => return true,
        }
    } else {
        match k.k {
            K::Up => {
                if cur <= 0 {
                    if nseasons > 1 {
                        EP.with(|e| {
                            let mut e = e.borrow_mut();
                            e.zone = 0;
                            e.season_focus = e.seasons.iter().position(|(s, _)| *s == e.season).map(|x| x as i32).unwrap_or(0);
                        });
                    }
                } else {
                    EP.with(|e| e.borrow_mut().current -= 1);
                }
            }
            K::Down => {
                if cur + 1 < n {
                    EP.with(|e| e.borrow_mut().current += 1);
                }
            }
            K::PageDown => EP.with(|e| e.borrow_mut().current = (cur + 6).min(n - 1).max(0)),
            K::PageUp => EP.with(|e| e.borrow_mut().current = (cur - 6).max(0)),
            K::Ok | K::Menu => {
                if cur >= 0 {
                    pick_episode(p, cur as usize);
                }
                return true;
            }
            _ => return true,
        }
    }
    if let Some(ui) = ui_of(p) {
        push_episodes(&ui);
    }
    true
}

// --- tasteri -------------------------------------------------------------------------------------

/// Redosled dugmadi donje trake (samo vidljiva).
fn actions(p: &Player) -> Vec<i32> {
    let mut v = vec![0, 1, 2, 3, 4];
    if p.has_episodes {
        v.push(5);
    }
    if p.has_next {
        v.push(6);
    }
    v
}

fn activate(p: &mut Player, i: i32) {
    match i {
        0 => p.show_subtitle_menu(),
        1 => p.show_audio_menu(),
        2 => {
            p.cycle_resize();
            schedule_hide(p);
        }
        3 => p.open_external(),
        4 => toggle_fullscreen(p),
        5 => p.show_episodes(),
        6 => p.play_next(),
        _ => {}
    }
}

/// Taster za fokusiranu kontrolu (KeyNavigation iz QML-a). None = nije obrađen.
fn control_key(p: &mut Player, k: &KeyIn) -> Option<()> {
    let f = p.focus;
    let acts = actions(p);
    let nf = match (f, k.k) {
        (Focus::Back, K::Down | K::Right) => Focus::Play,
        (Focus::Back, K::Ok) => {
            super::controller::request_close();
            return Some(());
        }
        (Focus::Rew, K::Right) => Focus::Play,
        (Focus::Rew | Focus::Play | Focus::Fwd, K::Down) => Focus::Seek,
        (Focus::Rew | Focus::Play | Focus::Fwd, K::Up) => Focus::Back,
        (Focus::Rew, K::Ok) => {
            p.scrub(-10_000, false);
            schedule_hide(p);
            return Some(());
        }
        (Focus::Play, K::Left) => Focus::Rew,
        (Focus::Play, K::Right) => Focus::Fwd,
        (Focus::Play, K::Ok) => {
            p.toggle_play();
            schedule_hide(p);
            return Some(());
        }
        (Focus::Fwd, K::Left) => Focus::Play,
        (Focus::Fwd, K::Ok) => {
            p.scrub(10_000, false);
            schedule_hide(p);
            return Some(());
        }
        (Focus::Seek, K::Left | K::Right) => {
            key_scrub(p, if k.k == K::Left { -1 } else { 1 }, k.repeat);
            return Some(());
        }
        (Focus::Seek, K::Up) => {
            if p.skip_visible {
                Focus::Skip
            } else {
                Focus::Play
            }
        }
        (Focus::Seek, K::Down) => Focus::Act(0),
        (Focus::Seek, K::Ok) => {
            p.toggle_play();
            return Some(());
        }
        (Focus::Act(i), K::Left) => {
            let pos = acts.iter().position(|x| *x == i)?;
            if pos == 0 {
                return None;
            }
            Focus::Act(acts[pos - 1])
        }
        (Focus::Act(i), K::Right) => {
            let pos = acts.iter().position(|x| *x == i)?;
            if pos + 1 < acts.len() {
                Focus::Act(acts[pos + 1])
            } else {
                Focus::Mute
            }
        }
        (Focus::Act(_), K::Up) => Focus::Seek,
        (Focus::Act(i), K::Ok) => {
            activate(p, i);
            return Some(());
        }
        (Focus::Mute, K::Right) => Focus::Slider,
        (Focus::Mute, K::Left) => Focus::Act(*acts.last().unwrap_or(&4)),
        (Focus::Mute | Focus::Slider, K::Up) => Focus::Seek,
        (Focus::Mute | Focus::Slider, K::Ok) => {
            p.toggle_mute();
            return Some(());
        }
        (Focus::Slider, K::Left) => {
            let v = (p.volume - 5).max(0);
            p.set_volume(v);
            return Some(());
        }
        (Focus::Slider, K::Right) => {
            let v = (p.volume + 5).min(130);
            p.set_volume(v);
            return Some(());
        }
        (Focus::Slider, K::Down) => return Some(()),
        (Focus::Skip, K::Ok) => {
            p.skip_intro();
            return Some(());
        }
        (Focus::Skip, K::Down) => Focus::Seek,
        (Focus::Finish, K::Ok) => {
            super::controller::request_close();
            return Some(());
        }
        _ => return None,
    };
    p.focus = nf;
    push(p);
    Some(())
}

pub fn key(a: &App, k: KeyIn) -> bool {
    let _ = a;
    with_player(|p| {
        if p.episodes_open {
            return key_episodes(p, &k);
        }
        // fokusirana kontrola prva (dok su kontrole vidljive)
        if (p.controls_visible && p.focus != Focus::Page) || p.focus == Focus::Finish {
            if control_key(p, &k).is_some() {
                if p.controls_visible {
                    schedule_hide(p);
                }
                return true;
            }
        }
        // uvek
        let ch = match k.k {
            K::Char(c) => Some(c.to_ascii_lowercase()),
            _ => None,
        };
        if k.k == K::Space || ch == Some('k') {
            p.toggle_play();
            show_controls(p);
            return true;
        }
        if ch == Some('l') {
            p.repeat_count = 0;
            p.scrub(30_000, true);
            return true;
        }
        if ch == Some('j') {
            p.repeat_count = 0;
            p.scrub(-30_000, true);
            return true;
        }
        if ch == Some('n') {
            p.play_next();
            return true;
        }
        if matches!(ch, Some('s') | Some('c')) || k.k == K::Menu {
            p.show_subtitle_menu();
            return true;
        }
        if ch == Some('a') {
            p.show_audio_menu();
            return true;
        }
        if ch == Some('e') && p.has_episodes {
            p.show_episodes();
            return true;
        }
        if ch == Some('f') || k.k == K::F11 {
            toggle_fullscreen(p);
            return true;
        }
        if ch == Some('m') {
            p.toggle_mute();
            return true;
        }
        if matches!(ch, Some('+') | Some('=') | Some('0')) {
            p.change_volume(5);
            return true;
        }
        if matches!(ch, Some('-') | Some('9')) {
            p.change_volume(-5);
            return true;
        }
        if k.ctrl && matches!(k.k, K::Up | K::Down) {
            p.change_volume(if k.k == K::Up { 5 } else { -5 });
            return true;
        }
        if k.k == K::Back && k.esc {
            let fs = ui_of(p).is_some_and(|u| u.window().is_fullscreen());
            if fs && !cfg!(target_os = "android") {
                toggle_fullscreen(p);
                return true;
            }
            if p.controls_visible {
                hide_controls(p);
                return true;
            }
            super::controller::request_close();
            return true;
        }
        if matches!(k.k, K::Back | K::Backspace) {
            if !handle_back(p) {
                super::controller::request_close();
            }
            return true;
        }
        if !p.controls_visible {
            match k.k {
                K::Left | K::Right => {
                    key_scrub(p, if k.k == K::Left { -1 } else { 1 }, k.repeat);
                    return true;
                }
                K::Ok => {
                    // dok traje uvod, OK preskače uvod (dugme je istaknuto); inače pauza
                    if p.skip_visible {
                        p.skip_intro();
                    } else {
                        p.toggle_play();
                        show_controls(p);
                    }
                    return true;
                }
                K::Up | K::Down => {
                    show_controls(p);
                    return true;
                }
                _ => {}
            }
        } else {
            schedule_hide(p);
            return matches!(k.k, K::Up | K::Down | K::Left | K::Right | K::Ok);
        }
        false
    })
}

pub fn release(a: &App, text: &str) {
    let _ = a;
    let k = crate::app::key_of(text);
    let ch = match k {
        K::Char(c) => Some(c.to_ascii_lowercase()),
        _ => None,
    };
    if matches!(k, K::Left | K::Right) || matches!(ch, Some('j') | Some('l')) {
        with_player(|p| {
            p.repeat_count = 0;
            p.scrub_key_released();
        });
    }
}

/// Nazad: lista epizoda -> kontrole -> izlaz.
fn handle_back(p: &mut Player) -> bool {
    if p.episodes_open {
        close_episodes(p, true);
        return true;
    }
    if p.controls_visible {
        hide_controls(p);
        return true;
    }
    false
}

pub fn back(a: &App) -> bool {
    let _ = a;
    with_player(handle_back)
}

/// Miš se pomerio (desktop): kontrole i kursor se vraćaju.
pub fn pointer_moved(x: f32, y: f32) {
    thread_local! {
        static LAST: std::cell::Cell<(f32, f32)> = const { std::cell::Cell::new((-1.0, -1.0)) };
    }
    let (lx, ly) = LAST.with(|l| l.get());
    if (x - lx).abs() + (y - ly).abs() <= 2.0 {
        return;
    }
    LAST.with(|l| l.set((x, y)));
    if let Some(a) = crate::app::try_app() {
        if a.top() == Page::Player {
            if let Ok(mut p) = a.player.try_borrow_mut() {
                if p.active && !p.episodes_open {
                    show_controls(&mut p);
                }
            }
        }
    }
}

// --- otvaranje / zatvaranje -------------------------------------------------------------------------

pub fn open(a: &App, ctx: Ctx, stream: Stream, external_after_prepare: bool) {
    a.push(Page::Player);
    crate::platform::player_mode(true);
    with_player(|p| {
        p.made_fullscreen = false;
        p.focus = Focus::Page;
        p.open(ctx, stream, external_after_prepare);
        push(p);
        push_position(p);
        push_subs(p);
        push_intro(p);
        push_hint(p);
    });
}

/// Stranica plejera je zatvorena (nazad, kraj, druga stranica).
pub fn closed(a: &App) {
    with_player(|p| {
        p.close();
        if p.made_fullscreen {
            if let Some(ui) = ui_of(p) {
                crate::app::set_fullscreen(&ui, false);
            }
        }
        p.made_fullscreen = false;
        push(p);
    });
    let ui = a.ui.upgrade();
    clear_episodes(ui.as_ref());
    if let Some(ui) = ui {
        set_cursor_visible(&ui, true);
    }
    crate::platform::player_mode(false);
    a.bump();
}

pub fn bind(ui: &MainWindow) {
    let g = ui.global::<PlayerState>();
    g.on_back(|| app().back());
    g.on_close(super::controller::request_close);
    g.on_toggle_play(|| {
        with_player(|p| {
            p.toggle_play();
            schedule_hide(p);
        })
    });
    g.on_scrub(|d| {
        with_player(|p| {
            p.scrub(d as i64, false);
            schedule_hide(p);
        })
    });
    g.on_seek_fraction(|f| {
        with_player(|p| {
            p.seek_fraction(f);
            schedule_hide(p);
        })
    });
    g.on_click_video(|| {
        with_player(|p| {
            p.toggle_play();
            show_controls(p);
        })
    });
    // dodir (telefon/TV sa ekranom osetljivim na dodir): kontrole se pokazuju/sklanjaju
    g.on_tap(|| {
        with_player(|p| {
            if p.controls_visible {
                hide_controls(p);
            } else {
                show_controls(p);
            }
        })
    });
    g.on_double_click_video(|| with_player(toggle_fullscreen));
    g.on_right_click_video(|| with_player(|p| p.show_subtitle_menu()));
    g.on_wheel_video(|d| {
        with_player(|p| {
            if d > 0.0 {
                p.change_volume(5)
            } else if d < 0.0 {
                p.change_volume(-5)
            }
        })
    });
    g.on_subtitles(|| with_player(|p| p.show_subtitle_menu()));
    g.on_audio(|| with_player(|p| p.show_audio_menu()));
    g.on_resize(|| {
        with_player(|p| {
            p.cycle_resize();
            schedule_hide(p);
        })
    });
    g.on_external(|| with_player(|p| p.open_external()));
    g.on_toggle_fullscreen(|| with_player(toggle_fullscreen));
    g.on_show_episodes(|| with_player(|p| p.show_episodes()));
    g.on_next(|| with_player(|p| p.play_next()));
    g.on_skip_intro(|| with_player(|p| p.skip_intro()));
    g.on_set_volume(|v| with_player(|p| p.set_volume(v as i64)));
    g.on_toggle_mute(|| with_player(|p| p.toggle_mute()));
    g.on_dragging(|d| {
        with_player(|p| {
            p.pointer_busy = d;
            if !d {
                schedule_hide(p);
            }
        })
    });
    g.on_close_episodes(|| with_player(|p| close_episodes(p, true)));
    g.on_episode_pick(|i| with_player(|p| pick_episode(p, i.max(0) as usize)));
    g.on_season_pick(|i| {
        let s = EP.with(|e| e.borrow().seasons.get(i.max(0) as usize).map(|x| x.0));
        if let Some(s) = s {
            show_season(s, None);
        }
    });
    g.on_sub_lift(|f| with_player(|p| p.set_sub_lift(f as f64)));
    g.on_format_time(|ms| format_time(ms as i64).into());
    let _ = Model::row_count(&VecModel::<i32>::default());
}
