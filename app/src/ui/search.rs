//! Pretraga (SearchPage.qml): redovi iz svih kataloga koji podržavaju pretragu + živi predlozi dok kucaš.

use crate::app::{app, App, KeyIn, K};
use crate::ui::rows::{Loaded, Owner, RowKind, RowState, Rows};
use crate::ui::{dialogs, menus, row_title};
use crate::{MainWindow, Page, SearchState, SearchSuggestion};
use lumo_core::suggest::{self, Suggestion};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::time::Duration;

pub struct Search {
    pub rows: Rows,
    /// 0 nazad, 1 polje, 2 redovi, 3 predlozi
    zone: i32,
    last_query: String,
    focus_first_result: bool,
    top_seq: i32,
    seq: i32,
    debounce: slint::Timer,
    suggest_debounce: slint::Timer,
    suggestions: Vec<Suggestion>,
    show_suggestions: bool,
    suggestion_index: i32,
    suggest_gen: u64,
    preedit: String,
    cursor_byte: i32,
    snap_query: Option<String>,
}

impl Default for Search {
    fn default() -> Self {
        Search {
            rows: Rows::new(Owner::Search),
            zone: 1,
            last_query: String::new(),
            focus_first_result: false,
            top_seq: 0,
            seq: 0,
            debounce: slint::Timer::default(),
            suggest_debounce: slint::Timer::default(),
            suggestions: Vec::new(),
            show_suggestions: false,
            suggestion_index: -1,
            suggest_gen: 0,
            preedit: String::new(),
            cursor_byte: 0,
            snap_query: None,
        }
    }
}

fn live_query(a: &App) -> String {
    let raw = a.ui().global::<SearchState>().get_query().to_string();
    let s = a.search.borrow();
    suggest::compose_text(&raw, &s.preedit, s.cursor_byte)
}

fn suggestion_models(list: &[Suggestion]) -> ModelRc<SearchSuggestion> {
    ModelRc::new(VecModel::from(
        list.iter()
            .map(|s| SearchSuggestion {
                title: s.title.clone().into(),
                meta: s.meta_label().into(),
                kind: s.kind.clone().into(),
            })
            .collect::<Vec<_>>(),
    ))
}

fn push_state(a: &App) {
    let (zone, row, top_seq, seq, show_sugg, sugg_idx) = {
        let s = a.search.borrow();
        (s.zone, s.rows.current, s.top_seq, s.seq, s.show_suggestions && !s.suggestions.is_empty(), s.suggestion_index)
    };
    let ui = a.ui();
    let g = ui.global::<SearchState>();
    g.set_zone(zone);
    g.set_row(row);
    g.set_top_seq(top_seq);
    g.set_seq(seq);
    g.set_show_suggestions(show_sugg);
    g.set_suggestion_index(sugg_idx);
}

fn push_suggestions(a: &App) {
    let ui = a.ui();
    let g = ui.global::<SearchState>();
    let list = a.search.borrow().suggestions.clone();
    g.set_suggestions(suggestion_models(&list));
    push_state(a);
}

fn hide_suggestions(a: &App) {
    {
        let mut s = a.search.borrow_mut();
        s.show_suggestions = false;
        s.suggestion_index = -1;
        if s.zone == 3 {
            s.zone = 1;
        }
    }
    push_state(a);
}

fn clear_suggestions(a: &App) {
    {
        let mut s = a.search.borrow_mut();
        s.suggest_debounce.stop();
        s.suggest_gen += 1;
        s.suggestions.clear();
        s.show_suggestions = false;
        s.suggestion_index = -1;
        if s.zone == 3 {
            s.zone = 1;
        }
    }
    push_suggestions(a);
}

fn schedule_live(a: &App) {
    let q = live_query(a);
    let trimmed = q.trim().to_string();
    if trimmed.chars().count() < 2 {
        clear_suggestions(a);
        let s = a.search.borrow();
        s.debounce.start(slint::TimerMode::SingleShot, Duration::from_millis(250), || {
            let a = app();
            let q = live_query(&a);
            search(&a, &q);
        });
        return;
    }

    // 1. Brzi predlozi uživo (220 ms debounce)
    let limit = if a.ui().global::<crate::App>().get_phone() { 5 } else { 6 };
    let gen = {
        let mut s = a.search.borrow_mut();
        s.suggest_gen += 1;
        s.suggest_gen
    };
    let q_sug = trimmed.clone();
    a.search.borrow().suggest_debounce.start(slint::TimerMode::SingleShot, Duration::from_millis(220), move || {
        let q_bg = q_sug.clone();
        std::thread::Builder::new()
            .name("lumo-suggest".into())
            .spawn(move || {
                let found = suggest::fetch(&q_bg, limit);
                let _ = slint::invoke_from_event_loop(move || {
                    let a = app();
                    if !a.in_stack(Page::Search) {
                        return;
                    }
                    let accept = {
                        let mut s = a.search.borrow_mut();
                        if s.suggest_gen != gen || (s.zone != 1 && s.zone != 3) {
                            false
                        } else {
                            s.suggestions = found;
                            s.show_suggestions = !s.suggestions.is_empty();
                            s.suggestion_index = -1;
                            if !s.show_suggestions && s.zone == 3 {
                                s.zone = 1;
                            }
                            true
                        }
                    };
                    if accept {
                        push_suggestions(&a);
                    }
                });
            })
            .ok();
    });

    // 2. Puna pretraga po katalozima (650 ms debounce)
    a.search.borrow().debounce.start(slint::TimerMode::SingleShot, Duration::from_millis(650), || {
        let a = app();
        let q = live_query(&a);
        search(&a, &q);
    });
}

fn pick_suggestion(a: &App, idx: usize) {
    let title = {
        let s = a.search.borrow();
        match s.suggestions.get(idx) {
            Some(it) => it.title.clone(),
            None => return,
        }
    };
    {
        let mut s = a.search.borrow_mut();
        s.debounce.stop();
        s.suggest_debounce.stop();
        s.suggest_gen += 1;
        s.preedit.clear();
        s.cursor_byte = 0;
        s.suggestions.clear();
        s.show_suggestions = false;
        s.suggestion_index = -1;
        s.focus_first_result = true;
        s.zone = 2;
    }
    let ui = a.ui();
    let g = ui.global::<SearchState>();
    g.set_suggestions(ModelRc::new(VecModel::<SearchSuggestion>::default()));
    g.set_show_suggestions(false);
    g.set_query(title.clone().into());
    search(a, &title);
    {
        let mut s = a.search.borrow_mut();
        if s.rows.focus_first() {
            s.zone = 2;
            s.focus_first_result = false;
        }
    }
    push_state(a);
}

pub fn bind(ui: &MainWindow) {
    let g = ui.global::<SearchState>();
    g.set_rows(app().search.borrow().rows.model_rc());
    g.on_edited(|_| {
        let a = app();
        // Ako je fokus već prebačen u listu predloga (npr. IME završio preedit pri gubitku fokusa),
        // ne briši i ne resetuj predloge.
        if a.search.borrow().zone == 3 {
            return;
        }
        schedule_live(&a);
    });
    g.on_preedit_changed(|pre, cur| {
        let a = app();
        let changed = {
            let Ok(mut s) = a.search.try_borrow_mut() else { return };
            let ps = pre.to_string();
            let diff = s.preedit != ps || s.cursor_byte != cur;
            s.preedit = ps;
            s.cursor_byte = cur;
            if s.zone == 3 {
                return;
            }
            diff
        };
        if changed {
            schedule_live(&a);
        }
    });
    g.on_snapshot_input(|txt, pre, cur| {
        let a = app();
        let full = suggest::compose_text(&txt, &pre, cur);
        a.search.borrow_mut().snap_query = Some(full);
    });
    g.on_accepted(|| {
        let a = app();
        let q = {
            let mut s = a.search.borrow_mut();
            s.debounce.stop();
            s.suggest_debounce.stop();
            s.suggest_gen += 1;
            s.suggestions.clear();
            s.show_suggestions = false;
            s.suggestion_index = -1;
            s.focus_first_result = true;
            s.snap_query.take()
        }
        .unwrap_or_else(|| live_query(&a));
        a.search.borrow_mut().preedit.clear();
        a.ui().global::<SearchState>().set_query(q.clone().into());
        search(&a, &q);
        {
            let mut s = a.search.borrow_mut();
            if s.rows.focus_first() {
                s.zone = 2;
                s.focus_first_result = false;
            }
        }
        push_state(&a);
    });
    g.on_clear_query(|| {
        let a = app();
        {
            let mut s = a.search.borrow_mut();
            s.debounce.stop();
            s.preedit.clear();
            s.cursor_byte = 0;
            s.snap_query = None;
            s.last_query.clear();
            s.rows.clear();
            s.zone = 1;
        }
        a.ui().global::<SearchState>().set_query("".into());
        a.ui().global::<SearchState>().set_empty_text("".into());
        clear_suggestions(&a);
    });
    g.on_focus_field(|| {
        let a = app();
        let raw = a.ui().global::<SearchState>().get_query().to_string();
        let ok = {
            let Ok(mut s) = a.search.try_borrow_mut() else { return };
            if s.zone != 1 {
                s.zone = 1;
                s.suggestion_index = -1;
            }
            let full = suggest::compose_text(&raw, &s.preedit, s.cursor_byte);
            if !s.suggestions.is_empty() && full.trim().chars().count() >= 2 {
                s.show_suggestions = true;
            }
            true
        };
        if ok {
            push_state(&a);
        }
    });
    g.on_pick_suggestion(|i| {
        let a = app();
        pick_suggestion(&a, i.max(0) as usize);
    });
    g.on_hover_suggestion(|i| {
        let a = app();
        let Ok(mut s) = a.search.try_borrow_mut() else { return };
        if s.show_suggestions && (i as usize) < s.suggestions.len() {
            s.suggestion_index = i;
        }
    });
    g.on_dismiss_suggestions(|| {
        let a = app();
        hide_suggestions(&a);
    });
    g.on_back(|| app().back());
    g.on_open(|i, j| {
        let a = app();
        {
            let mut s = a.search.borrow_mut();
            s.show_suggestions = false;
            s.suggestion_index = -1;
            s.rows.set_focus(i as usize, j as usize);
            s.zone = 2;
        }
        push_state(&a);
        open_item(&a, i as usize, j as usize);
    });
    g.on_menu(|i, j| {
        let a = app();
        {
            let mut s = a.search.borrow_mut();
            s.show_suggestions = false;
            s.suggestion_index = -1;
            s.rows.set_focus(i as usize, j as usize);
            s.zone = 2;
        }
        push_state(&a);
        item_menu(&a, i as usize, j as usize);
    });
    g.on_scrolled(|i, x| app().search.borrow_mut().rows.scrolled(i as usize, x));
}

pub fn open(a: &App) {
    {
        let mut s = a.search.borrow_mut();
        s.zone = 1;
        s.seq += 1;
        s.show_suggestions = false;
        s.suggestion_index = -1;
    }
    a.push(Page::Search);
    let q = live_query(a);
    if q.trim().chars().count() >= 2 && a.search.borrow().rows.count() == 0 {
        search(a, &q);
    }
    push_state(a);
}

pub fn closed(a: &App) {
    if a.in_stack(Page::Search) {
        return;
    }
    {
        let mut s = a.search.borrow_mut();
        s.debounce.stop();
        s.suggest_debounce.stop();
        s.suggest_gen += 1;
        s.suggestions.clear();
        s.show_suggestions = false;
        s.suggestion_index = -1;
        s.preedit.clear();
        s.cursor_byte = 0;
        s.snap_query = None;
        s.rows.clear();
        s.last_query.clear();
        s.focus_first_result = false;
    }
    if let Some(ui) = a.ui.upgrade() {
        let g = ui.global::<SearchState>();
        g.set_empty_text("".into());
        g.set_suggestions(ModelRc::new(VecModel::<SearchSuggestion>::default()));
        g.set_show_suggestions(false);
    }
}

fn search_rows(a: &App, q: &str) -> Vec<RowState> {
    let mut rows = vec![];
    for ad in a.core.store.all().iter() {
        for (i, c) in ad.manifest.catalogs.iter().enumerate() {
            if !c.supports("search") {
                continue;
            }
            if c.extras.iter().any(|e| e.is_required && e.name != "search") {
                continue;
            }
            rows.push(RowState::new(
                format!("{}|{}|{}", ad.transport_url, i, q),
                row_title(c),
                RowKind::Catalog {
                    addon: ad.transport_url.clone(),
                    cat: i,
                    extra: vec![("search".into(), q.to_string())],
                    base: ad.base.clone(),
                    paged: c.supports("skip"),
                },
            ));
        }
    }
    rows
}

fn search(a: &App, raw: &str) {
    let q = raw.trim().to_string();
    if q == a.search.borrow().last_query {
        return;
    }
    a.search.borrow_mut().last_query = q.clone();
    let ui = a.ui();
    let g = ui.global::<SearchState>();
    g.set_empty_text("".into());
    if q.chars().count() < 2 {
        a.search.borrow_mut().rows.clear();
        return;
    }
    let rows = search_rows(a, &q);
    let n = rows.len();
    {
        let mut s = a.search.borrow_mut();
        s.rows.set_rows(rows);
        for i in 0..n {
            s.rows.load(i, false);
        }
        if s.zone == 2 && !s.focus_first_result {
            s.zone = 1;
        }
    }
    if n == 0 {
        g.set_empty_text(lumo_core::i18n::tr("No installed addon supports search.", "Nijedan instalirani addon ne podržava pretragu.").into());
    }
    push_state(a);
}

pub fn row_loaded(a: &App, res: Loaded) {
    match res {
        Loaded::Nothing => {}
        Loaded::First(_i) => {
            let mut s = a.search.borrow_mut();
            if s.focus_first_result {
                s.focus_first_result = false;
                if s.rows.focus_first() {
                    s.zone = 2;
                }
            }
        }
        Loaded::Emptied(key) => {
            let lost = a.search.borrow_mut().rows.remove_key(&key);
            if lost {
                let mut s = a.search.borrow_mut();
                if !s.rows.focus_first() {
                    s.zone = 1;
                }
            }
            if a.search.borrow().rows.count() == 0 {
                let q = a.search.borrow().last_query.clone();
                let txt = if lumo_core::i18n::is_sr() { format!("Nema rezultata za „{q}“.") } else { format!("No results for \"{q}\".") };
                a.ui().global::<SearchState>().set_empty_text(txt.into());
            }
        }
    }
    push_state(a);
}

pub fn rev_changed(a: &App) {
    a.search.borrow().rows.redeco();
}

fn item(a: &App, i: usize, j: usize) -> Option<(crate::ui::PItem, String)> {
    let s = a.search.borrow();
    let r = s.rows.rows.get(i)?;
    Some((r.items.get(j)?.clone(), r.kind.base().to_string()))
}

fn open_item(a: &App, i: usize, j: usize) {
    if let Some((m, base)) = item(a, i, j) {
        crate::ui::detail::open(a, &m, &base, "");
    }
}

fn item_menu(a: &App, i: usize, j: usize) {
    let Some((m, base)) = item(a, i, j) else { return };
    let (m2, b2) = (m.clone(), base.clone());
    let opts: Vec<(String, dialogs::Action)> = vec![
        (lumo_core::i18n::tr("Open", "Otvori").into(), Box::new(move || crate::ui::detail::open(&app(), &m2, &b2, ""))),
        menus::watchlist_option(&m, &base, None),
        menus::watched_option(&m, &base, None),
    ];
    dialogs::menu(&m.name, opts);
}

pub fn key(a: &App, k: KeyIn) -> bool {
    let zone = a.search.borrow().zone;
    match zone {
        0 => match k.k {
            K::Right => a.search.borrow_mut().zone = 1,
            K::Down => {
                let mut s = a.search.borrow_mut();
                if s.show_suggestions && !s.suggestions.is_empty() {
                    s.zone = 3;
                    s.suggestion_index = 0;
                } else if s.rows.focus_first() {
                    s.zone = 2;
                }
            }
            K::Ok | K::Space => {
                a.back();
                return true;
            }
            _ => return false,
        },
        1 => match k.k {
            K::Down => {
                let sync_query = {
                    let mut s = a.search.borrow_mut();
                    let snap = s.snap_query.take();
                    if s.show_suggestions && !s.suggestions.is_empty() {
                        s.zone = 3;
                        s.suggestion_index = 0;
                        s.preedit.clear();
                        snap
                    } else if s.rows.focus_first() {
                        s.zone = 2;
                        None
                    } else {
                        None
                    }
                };
                if let Some(q) = sync_query {
                    if !q.is_empty() && a.ui().global::<SearchState>().get_query().as_str() != q {
                        a.ui().global::<SearchState>().set_query(q.into());
                    }
                }
            }
            K::Left => {
                let mut s = a.search.borrow_mut();
                s.show_suggestions = false;
                s.suggestion_index = -1;
                s.zone = 0;
            }
            K::Back => {
                if a.search.borrow().show_suggestions {
                    hide_suggestions(a);
                    return true;
                }
                return false;
            }
            K::Up => {}
            _ => return false,
        },
        3 => match k.k {
            K::Up => {
                let mut s = a.search.borrow_mut();
                if s.suggestion_index > 0 {
                    s.suggestion_index -= 1;
                } else {
                    s.zone = 1;
                    s.suggestion_index = -1;
                }
            }
            K::Down => {
                let mut s = a.search.borrow_mut();
                let n = s.suggestions.len() as i32;
                if s.suggestion_index + 1 < n {
                    s.suggestion_index += 1;
                } else if s.rows.focus_first() {
                    s.show_suggestions = false;
                    s.suggestion_index = -1;
                    s.zone = 2;
                }
            }
            K::Ok | K::Space => {
                let idx = a.search.borrow().suggestion_index;
                if idx >= 0 {
                    pick_suggestion(a, idx as usize);
                }
                return true;
            }
            K::Back => {
                hide_suggestions(a);
                return true;
            }
            K::Left => {
                let mut s = a.search.borrow_mut();
                s.show_suggestions = false;
                s.suggestion_index = -1;
                s.zone = 0;
            }
            _ => return false,
        },
        _ => {
            if !a.search.borrow().rows.has_focus_row() && matches!(k.k, K::Left | K::Right | K::Up | K::Down) {
                let mut s = a.search.borrow_mut();
                if !s.rows.focus_first() {
                    s.zone = 1;
                }
            } else {
                match k.k {
                    K::Left | K::Right => a.search.borrow_mut().rows.move_col(if k.k == K::Left { -1 } else { 1 }),
                    K::Up => {
                        let mut s = a.search.borrow_mut();
                        if !s.rows.move_up() {
                            s.zone = 1;
                            s.top_seq += 1;
                        }
                    }
                    K::Down => {
                        a.search.borrow_mut().rows.move_down();
                    }
                    K::Ok => {
                        let f = a.search.borrow().rows.focused();
                        if let Some((i, j)) = f {
                            open_item(a, i, j);
                        }
                        return true;
                    }
                    K::Menu => {
                        let f = a.search.borrow().rows.focused();
                        if let Some((i, j)) = f {
                            item_menu(a, i, j);
                        }
                        return true;
                    }
                    _ => return false,
                }
            }
        }
    }
    push_state(a);
    true
}
