//! Biblioteka (LibraryPage.qml): naslovi sa Moje liste u mreži postera,
//! filteri Sve / Neodgledano / U toku / Odgledano; Kalendar i Preuzimanja.

use crate::app::{app, App, KeyIn, K};
use crate::ui::dialogs::{self, Action};
use crate::ui::{home, menus, poster_of, PItem};
use crate::{LibraryState, MainWindow, Page, Poster};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::rc::Rc;

/// Redosled čipova -> filter (0 sve, 1 u toku, 2 odgledano, 3 neodgledano).
const CHIPS: [(&str, &str, i32); 4] = [
    ("All", "Sve", 0),
    ("Unwatched", "Neodgledano", 3),
    ("In progress", "U toku", 1),
    ("Watched", "Odgledano", 2),
];

pub struct Library {
    filter: i32,
    items: Vec<PItem>,
    model: Rc<VecModel<Poster>>,
    chips: Rc<VecModel<SharedString>>,
    /// 0 nazad, 1 dugmad, 2 čipovi, 3 mreža
    zone: i32,
    index: i32,
    chip_focus: i32,
    current: i32,
    top_seq: i32,
}

impl Default for Library {
    fn default() -> Self {
        Library {
            filter: 0,
            items: vec![],
            model: Rc::new(VecModel::default()),
            chips: Rc::new(VecModel::default()),
            zone: 3,
            index: 0,
            chip_focus: 0,
            current: 0,
            top_seq: 0,
        }
    }
}

fn chip_index_of(f: i32) -> i32 {
    CHIPS.iter().position(|(_, _, x)| *x == f).map(|p| p as i32).unwrap_or(0)
}

fn push(a: &App) {
    let ui = a.ui();
    let g = ui.global::<LibraryState>();
    let l = a.library.borrow();
    g.set_zone(l.zone);
    g.set_index(l.index);
    g.set_chip_focus(l.chip_focus);
    g.set_chip_selected(chip_index_of(l.filter));
    g.set_current(l.current);
    g.set_top_seq(l.top_seq);
    let n = a.core.downloads.active_count();
    let dl = lumo_core::i18n::tr("Downloads", "Preuzimanja");
    g.set_downloads_text(if n > 0 { format!("{dl} ({n})") } else { dl.into() }.into());
}

/// s_libraryItems: stavke za filter, brojevi za čipove, tekst kad je prazno.
fn refresh(a: &App) {
    let all = home::watchlist_items(a);
    let hist = a.core.library.metas_with_history();
    let done_ids: std::collections::HashSet<String> = all.iter().filter(|m| a.core.is_title_done(&m.id, &m.type_)).map(|m| m.id.clone()).collect();
    let done: Vec<PItem> = all.iter().filter(|m| done_ids.contains(&m.id)).cloned().collect();
    let progress: Vec<PItem> = all.iter().filter(|m| !done_ids.contains(&m.id) && hist.contains(&m.id)).cloned().collect();
    let unwatched: Vec<PItem> = all.iter().filter(|m| !done_ids.contains(&m.id) && !hist.contains(&m.id)).cloned().collect();
    let counts = [all.len(), progress.len(), done.len(), unwatched.len()];
    let flt = a.library.borrow().filter;
    let empty = if all.is_empty() {
        lumo_core::i18n::tr(
            "Your library is empty.\nSelect \"+ My list\" on any movie or series page\n(or right-click a poster).",
            "Biblioteka je prazna.\nNa stranici serije ili filma izaberi „+ Moja lista“\n(ili desni klik na poster).",
        )
    } else {
        match flt {
            2 => lumo_core::i18n::tr("No watched titles yet.", "Još nema odgledanih naslova."),
            1 => lumo_core::i18n::tr("Nothing in progress.", "Ništa nije započeto."),
            3 => lumo_core::i18n::tr("Everything on your list has been started or watched.", "Sve sa liste je započeto ili odgledano."),
            _ => "",
        }
    };
    let shown = match flt {
        1 => progress,
        2 => done,
        3 => unwatched,
        _ => all,
    };
    {
        let mut l = a.library.borrow_mut();
        l.model.set_vec(shown.iter().map(|it| poster_of(&a.core, it)).collect::<Vec<_>>());
        l.items = shown;
        l.chips.set_vec(
            CHIPS
                .iter()
                .map(|(en, sr, f)| SharedString::from(format!("{} ({})", lumo_core::i18n::tr(en, sr), counts[*f as usize])))
                .collect::<Vec<_>>(),
        );
        let n = l.items.len() as i32;
        l.current = l.current.min(n - 1).max(0);
        if l.zone == 3 && n == 0 {
            l.zone = 2;
            l.chip_focus = chip_index_of(l.filter);
        }
    }
    a.ui().global::<LibraryState>().set_empty_text(empty.into());
    push(a);
}

pub fn bind(ui: &MainWindow) {
    let g = ui.global::<LibraryState>();
    {
        let a = app();
        let l = a.library.borrow();
        g.set_items(ModelRc::from(l.model.clone()));
        g.set_chips(ModelRc::from(l.chips.clone()));
    }
    g.on_back(|| app().back());
    g.on_calendar(|| crate::ui::calendar::open(&app()));
    g.on_downloads(|| crate::ui::downloads::open(&app()));
    g.on_pick_chip(|i| {
        let a = app();
        {
            let mut l = a.library.borrow_mut();
            l.filter = CHIPS.get(i as usize).map(|c| c.2).unwrap_or(0);
            l.chip_focus = i;
            l.top_seq += 1;
        }
        refresh(&a);
    });
    g.on_open(|i| {
        let a = app();
        {
            let mut l = a.library.borrow_mut();
            l.current = i;
            l.zone = 3;
        }
        push(&a);
        open_item(&a, i as usize);
    });
    g.on_menu(|i| {
        let a = app();
        {
            let mut l = a.library.borrow_mut();
            l.current = i;
            l.zone = 3;
        }
        push(&a);
        item_menu(&a, i as usize);
    });
}

pub fn open(a: &App) {
    {
        let mut l = a.library.borrow_mut();
        l.zone = 3;
        l.current = 0;
        l.top_seq += 1;
    }
    a.push(Page::Library);
    refresh(a);
    let empty = a.library.borrow().items.is_empty();
    if empty {
        let mut l = a.library.borrow_mut();
        l.zone = 2;
        l.chip_focus = 0;
    }
    push(a);
}

pub fn activated(a: &App) {
    refresh(a);
}

pub fn closed(a: &App) {
    if a.in_stack(Page::Library) {
        return;
    }
    let mut l = a.library.borrow_mut();
    l.items.clear();
    l.model.set_vec(vec![]);
    l.chips.set_vec(vec![]);
}

pub fn rev_changed(a: &App) {
    if a.in_stack(Page::Library) {
        refresh(a);
    }
}

pub fn dl_changed(a: &App) {
    if a.in_stack(Page::Library) {
        push(a);
    }
}

fn item(a: &App, i: usize) -> Option<PItem> {
    a.library.borrow().items.get(i).cloned()
}

fn open_item(a: &App, i: usize) {
    if let Some(m) = item(a, i) {
        let src = a.core.wl_source(&m.id);
        crate::ui::detail::open(a, &m, &src, "");
    }
}

fn item_menu(a: &App, i: usize) {
    let Some(m) = item(a, i) else { return };
    let src = a.core.wl_source(&m.id);
    let (m2, s2) = (m.clone(), src.clone());
    let id = m.id.clone();
    let opts: Vec<(String, Action)> = vec![
        (lumo_core::i18n::tr("Open", "Otvori").into(), Box::new(move || crate::ui::detail::open(&app(), &m2, &s2, ""))),
        menus::watched_option(&m, &src, Some(|| refresh(&app()))),
        (
            lumo_core::i18n::tr("Remove from library", "Ukloni iz biblioteke").into(),
            Box::new(move || {
                let a = app();
                a.core.watchlist.remove(&id, true);
                refresh(&a);
            }),
        ),
    ];
    dialogs::menu(&m.name, opts);
}

pub fn key(a: &App, k: KeyIn) -> bool {
    let cols = a.metrics().grid_columns();
    let (zone, n) = {
        let l = a.library.borrow();
        (l.zone, l.items.len() as i32)
    };
    {
        let mut l = a.library.borrow_mut();
        match zone {
            0 => match k.k {
                K::Right => {
                    l.zone = 1;
                    l.index = 0;
                }
                K::Down => {
                    l.zone = 2;
                    l.chip_focus = chip_index_of(l.filter);
                }
                K::Ok | K::Space => {
                    drop(l);
                    a.back();
                    return true;
                }
                K::Up | K::Left => {}
                _ => return false,
            },
            1 => match k.k {
                K::Left => {
                    if l.index == 0 {
                        l.zone = 0;
                    } else {
                        l.index -= 1;
                    }
                }
                K::Right => l.index = (l.index + 1).min(1),
                K::Down => {
                    l.zone = 2;
                    l.chip_focus = chip_index_of(l.filter);
                }
                K::Ok | K::Space => {
                    let i = l.index;
                    drop(l);
                    if i == 0 {
                        crate::ui::calendar::open(a);
                    } else {
                        crate::ui::downloads::open(a);
                    }
                    return true;
                }
                K::Up => {}
                _ => return false,
            },
            2 => match k.k {
                K::Left => l.chip_focus = (l.chip_focus - 1).max(0),
                K::Right => l.chip_focus = (l.chip_focus + 1).min(CHIPS.len() as i32 - 1),
                K::Up => l.zone = 0,
                K::Down => {
                    if n > 0 {
                        l.zone = 3;
                    }
                }
                K::Ok | K::Space => {
                    let i = l.chip_focus;
                    l.filter = CHIPS[i as usize].2;
                    l.top_seq += 1;
                    drop(l);
                    refresh(a);
                    return true;
                }
                _ => return false,
            },
            _ => match k.k {
                K::Left => l.current = (l.current - 1).max(0),
                K::Right => l.current = (l.current + 1).min(n - 1).max(0),
                K::Up => {
                    if l.current < cols {
                        l.zone = 2;
                        l.chip_focus = chip_index_of(l.filter);
                    } else {
                        l.current -= cols;
                    }
                }
                K::Down => {
                    if l.current + cols < n {
                        l.current += cols;
                    } else if (l.current / cols) < (n - 1) / cols {
                        l.current = n - 1;
                    }
                }
                K::PageDown => l.current = (l.current + cols * 3).min(n - 1).max(0),
                K::PageUp => l.current = (l.current - cols * 3).max(0),
                K::Ok => {
                    let i = l.current;
                    drop(l);
                    open_item(a, i.max(0) as usize);
                    return true;
                }
                K::Menu => {
                    let i = l.current;
                    drop(l);
                    item_menu(a, i.max(0) as usize);
                    return true;
                }
                _ => return false,
            },
        }
    }
    push(a);
    true
}
