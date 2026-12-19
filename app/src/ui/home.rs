//! Početni ekran (HomePage.qml): navigacija, redovi kataloga, Nastavi gledanje, Moja lista.

use crate::app::{app, spawn, App, KeyIn, K};
use crate::ui::rows::{Loaded, Owner, RowKind, RowState, Rows};
use crate::ui::{dialogs, menus, row_title, PItem};
use crate::{HomeState, MainWindow, Page};
use slint::ComponentHandle;

pub struct Home {
    pub rows: Rows,
    zone: i32,
    nav: i32,
    built_for_change: Option<u64>,
    built_for_watchlist: u64,
    initial_focus_done: bool,
    top_seq: i32,
}

impl Default for Home {
    fn default() -> Self {
        Home { rows: Rows::new(Owner::Home), zone: 1, nav: 0, built_for_change: None, built_for_watchlist: 0, initial_focus_done: false, top_seq: 0 }
    }
}

fn push_state(a: &App) {
    let ui = a.ui();
    let g = ui.global::<HomeState>();
    let h = a.home.borrow();
    g.set_zone(h.zone);
    g.set_nav(h.nav);
    g.set_row(h.rows.current);
    g.set_top_seq(h.top_seq);
}

fn set_busy(a: &App, busy: bool) {
    a.ui().global::<HomeState>().set_busy(busy);
}

fn set_empty(a: &App, text: &str) {
    a.ui().global::<HomeState>().set_empty_text(text.into());
}

pub fn bind(ui: &MainWindow) {
    let g = ui.global::<HomeState>();
    g.set_rows(app().home.borrow().rows.model_rc());
    g.on_nav_click(|i| nav_click(&app(), i));
    g.on_open(|i, j| {
        let a = app();
        a.home.borrow_mut().rows.set_focus(i as usize, j as usize);
        {
            let mut h = a.home.borrow_mut();
            h.zone = 1;
        }
        push_state(&a);
        open_item(&a, i as usize, j as usize);
    });
    g.on_menu(|i, j| {
        let a = app();
        a.home.borrow_mut().rows.set_focus(i as usize, j as usize);
        a.home.borrow_mut().zone = 1;
        push_state(&a);
        poster_menu(&a, i as usize, j as usize);
    });
    g.on_remove(|i, j| quick_remove(&app(), i as usize, j as usize));
    g.on_scrolled(|i, x| {
        let a = app();
        a.home.borrow_mut().rows.scrolled(i as usize, x);
    });
}

fn nav_click(a: &App, i: i32) {
    match i {
        0 => crate::ui::search::open(a),
        1 => crate::ui::discover::open(a),
        2 => crate::ui::library::open(a),
        3 => crate::ui::settings::open(a),
        _ => {}
    }
}

// --- izgradnja ---------------------------------------------------------------------------------

pub fn build(a: &App) {
    set_empty(a, "");
    if a.core.store.all().is_empty() {
        set_busy(a, true);
        let core = a.core.clone();
        spawn(lumo_core::pool::bg(), move || core.ensure_home(), |_| {
            let a = app();
            set_busy(&a, false);
            build_rows(&a);
        });
        return;
    }
    build_rows(a);
    // Postojeća instalacija: Torrentio se dodaje u pozadini (bez interneta ne blokira ekran).
    let core = a.core.clone();
    spawn(lumo_core::pool::bg(), move || core.ensure_home(), |changed| {
        if changed {
            build_rows(&app());
        }
    });
}

fn catalog_rows(a: &App) -> Vec<RowState> {
    let mut rows = vec![];
    for ad in a.core.store.all().iter() {
        for (i, c) in ad.manifest.catalogs.iter().enumerate() {
            if c.requires_extra() {
                continue;
            }
            rows.push(RowState::new(
                format!("{}|{}", ad.transport_url, i),
                row_title(c),
                RowKind::Catalog { addon: ad.transport_url.clone(), cat: i, extra: vec![], base: ad.base.clone(), paged: c.supports("skip") },
            ));
        }
    }
    rows
}

fn build_rows(a: &App) {
    let rows = catalog_rows(a);
    let n = rows.len();
    {
        let mut h = a.home.borrow_mut();
        h.built_for_change = Some(a.core.addons_change_count());
        h.rows.set_rows(rows);
        for i in 0..n {
            h.rows.load(i, false);
        }
        h.initial_focus_done = false;
    }
    refresh_continue(a);
    refresh_watchlist(a);
    let count = a.home.borrow().rows.count();
    if count == 0 {
        set_empty(
            a,
            if a.core.store.all().is_empty() {
                lumo_core::i18n::tr(
                    "No addons installed.\nCheck your internet connection or add addons in Settings → Addons.",
                    "Nema instaliranih addona.\nProveri internet vezu ili dodaj addone u Podešavanja → Addoni.",
                )
            } else {
                lumo_core::i18n::tr(
                    "Installed addons have no catalogs.\nAdd Cinemeta or another catalog addon.",
                    "Instalirani addoni nemaju kataloge.\nDodaj Cinemeta ili drugi addon sa katalozima.",
                )
            },
        );
    } else {
        set_empty(a, "");
    }
    // manifesti addona se osvežavaju jednom, 5 s posle pokretanja
    if !a.core.refreshed_manifests.swap(true, std::sync::atomic::Ordering::SeqCst) {
        let core = a.core.clone();
        spawn(
            lumo_core::pool::bg(),
            move || {
                std::thread::sleep(std::time::Duration::from_secs(5));
                core.store.refresh_manifests()
            },
            |_| {},
        );
    }
    push_state(a);
}

fn continue_items(a: &App) -> Vec<PItem> {
    a.core
        .library
        .continue_watching()
        .iter()
        .map(|e| PItem {
            id: e.meta_id.clone(),
            type_: e.type_.clone(),
            name: e.name.clone(),
            poster: e.poster.clone().unwrap_or_default(),
            shape: "poster".into(),
            background: String::new(),
            progress: e.fraction(),
            source: String::new(),
        })
        .collect()
}

pub fn watchlist_items(a: &App) -> Vec<PItem> {
    a.core
        .watchlist
        .all()
        .into_iter()
        .map(|i| PItem {
            id: i.id,
            type_: i.type_,
            name: i.name,
            poster: i.poster.unwrap_or_default(),
            shape: "poster".into(),
            background: i.background.unwrap_or_default(),
            progress: -1.0,
            source: i.source.unwrap_or_default(),
        })
        .collect()
}

fn refresh_special(a: &App, key: &str, title: &str, kind: RowKind, items: Vec<PItem>, at: impl Fn(&Rows) -> usize) {
    let mut lost_focus = false;
    {
        let mut h = a.home.borrow_mut();
        let idx = h.rows.index_of(key);
        if items.is_empty() {
            if idx.is_some() {
                lost_focus = h.rows.remove_key(key);
            }
        } else if let Some(i) = idx {
            h.rows.set_items(i, items);
        } else {
            let pos = at(&h.rows);
            let mut r = RowState::new(key.into(), title.into(), kind);
            r.loaded = true;
            h.rows.insert_row(pos, r);
            h.rows.set_items(pos, items);
            drop(h);
            set_empty(a, "");
            focus_first_card(a);
        }
    }
    if lost_focus {
        refocus_after_removal(a);
    }
    push_state(a);
}

fn refresh_continue(a: &App) {
    let items = continue_items(a);
    refresh_special(a, "continue", lumo_core::i18n::tr("Continue watching", "Nastavi gledanje"), RowKind::Continue, items, |_| 0);
}

/// "Moja lista" odmah ispod "Nastavi gledanje" (ili na vrhu).
fn refresh_watchlist(a: &App) {
    a.home.borrow_mut().built_for_watchlist = a.core.watchlist_change_count();
    let items = watchlist_items(a);
    refresh_special(a, "watchlist", lumo_core::i18n::tr("My list", "Moja lista"), RowKind::Watchlist, items, |rows| rows.index_of("continue").map(|c| c + 1).unwrap_or(0));
}

/// Pri pokretanju fokus ide na prvi poster.
fn focus_first_card(a: &App) {
    let mut h = a.home.borrow_mut();
    if h.initial_focus_done {
        return;
    }
    if h.rows.focus_first() {
        h.initial_focus_done = true;
        h.zone = 1;
    }
}

fn refocus_after_removal(a: &App) {
    let mut h = a.home.borrow_mut();
    if h.zone == 1 && !h.rows.focus_first() {
        h.zone = 0;
    }
}

pub fn row_loaded(a: &App, res: Loaded) {
    match res {
        Loaded::Nothing => {}
        Loaded::First(i) => {
            if i == 0 {
                focus_first_card(a);
            } else {
                let mut h = a.home.borrow_mut();
                // fokus još nije nigde (prvi red je prazan): prvi red koji ima postere
                if h.zone == 1 && !h.rows.has_focus_row() && h.initial_focus_done {
                    h.rows.focus_first();
                }
            }
        }
        Loaded::Emptied(key) => {
            let lost = a.home.borrow_mut().rows.remove_key(&key);
            if lost {
                refocus_after_removal(a);
            }
            if a.home.borrow().rows.count() == 0 {
                set_empty(
                    a,
                    lumo_core::i18n::tr(
                        "Catalogs are unavailable.\nCheck your internet connection or add a catalog addon.",
                        "Katalozi nisu dostupni.\nProveri internet ili dodaj addon sa katalozima.",
                    ),
                );
            }
            let first_has = a.home.borrow().rows.rows.first().is_some_and(|r| !r.items.is_empty());
            if first_has {
                focus_first_card(a);
            }
        }
    }
    push_state(a);
}

/// Povratak na početni ekran: novi addoni -> ponovo; inače osvežavanje napretka i liste.
pub fn activated(a: &App) {
    let built = a.home.borrow().built_for_change;
    match built {
        Some(c) if c != a.core.addons_change_count() => build(a),
        Some(_) => {
            refresh_continue(a);
            if a.home.borrow().built_for_watchlist != a.core.watchlist_change_count() {
                refresh_watchlist(a);
            }
        }
        None => {}
    }
}

/// Promene sa Stremio naloga (drugi uređaj): redovi se osvežavaju na mestu.
pub fn sync_applied(a: &App) {
    if a.home.borrow().built_for_change.is_none() || a.top() != Page::Home {
        return;
    }
    refresh_continue(a);
    if a.home.borrow().built_for_watchlist != a.core.watchlist_change_count() {
        refresh_watchlist(a);
    }
}

pub fn refresh_language(a: &App) {
    if a.home.borrow().built_for_change.is_none() {
        return;
    }
    let titles: Vec<(String, String)> = a
        .core
        .store
        .all()
        .iter()
        .flat_map(|ad| {
            ad.manifest
                .catalogs
                .iter()
                .enumerate()
                .filter(|(_, c)| !c.requires_extra())
                .map(move |(i, c)| (format!("{}|{}", ad.transport_url, i), row_title(c)))
        })
        .collect();
    let mut h = a.home.borrow_mut();
    for i in 0..h.rows.rows.len() {
        let new_title = match &h.rows.rows[i].kind {
            RowKind::Continue => Some(lumo_core::i18n::tr("Continue watching", "Nastavi gledanje").to_string()),
            RowKind::Watchlist => Some(lumo_core::i18n::tr("My list", "Moja lista").to_string()),
            RowKind::Catalog { .. } => titles.iter().find(|(k, _)| k == &h.rows.rows[i].key).map(|(_, t)| t.clone()),
        };
        if let Some(t) = new_title {
            if h.rows.rows[i].title != t {
                h.rows.rows[i].title = t;
                h.rows.refresh_row(i);
            }
        }
    }
}

pub fn rev_changed(a: &App) {
    a.home.borrow().rows.redeco();
    if a.top() == Page::Home && a.home.borrow().built_for_change.is_some() {
        refresh_continue(a);
        if a.home.borrow().built_for_watchlist != a.core.watchlist_change_count() {
            refresh_watchlist(a);
        }
    }
}

// --- akcije ------------------------------------------------------------------------------------

fn item_at(a: &App, i: usize, j: usize) -> Option<(PItem, RowKind)> {
    let h = a.home.borrow();
    let r = h.rows.rows.get(i)?;
    Some((r.items.get(j)?.clone(), r.kind.clone()))
}

fn source_for(a: &App, kind: &RowKind, m: &PItem) -> String {
    let b = kind.base();
    if !b.is_empty() {
        b.to_string()
    } else {
        a.core.wl_source(&m.id)
    }
}

fn open_item(a: &App, i: usize, j: usize) {
    let Some((m, kind)) = item_at(a, i, j) else { return };
    // Moja lista pamti addon iz kog je naslov dodat (detalji se učitavaju prvo odatle).
    let src = source_for(a, &kind, &m);
    crate::ui::detail::open(a, &m, &src, "");
}

/// X na posteru (miš): odmah iz Nastavi gledanje / sa Moje liste.
fn quick_remove(a: &App, i: usize, j: usize) {
    let Some((m, kind)) = item_at(a, i, j) else { return };
    match kind {
        RowKind::Continue => {
            a.core.library.remove(&m.id);
            refresh_continue(a);
        }
        RowKind::Watchlist => {
            a.core.watchlist.remove(&m.id, true);
            refresh_watchlist(a);
        }
        _ => {}
    }
}

fn poster_menu(a: &App, i: usize, j: usize) {
    use lumo_core::i18n::tr;
    let Some((m, kind)) = item_at(a, i, j) else { return };
    let src = source_for(a, &kind, &m);
    let mut opts: Vec<(String, dialogs::Action)> = vec![];
    {
        let (m, src) = (m.clone(), src.clone());
        opts.push((tr("Open", "Otvori").into(), Box::new(move || crate::ui::detail::open(&app(), &m, &src, ""))));
    }
    opts.push(menus::watchlist_option(&m, &src, Some(|| refresh_watchlist(&app()))));
    opts.push(menus::watched_option(&m, &src, Some(|| refresh_continue(&app()))));
    if matches!(kind, RowKind::Continue) {
        let m2 = m.clone();
        opts.push((
            tr("Remove from Continue watching", "Ukloni iz Nastavi gledanje").into(),
            Box::new(move || {
                let msg = if lumo_core::i18n::is_sr() {
                    format!("Ukloniti „{}“ iz Nastavi gledanje?", m2.name)
                } else {
                    format!("Remove \"{}\" from Continue watching?", m2.name)
                };
                let id = m2.id.clone();
                dialogs::confirm(tr("Remove", "Ukloni"), &msg, tr("Remove", "Ukloni"), move || {
                    let a = app();
                    a.core.library.remove(&id);
                    refresh_continue(&a);
                });
            }),
        ));
    }
    dialogs::menu(&m.name, opts);
}

// --- tasteri -----------------------------------------------------------------------------------

pub fn key(a: &App, k: KeyIn) -> bool {
    let zone = a.home.borrow().zone;
    if zone == 0 {
        let mut h = a.home.borrow_mut();
        match k.k {
            K::Left => h.nav = (h.nav - 1).max(0),
            K::Right => h.nav = (h.nav + 1).min(3),
            K::Down => {
                if h.rows.focus_first() {
                    h.zone = 1;
                }
            }
            K::Ok | K::Space => {
                let n = h.nav;
                drop(h);
                nav_click(a, n);
                return true;
            }
            K::Up => {}
            _ => return false,
        }
        drop(h);
        push_state(a);
        return true;
    }
    // redovi
    {
        let mut h = a.home.borrow_mut();
        if !h.rows.has_focus_row() && matches!(k.k, K::Left | K::Right | K::Up | K::Down) {
            if !h.rows.focus_first() {
                h.zone = 0;
            }
            drop(h);
            push_state(a);
            return true;
        }
    }
    match k.k {
        K::Left | K::Right => {
            a.home.borrow_mut().rows.move_col(if k.k == K::Left { -1 } else { 1 });
        }
        K::Up => {
            let mut h = a.home.borrow_mut();
            if !h.rows.move_up() {
                h.zone = 0;
                h.nav = 0;
                h.top_seq += 1;
            }
        }
        K::Down => {
            a.home.borrow_mut().rows.move_down();
        }
        K::Ok => {
            let f = a.home.borrow().rows.focused();
            if let Some((i, j)) = f {
                open_item(a, i, j);
            }
            return true;
        }
        K::Menu => {
            let f = a.home.borrow().rows.focused();
            if let Some((i, j)) = f {
                poster_menu(a, i, j);
            }
            return true;
        }
        _ => return false,
    }
    push_state(a);
    true
}
