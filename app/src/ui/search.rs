//! Pretraga (SearchPage.qml): redovi iz svih kataloga koji podržavaju pretragu.

use crate::app::{app, App, KeyIn, K};
use crate::ui::rows::{Loaded, Owner, RowKind, RowState, Rows};
use crate::ui::{dialogs, menus, row_title};
use crate::{MainWindow, Page, SearchState};
use slint::ComponentHandle;
use std::time::Duration;

pub struct Search {
    pub rows: Rows,
    zone: i32,
    last_query: String,
    focus_first_result: bool,
    top_seq: i32,
    seq: i32,
    debounce: slint::Timer,
}

impl Default for Search {
    fn default() -> Self {
        Search { rows: Rows::new(Owner::Search), zone: 1, last_query: String::new(), focus_first_result: false, top_seq: 0, seq: 0, debounce: slint::Timer::default() }
    }
}

fn push_state(a: &App) {
    let ui = a.ui();
    let g = ui.global::<SearchState>();
    let s = a.search.borrow();
    g.set_zone(s.zone);
    g.set_row(s.rows.current);
    g.set_top_seq(s.top_seq);
    g.set_seq(s.seq);
}

pub fn bind(ui: &MainWindow) {
    let g = ui.global::<SearchState>();
    g.set_rows(app().search.borrow().rows.model_rc());
    g.on_edited(|_| {
        let a = app();
        let s = a.search.borrow();
        s.debounce.start(slint::TimerMode::SingleShot, Duration::from_millis(700), || {
            let a = app();
            let q = a.ui().global::<SearchState>().get_query().to_string();
            search(&a, &q);
        });
    });
    g.on_accepted(|| {
        let a = app();
        a.search.borrow().debounce.stop();
        a.search.borrow_mut().focus_first_result = true;
        let q = a.ui().global::<SearchState>().get_query().to_string();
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
    g.on_back(|| app().back());
    g.on_open(|i, j| {
        let a = app();
        {
            let mut s = a.search.borrow_mut();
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
    }
    a.push(Page::Search);
    let q = a.ui().global::<SearchState>().get_query().to_string();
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
        s.rows.clear();
        s.last_query.clear();
        s.focus_first_result = false;
    }
    if let Some(ui) = a.ui.upgrade() {
        ui.global::<SearchState>().set_empty_text("".into());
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
        if s.zone == 2 {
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
        Loaded::First(i) => {
            let mut s = a.search.borrow_mut();
            if i == 0 && s.focus_first_result {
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
                if s.rows.focus_first() {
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
                let mut s = a.search.borrow_mut();
                if s.rows.focus_first() {
                    s.zone = 2;
                }
            }
            K::Up => {}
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
