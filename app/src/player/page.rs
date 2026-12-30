//! Stranica plejera (PlayerPage.qml): prikaz stanja, tasteri, miš, kontrole (sakrivanje posle 2 s,
//! kursor se sklanja zajedno sa njima), lista epizoda, ceo ekran.

use super::controller::{with_player, Focus, Player};
use crate::app::{app, App, KeyIn, K};
use crate::ui::detail::episode_item;
use crate::ui::playback::Ctx;
use crate::ui::{format_time, season_label};
use crate::{Episode, MainWindow, Page, PlayerState, Span as SSpan, SubLine, SubStyleChoice, SubStyleData, SubStyleRow};
use lumo_core::addon::{Meta, Stream, Video};
use lumo_core::i18n::tr;
use lumo_core::prefs::{
    sub_bg_opacity_label, sub_opacity_label, sub_size_names, SubColorOpt, SubStyle, SUB_BG_COLORS, SUB_BG_OPACITIES, SUB_EDGES, SUB_EDGE_COLORS, SUB_FONT_COLORS, SUB_OPACITIES, SUB_SIZES,
};
use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, VecModel};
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
    g.set_seek_step_secs(p.core.prefs.seek_step_secs() as i32);
    g.set_next_prompt_visible(p.next_prompt_visible);
    g.set_next_prompt_title(p.next_prompt_title.as_str().into());
    g.set_next_prompt_label(p.next_prompt_label.as_str().into());
    g.set_next_prompt_progress(p.next_prompt_progress);
    g.set_stats_overlay_open(p.stats_overlay_open);
    g.set_stats_overlay_text(p.stats_overlay_text.as_str().into());
    g.set_volume(p.volume as i32);
    g.set_muted(p.muted);
    g.set_external_mode(p.external_mode);
    g.set_controls_visible(p.controls_visible);
    let hidden = p.active && !p.controls_visible && !p.episodes_open && !p.sub_style_open;
    g.set_cursor_hidden(hidden);
    set_cursor_visible(&ui, !hidden);
    g.set_fullscreen(ui.window().is_fullscreen());
    g.set_focus(p.focus.code());
    g.set_episodes_open(p.episodes_open);
    g.set_sub_style_open(p.sub_style_open);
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

pub fn push_next_prompt(p: &Player) {
    let Some(ui) = ui_of(p) else { return };
    let g = ui.global::<PlayerState>();
    g.set_next_prompt_visible(p.next_prompt_visible);
    g.set_next_prompt_title(p.next_prompt_title.as_str().into());
    g.set_next_prompt_label(p.next_prompt_label.as_str().into());
    g.set_next_prompt_progress(p.next_prompt_progress);
}

pub fn push_stats_overlay(p: &Player) {
    let Some(ui) = ui_of(p) else { return };
    let g = ui.global::<PlayerState>();
    g.set_stats_overlay_open(p.stats_overlay_open);
    g.set_stats_overlay_text(p.stats_overlay_text.as_str().into());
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

pub fn color_of(c: SubColorOpt, opacity_pct: u8) -> Color {
    let a = SubColorOpt::alpha_byte(opacity_pct);
    Color::from_argb_u8(a, c.rgb.0, c.rgb.1, c.rgb.2)
}

/// Pretvara korisnički stil titlova u podatke za Slint `SubRow` (plejer i pregled uživo u podešavanjima).
pub fn slint_sub_style(st: SubStyle) -> SubStyleData {
    let font_op = st.font_opacity;
    let hi_pct = ((font_op as u16 * 42) / 100) as u8;
    let sh_pct = ((font_op as u16 * 78) / 100) as u8;
    let edge = st.edge();
    let edge_c = st.edge_color();
    SubStyleData {
        size_factor: st.size_px() * 2.0 / 1080.0,
        font_color: color_of(st.font_color(), font_op),
        edge_style: edge.code,
        edge_color: color_of(edge_c, font_op),
        edge_highlight: Color::from_argb_u8(SubColorOpt::alpha_byte(hi_pct), 255, 255, 255),
        edge_shadow: color_of(edge_c, sh_pct),
        bg_color: color_of(st.bg_color(), st.bg_opacity),
        has_bg: st.bg_opacity > 0,
    }
}

/// Dva reda primera titla za pregled uživo (Settings + plejer dok nema aktivne replike).
pub fn preview_sub_lines() -> ModelRc<SubLine> {
    let lines = [
        tr("This is how your subtitles will look.", "Ovako će izgledati tvoji titlovi."),
        tr("Adjust color, edge and background freely.", "Podesi boju, ivicu i pozadinu po želji."),
    ];
    let items: Vec<SubLine> = lines
        .iter()
        .map(|txt| SubLine {
            spans: ModelRc::new(VecModel::from(vec![SSpan {
                text: (*txt).into(),
                bold: false,
                italic: false,
                underline: false,
                color: Color::from_rgb_u8(255, 255, 255),
                has_color: false,
            }])),
            plain: (*txt).into(),
            single: true,
        })
        .collect();
    ModelRc::new(VecModel::from(items))
}

pub fn push_subs(p: &Player) {
    let Some(ui) = ui_of(p) else { return };
    let g = ui.global::<PlayerState>();
    let st = p.core.prefs.sub_style();
    let font_alpha = SubColorOpt::alpha_byte(st.font_opacity);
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
                    let c = s.color.as_deref().and_then(parse_color).map(|col| {
                        let a = ((col.alpha() as u16 * font_alpha as u16) / 255) as u8;
                        Color::from_argb_u8(a, col.red(), col.green(), col.blue())
                    });
                    SSpan {
                        text: s.text.as_str().into(),
                        bold: s.bold,
                        italic: s.italic,
                        underline: s.underline,
                        color: c.unwrap_or_else(|| color_of(st.font_color(), st.font_opacity)),
                        has_color: c.is_some(),
                    }
                })
                .collect();
            SubLine { spans: ModelRc::new(VecModel::from(items)), plain: plain.into(), single }
        })
        .filter(|l| !l.plain.is_empty())
        .collect();
    g.set_sub_lines(ModelRc::new(VecModel::from(lines)));
    g.set_sub_preview_lines(preview_sub_lines());
    g.set_sub_size_factor(st.size_px() * 2.0 / 1080.0);
    g.set_sub_style(slint_sub_style(st));
}

// --- panel za stilizovanje titlova u plejeru -----------------------------------------------------

const STYLE_KEYS: [&str; 7] = ["fontColor", "fontOpacity", "fontSize", "edge", "edgeColor", "bgColor", "bgOpacity"];

fn style_submenu_title(key: &str) -> &'static str {
    match key {
        "fontColor" => tr("Font Color", "Boja teksta"),
        "fontOpacity" => tr("Font Opacity", "Providnost teksta"),
        "fontSize" => tr("Font Size", "Veličina teksta"),
        "edge" => tr("Character Edge", "Ivica slova"),
        "edgeColor" => tr("Edge Color", "Boja ivice"),
        "bgColor" => tr("Background Color", "Boja pozadine"),
        "bgOpacity" => tr("Background Opacity", "Providnost pozadine"),
        _ => "",
    }
}

fn style_rows(st: SubStyle) -> Vec<SubStyleRow> {
    let sizes = sub_size_names();
    let fc = st.font_color();
    let ec = st.edge_color();
    let bc = st.bg_color();
    let no_edge = st.edge().code == 0;
    let no_bg = st.bg_opacity == 0;
    vec![
        SubStyleRow {
            key: "fontColor".into(),
            label: tr("Font Color", "Boja teksta").into(),
            value: fc.label().into(),
            swatch: color_of(fc, 100),
            has_swatch: true,
            dimmed: false,
        },
        SubStyleRow {
            key: "fontOpacity".into(),
            label: tr("Font Opacity", "Providnost teksta").into(),
            value: sub_opacity_label(st.font_opacity).into(),
            swatch: Color::default(),
            has_swatch: false,
            dimmed: false,
        },
        SubStyleRow {
            key: "fontSize".into(),
            label: tr("Font Size", "Veličina teksta").into(),
            value: sizes[st.size_idx.min(sizes.len() - 1)].into(),
            swatch: Color::default(),
            has_swatch: false,
            dimmed: false,
        },
        SubStyleRow {
            key: "edge".into(),
            label: tr("Character Edge", "Ivica slova").into(),
            value: st.edge().label().into(),
            swatch: Color::default(),
            has_swatch: false,
            dimmed: false,
        },
        SubStyleRow {
            key: "edgeColor".into(),
            label: tr("Edge Color", "Boja ivice").into(),
            value: ec.label().into(),
            swatch: color_of(ec, 100),
            has_swatch: true,
            dimmed: no_edge,
        },
        SubStyleRow {
            key: "bgColor".into(),
            label: tr("Background Color", "Boja pozadine").into(),
            value: bc.label().into(),
            swatch: color_of(bc, 100),
            has_swatch: true,
            dimmed: no_bg,
        },
        SubStyleRow {
            key: "bgOpacity".into(),
            label: tr("Background Opacity", "Providnost pozadine").into(),
            value: sub_bg_opacity_label(st.bg_opacity).into(),
            swatch: Color::default(),
            has_swatch: false,
            dimmed: false,
        },
    ]
}

fn style_choices(st: SubStyle, key: &str) -> (Vec<SubStyleChoice>, usize) {
    match key {
        "fontColor" => (
            SUB_FONT_COLORS
                .iter()
                .enumerate()
                .map(|(i, c)| SubStyleChoice { label: c.label().into(), swatch: color_of(*c, 100), has_swatch: true, selected: i == st.font_color_idx })
                .collect(),
            st.font_color_idx,
        ),
        "fontOpacity" => {
            let sel = SUB_OPACITIES.iter().position(|x| *x == st.font_opacity).unwrap_or(0);
            (
                SUB_OPACITIES
                    .iter()
                    .enumerate()
                    .map(|(i, o)| SubStyleChoice { label: sub_opacity_label(*o).into(), swatch: Color::default(), has_swatch: false, selected: i == sel })
                    .collect(),
                sel,
            )
        }
        "fontSize" => {
            let names = sub_size_names();
            (
                names
                    .iter()
                    .enumerate()
                    .map(|(i, n)| SubStyleChoice { label: (*n).into(), swatch: Color::default(), has_swatch: false, selected: i == st.size_idx })
                    .collect(),
                st.size_idx,
            )
        }
        "edge" => (
            SUB_EDGES
                .iter()
                .enumerate()
                .map(|(i, e)| SubStyleChoice { label: e.label().into(), swatch: Color::default(), has_swatch: false, selected: i == st.edge_idx })
                .collect(),
            st.edge_idx,
        ),
        "edgeColor" => (
            SUB_EDGE_COLORS
                .iter()
                .enumerate()
                .map(|(i, c)| SubStyleChoice { label: c.label().into(), swatch: color_of(*c, 100), has_swatch: true, selected: i == st.edge_color_idx })
                .collect(),
            st.edge_color_idx,
        ),
        "bgColor" => (
            SUB_BG_COLORS
                .iter()
                .enumerate()
                .map(|(i, c)| SubStyleChoice { label: c.label().into(), swatch: color_of(*c, 100), has_swatch: true, selected: i == st.bg_color_idx })
                .collect(),
            st.bg_color_idx,
        ),
        "bgOpacity" => {
            let sel = SUB_BG_OPACITIES.iter().position(|x| *x == st.bg_opacity).unwrap_or(0);
            (
                SUB_BG_OPACITIES
                    .iter()
                    .enumerate()
                    .map(|(i, o)| SubStyleChoice { label: sub_bg_opacity_label(*o).into(), swatch: Color::default(), has_swatch: false, selected: i == sel })
                    .collect(),
                sel,
            )
        }
        _ => (vec![], 0),
    }
}

pub fn push_sub_style(p: &Player) {
    let Some(ui) = ui_of(p) else { return };
    let g = ui.global::<PlayerState>();
    let st = p.core.prefs.sub_style();
    g.set_sub_style_open(p.sub_style_open);
    g.set_sub_style_rows(ModelRc::new(VecModel::from(style_rows(st))));
    if let Some(sub) = p.sub_style_sub {
        let (choices, _) = style_choices(st, sub);
        g.set_sub_style_submenu(style_submenu_title(sub).into());
        g.set_sub_style_choices(ModelRc::new(VecModel::from(choices)));
    } else {
        g.set_sub_style_submenu("".into());
        g.set_sub_style_choices(ModelRc::new(VecModel::<SubStyleChoice>::default()));
    }
    g.set_sub_style_focus(p.sub_style_focus);
}

pub fn open_sub_style(p: &mut Player) {
    hide_controls(p);
    p.sub_style_open = true;
    p.sub_style_sub = None;
    p.sub_style_focus = 0;
    p.check_intro();
    push(p);
    push_subs(p);
    push_sub_style(p);
}

pub fn close_sub_style(p: &mut Player, show_after: bool) {
    if !p.sub_style_open {
        return;
    }
    p.sub_style_open = false;
    p.sub_style_sub = None;
    p.sub_style_focus = 0;
    p.check_intro();
    if show_after {
        show_controls(p);
        p.focus = Focus::Act(0);
    } else {
        p.focus = Focus::Page;
    }
    push(p);
    push_sub_style(p);
}

fn sub_style_open_row(p: &mut Player, idx: usize) {
    let Some(&key) = STYLE_KEYS.get(idx) else { return };
    let (_, sel) = style_choices(p.core.prefs.sub_style(), key);
    p.sub_style_sub = Some(key);
    p.sub_style_focus = sel as i32;
    push_sub_style(p);
}

fn sub_style_back(p: &mut Player) {
    if let Some(key) = p.sub_style_sub.take() {
        p.sub_style_focus = STYLE_KEYS.iter().position(|k| *k == key).unwrap_or(0) as i32;
        push_sub_style(p);
    } else {
        close_sub_style(p, true);
    }
}

fn sub_style_apply(p: &mut Player, key: &str, idx: usize) {
    let prefs = &p.core.prefs;
    match key {
        "fontColor" => prefs.set_sub_color_idx(idx),
        "fontOpacity" => {
            if let Some(&v) = SUB_OPACITIES.get(idx) {
                prefs.set_sub_opacity(v);
            }
        }
        "fontSize" => prefs.set_sub_size(idx.min(SUB_SIZES.len() - 1)),
        "edge" => prefs.set_sub_edge_idx(idx),
        "edgeColor" => prefs.set_sub_edge_color_idx(idx),
        "bgColor" => prefs.set_sub_bg_color_idx(idx),
        "bgOpacity" => {
            if let Some(&v) = SUB_BG_OPACITIES.get(idx) {
                prefs.set_sub_bg_opacity(v);
            }
        }
        _ => return,
    }
    p.refresh_sub_style();
}

fn sub_style_cycle(p: &mut Player, idx: usize, dir: i32) {
    let Some(&key) = STYLE_KEYS.get(idx) else { return };
    let (choices, cur) = style_choices(p.core.prefs.sub_style(), key);
    if choices.is_empty() {
        return;
    }
    let n = choices.len() as i32;
    let next = (cur as i32 + dir).rem_euclid(n) as usize;
    sub_style_apply(p, key, next);
}

fn sub_style_pick(p: &mut Player, idx: usize) {
    let Some(key) = p.sub_style_sub else { return };
    p.sub_style_focus = idx as i32;
    sub_style_apply(p, key, idx);
}

fn sub_style_reset(p: &mut Player) {
    p.core.prefs.reset_sub_style();
    p.refresh_sub_style();
    p.show_hint(tr("Subtitle style reset to defaults", "Izgled titlova vraćen na podrazumevano"), 2_200, false);
}

fn key_sub_style(p: &mut Player, k: &KeyIn) -> bool {
    if matches!(k.k, K::Back | K::Backspace) {
        sub_style_back(p);
        return true;
    }
    if let Some(sub) = p.sub_style_sub {
        let n = style_choices(p.core.prefs.sub_style(), sub).0.len() as i32;
        match k.k {
            K::Up => p.sub_style_focus = (p.sub_style_focus - 1).max(0),
            K::Down => p.sub_style_focus = (p.sub_style_focus + 1).min((n - 1).max(0)),
            K::Left => {
                sub_style_back(p);
                return true;
            }
            K::Ok | K::Space => {
                let idx = p.sub_style_focus.max(0) as usize;
                sub_style_pick(p, idx);
                return true;
            }
            _ => return true,
        }
        push_sub_style(p);
        return true;
    }
    let max_idx = STYLE_KEYS.len() as i32; // poslednja stavka je Reset dugme
    match k.k {
        K::Up => p.sub_style_focus = (p.sub_style_focus - 1).max(0),
        K::Down => p.sub_style_focus = (p.sub_style_focus + 1).min(max_idx),
        K::Left => {
            if p.sub_style_focus >= 0 && (p.sub_style_focus as usize) < STYLE_KEYS.len() {
                sub_style_cycle(p, p.sub_style_focus as usize, -1);
                return true;
            }
        }
        K::Right => {
            if p.sub_style_focus >= 0 && (p.sub_style_focus as usize) < STYLE_KEYS.len() {
                sub_style_cycle(p, p.sub_style_focus as usize, 1);
                return true;
            }
        }
        K::Ok | K::Space => {
            let f = p.sub_style_focus.max(0) as usize;
            if f < STYLE_KEYS.len() {
                sub_style_open_row(p, f);
            } else {
                sub_style_reset(p);
            }
            return true;
        }
        _ => return true,
    }
    push_sub_style(p);
    true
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
        // KEYCODE_MEDIA_FAST_FORWARD, _REWIND, _PREVIOUS
        90 => p.scrub(30_000, true),
        89 | 88 => p.scrub(-30_000, true),
        // KEYCODE_MEDIA_NEXT
        87 => p.play_next(),
        // KEYCODE_CAPTIONS / KEYCODE_PROG_RED
        175 | 183 => p.show_subtitle_menu(),
        // KEYCODE_PROG_GREEN: Audio / EQ meni
        184 => p.show_audio_menu(),
        // KEYCODE_PROG_YELLOW: Prikaz (Aspect ratio)
        185 => {
            p.cycle_resize();
            schedule_hide(p);
        }
        // KEYCODE_INFO / KEYCODE_PROG_BLUE: Statistika plejera
        165 | 186 => p.toggle_stats_overlay(),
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

fn step(base_secs: i64, repeat: i32) -> i64 {
    let base_ms = base_secs.clamp(5, 60) * 1000;
    if repeat > 20 {
        (base_ms * 6).min(120_000)
    } else if repeat > 6 {
        (base_ms * 3).min(60_000)
    } else {
        base_ms
    }
}

fn key_scrub(p: &mut Player, dir: i64, is_repeat: bool) {
    p.repeat_count = if is_repeat { p.repeat_count + 1 } else { 0 };
    let d = dir * step(p.core.prefs.seek_step_secs(), p.repeat_count);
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
            let d = p.core.prefs.seek_step_secs() * 1000;
            p.scrub(-d, false);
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
            let d = p.core.prefs.seek_step_secs() * 1000;
            p.scrub(d, false);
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
        if p.sub_style_open {
            return key_sub_style(p, &k);
        }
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
        if ch == Some('i') {
            p.toggle_stats_overlay();
            return true;
        }
        if ch == Some('r') {
            p.cycle_resize();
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
            if p.stats_overlay_open {
                p.close_stats_overlay();
                return true;
            }
            if p.next_prompt_visible && !p.controls_visible {
                p.dismiss_next_prompt();
                return true;
            }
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
            if p.stats_overlay_open {
                p.close_stats_overlay();
                return true;
            }
            if p.next_prompt_visible && !p.controls_visible {
                p.dismiss_next_prompt();
                return true;
            }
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
                    // dok traje uvod, OK preskače uvod; pred kraj epizode pokreće sledeću; inače pauza
                    if p.skip_visible {
                        p.skip_intro();
                    } else if p.next_prompt_visible {
                        p.play_next();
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

/// Nazad: izgled titlova -> lista epizoda -> kontrole -> izlaz.
fn handle_back(p: &mut Player) -> bool {
    if p.sub_style_open {
        sub_style_back(p);
        return true;
    }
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
                if p.active && !p.episodes_open && !p.sub_style_open {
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
        push_sub_style(p);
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
    g.on_dismiss_next_prompt(|| with_player(|p| p.dismiss_next_prompt()));
    g.on_close_stats_overlay(|| with_player(|p| p.close_stats_overlay()));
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
    g.on_close_sub_style(|| with_player(|p| close_sub_style(p, false)));
    g.on_sub_style_back(|| with_player(sub_style_back));
    g.on_sub_style_open_row(|i| with_player(|p| sub_style_open_row(p, i.max(0) as usize)));
    g.on_sub_style_pick(|i| with_player(|p| sub_style_pick(p, i.max(0) as usize)));
    g.on_sub_style_reset(|| with_player(sub_style_reset));
    g.on_sub_lift(|f| with_player(|p| p.set_sub_lift(f as f64)));
    g.on_format_time(|ms| format_time(ms as i64).into());
    let _ = Model::row_count(&VecModel::<i32>::default());
}
