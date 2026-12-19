//! Istraži (DiscoverPage.qml): tip (Serije / Filmovi…) -> katalog addona (Popularno, Novo…) ->
//! žanr ili godina; rezultati u mreži postera, sledeće strane se učitavaju same.

use crate::app::{app, spawn, App, KeyIn, K};
use crate::ui::dialogs::{self, Action};
use crate::ui::{catalog_name, menus, poster_of, type_label, type_order, PItem};
use crate::{DiscoverState, MainWindow, Page, Poster};
use lumo_core::genres::genre_label;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

static REQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
struct Cat {
    addon: String,
    catalog: usize,
    base: String,
    name: String,
    paged: bool,
    genres: Vec<(String, String)>,
    genre_required: bool,
    years: bool,
}

#[derive(Clone)]
struct TypeDef {
    label: String,
    catalogs: Vec<Cat>,
}

pub struct Discover {
    types: Vec<TypeDef>,
    type_idx: usize,
    cat_idx: usize,
    genre: String,
    loading: bool,
    has_more: bool,
    skip: usize,
    req: u64,
    message: String,
    items: Vec<PItem>,
    model: Rc<VecModel<Poster>>,
    types_model: Rc<VecModel<SharedString>>,
    cats_model: Rc<VecModel<SharedString>>,
    genres_model: Rc<VecModel<SharedString>>,
    /// 0 nazad, 1 tipovi, 2 katalozi, 3 žanrovi, 4 mreža
    zone: i32,
    chip_focus: i32,
    current: i32,
    top_seq: i32,
}

impl Default for Discover {
    fn default() -> Self {
        Discover {
            types: vec![],
            type_idx: 0,
            cat_idx: 0,
            genre: String::new(),
            loading: false,
            has_more: true,
            skip: 0,
            req: 0,
            message: String::new(),
            items: vec![],
            model: Rc::new(VecModel::default()),
            types_model: Rc::new(VecModel::default()),
            cats_model: Rc::new(VecModel::default()),
            genres_model: Rc::new(VecModel::default()),
            zone: 1,
            chip_focus: 0,
            current: 0,
            top_seq: 0,
        }
    }
}

impl Discover {
    fn cur_cat(&self) -> Option<&Cat> {
        let t = self.types.get(self.type_idx.min(self.types.len().saturating_sub(1)))?;
        t.catalogs.get(self.cat_idx.min(t.catalogs.len().saturating_sub(1)))
    }
    /// Izbor žanra za ovaj katalog, sa "Svi" kad žanr nije obavezan.
    fn genre_options(&self) -> Vec<(String, String)> {
        let Some(c) = self.cur_cat() else { return vec![] };
        if c.genres.is_empty() {
            return vec![];
        }
        let mut out = vec![];
        if !c.genre_required {
            out.push((
                String::new(),
                if c.years {
                    lumo_core::i18n::tr("All years", "Sve godine")
                } else {
                    lumo_core::i18n::tr("All genres", "Svi žanrovi")
                }
                .into(),
            ));
        }
        out.extend(c.genres.iter().cloned());
        out
    }
    fn genre_idx(&self) -> i32 {
        self.genre_options().iter().position(|(v, _)| *v == self.genre).map(|p| p as i32).unwrap_or(-1)
    }
    /// Žanr koji važi za trenutni katalog (obavezan žanr: prvi izbor, npr. najnovija godina).
    fn default_genre(&self, wanted: &str) -> String {
        let Some(c) = self.cur_cat() else { return String::new() };
        if c.genres.is_empty() {
            return String::new();
        }
        if c.genres.iter().any(|(v, _)| v == wanted) {
            return wanted.to_string();
        }
        if c.genre_required {
            c.genres[0].0.clone()
        } else {
            String::new()
        }
    }
    fn sync_models(&self) {
        let t = self.types.get(self.type_idx);
        self.cats_model.set_vec(t.map(|t| t.catalogs.iter().map(|c| SharedString::from(c.name.as_str())).collect::<Vec<_>>()).unwrap_or_default());
        self.genres_model.set_vec(self.genre_options().into_iter().map(|(_, l)| SharedString::from(l)).collect::<Vec<_>>());
    }
}

/// s_discover: tipovi -> katalozi koji se mogu istraživati.
fn build_types(a: &App) -> Vec<TypeDef> {
    let mut by_type: indexmap::IndexMap<String, Vec<Cat>> = indexmap::IndexMap::new();
    let mut addons_of: std::collections::HashMap<String, std::collections::HashSet<String>> = Default::default();
    for ad in a.core.store.all().iter() {
        for (i, c) in ad.manifest.catalogs.iter().enumerate() {
            if !c.discoverable() {
                continue;
            }
            let g = c.genre_extra();
            let opts: Vec<String> = g.map(|g| g.options.iter().filter(|o| !o.is_empty()).cloned().collect()).unwrap_or_default();
            let years = !opts.is_empty() && opts.iter().all(|o| o.len() == 4 && o.chars().all(|c| c.is_ascii_digit()));
            by_type.entry(c.type_.clone()).or_default().push(Cat {
                addon: ad.transport_url.clone(),
                catalog: i,
                base: ad.base.clone(),
                name: format!("{}\u{1}{}", catalog_name(c), ad.name()),
                paged: c.supports("skip"),
                genres: opts.iter().map(|o| (o.clone(), genre_label(o))).collect(),
                genre_required: g.is_some_and(|g| g.is_required),
                years,
            });
            addons_of.entry(c.type_.clone()).or_default().insert(ad.transport_url.clone());
        }
    }
    let mut keys: Vec<String> = by_type.keys().cloned().collect();
    keys.sort_by_key(|t| type_order(t));
    keys.into_iter()
        .map(|t| {
            let multi = addons_of.get(&t).map(|s| s.len() > 1).unwrap_or(false);
            let cats = by_type[&t]
                .iter()
                .map(|c| {
                    let mut c = c.clone();
                    let (n, an) = c.name.split_once('\u{1}').map(|(a, b)| (a.to_string(), b.to_string())).unwrap_or((c.name.clone(), String::new()));
                    // isti nazivi kataloga iz više addona
                    c.name = if multi { format!("{n} · {an}") } else { n };
                    c
                })
                .collect();
            TypeDef { label: type_label(&t), catalogs: cats }
        })
        .collect()
}

fn push(a: &App) {
    let ui = a.ui();
    let g = ui.global::<DiscoverState>();
    let d = a.discover.borrow();
    g.set_type_selected(d.type_idx as i32);
    g.set_catalog_selected(d.cat_idx as i32);
    g.set_genre_selected(d.genre_idx());
    g.set_loading(d.loading);
    g.set_message(d.message.as_str().into());
    g.set_zone(d.zone);
    g.set_chip_focus(d.chip_focus);
    g.set_current(d.current);
    g.set_top_seq(d.top_seq);
}

pub fn bind(ui: &MainWindow) {
    let g = ui.global::<DiscoverState>();
    {
        let a = app();
        let d = a.discover.borrow();
        g.set_items(ModelRc::from(d.model.clone()));
        g.set_types(ModelRc::from(d.types_model.clone()));
        g.set_catalogs(ModelRc::from(d.cats_model.clone()));
        g.set_genres(ModelRc::from(d.genres_model.clone()));
    }
    g.on_back(|| app().back());
    g.on_pick_type(|i| select_type(&app(), i.max(0) as usize));
    g.on_pick_catalog(|i| select_catalog(&app(), i.max(0) as usize));
    g.on_pick_genre(|i| {
        let a = app();
        let v = a.discover.borrow().genre_options().get(i.max(0) as usize).map(|x| x.0.clone());
        if let Some(v) = v {
            select_genre(&a, &v);
        }
    });
    g.on_open(|i| {
        let a = app();
        {
            let mut d = a.discover.borrow_mut();
            d.current = i;
            d.zone = 4;
        }
        push(&a);
        open_item(&a, i as usize);
    });
    g.on_menu(|i| {
        let a = app();
        {
            let mut d = a.discover.borrow_mut();
            d.current = i;
            d.zone = 4;
        }
        push(&a);
        item_menu(&a, i as usize);
    });
    g.on_scrolled(|y, max| {
        let a = app();
        let cell_h = a.metrics().poster_h() + a.metrics().dp(40.0);
        if max > 0.0 && y >= max - cell_h * 2.0 {
            load(&a, true);
        }
    });
}

pub fn open(a: &App) {
    let types = build_types(a);
    {
        let mut d = a.discover.borrow_mut();
        d.types_model.set_vec(types.iter().map(|t| SharedString::from(t.label.as_str())).collect::<Vec<_>>());
        d.types = types;
        d.type_idx = 0;
        d.cat_idx = 0;
        let g = d.default_genre("");
        d.genre = g;
        d.zone = if d.types.is_empty() { 0 } else { 1 };
        d.chip_focus = 0;
        d.current = 0;
        d.sync_models();
    }
    a.push(Page::Discover);
    reload(a);
}

pub fn closed(a: &App) {
    if a.in_stack(Page::Discover) {
        return;
    }
    let mut d = a.discover.borrow_mut();
    d.req = REQ.fetch_add(1, Ordering::SeqCst);
    d.loading = false;
    d.items.clear();
    d.types.clear();
    d.model.set_vec(vec![]);
    d.types_model.set_vec(vec![]);
    d.cats_model.set_vec(vec![]);
    d.genres_model.set_vec(vec![]);
    d.message.clear();
}

fn select_type(a: &App, i: usize) {
    {
        let mut d = a.discover.borrow_mut();
        if i == d.type_idx {
            return;
        }
        d.type_idx = i;
        d.cat_idx = 0;
        let cur = d.genre.clone();
        d.genre = d.default_genre(&cur);
        d.sync_models();
    }
    reload(a);
}

fn select_catalog(a: &App, i: usize) {
    {
        let mut d = a.discover.borrow_mut();
        if i == d.cat_idx {
            return;
        }
        d.cat_idx = i;
        let cur = d.genre.clone();
        d.genre = d.default_genre(&cur);
        d.sync_models();
    }
    reload(a);
}

fn select_genre(a: &App, v: &str) {
    {
        let mut d = a.discover.borrow_mut();
        if v == d.genre {
            return;
        }
        d.genre = v.to_string();
    }
    reload(a);
}

fn reload(a: &App) {
    {
        let mut d = a.discover.borrow_mut();
        d.req = REQ.fetch_add(1, Ordering::SeqCst);
        d.items.clear();
        d.model.set_vec(vec![]);
        d.skip = 0;
        d.has_more = true;
        d.loading = false;
        d.current = 0;
        d.top_seq += 1;
        d.message = if d.types.is_empty() {
            lumo_core::i18n::tr(
                "No installed addon has a discoverable catalog.\nAdd Cinemeta or another catalog addon.",
                "Nijedan instaliran addon nema katalog za istraživanje.\nDodaj Cinemeta ili drugi addon sa katalozima.",
            )
            .into()
        } else {
            String::new()
        };
    }
    load(a, false);
    push(a);
}

fn load(a: &App, more: bool) {
    let (c, extra, skip, my) = {
        let mut d = a.discover.borrow_mut();
        let Some(c) = d.cur_cat().cloned() else { return };
        if d.loading {
            return;
        }
        if more && (!d.has_more || !c.paged || d.items.is_empty()) {
            return;
        }
        d.loading = true;
        let mut extra: Vec<(String, String)> = vec![];
        if !d.genre.is_empty() {
            extra.push(("genre".into(), d.genre.clone()));
        }
        (c, extra, if more { d.skip } else { 0 }, d.req)
    };
    let core = a.core.clone();
    spawn(
        lumo_core::pool::net(),
        move || {
            let Some(ad) = core.addon_by_url(&c.addon) else { return Err(()) };
            let Some(cat) = ad.manifest.catalogs.get(c.catalog) else { return Err(()) };
            let mut ex = extra;
            if skip > 0 {
                ex.push(("skip".into(), skip.to_string()));
            }
            lumo_core::addon::api::catalog(&ad, cat, &ex).map(|v| v.iter().map(PItem::from_preview).collect::<Vec<_>>()).map_err(|_| ())
        },
        move |res| {
            let a = app();
            {
                let mut d = a.discover.borrow_mut();
                if d.req != my {
                    return;
                }
                d.loading = false;
                match res {
                    Err(()) => {
                        d.has_more = false;
                        if d.items.is_empty() {
                            d.message = lumo_core::i18n::tr(
                                "Catalog is currently unavailable.\nCheck your internet connection or pick another catalog.",
                                "Katalog trenutno nije dostupan.\nProveri internet ili izaberi drugi katalog.",
                            )
                            .into();
                        }
                    }
                    Ok(arr) => {
                        d.skip += arr.len();
                        if arr.is_empty() {
                            d.has_more = false;
                            if d.items.is_empty() {
                                d.message = lumo_core::i18n::tr("No titles found for this selection.", "Nema naslova za ovaj izbor.").into();
                            }
                        } else {
                            let mut seen: std::collections::HashSet<String> = d.items.iter().map(|x| x.id.clone()).collect();
                            let mut fresh = 0;
                            for mut m in arr {
                                if !seen.insert(m.id.clone()) {
                                    continue;
                                }
                                m.shape = "poster".into(); // mreža je za postere
                                d.model.push(poster_of(&a.core, &m));
                                d.items.push(m);
                                fresh += 1;
                            }
                            if fresh == 0 {
                                d.has_more = false;
                            }
                        }
                    }
                }
            }
            push(&a);
        },
    );
}

pub fn rev_changed(a: &App) {
    if !a.in_stack(Page::Discover) {
        return;
    }
    let d = a.discover.borrow();
    for (k, it) in d.items.iter().enumerate() {
        d.model.set_row_data_if_changed(k, poster_of(&a.core, it));
    }
}

trait SetIfChanged<T> {
    fn set_row_data_if_changed(&self, i: usize, v: T);
}

impl SetIfChanged<Poster> for VecModel<Poster> {
    fn set_row_data_if_changed(&self, i: usize, v: Poster) {
        use slint::Model;
        if self.row_data(i).as_ref() != Some(&v) {
            self.set_row_data(i, v);
        }
    }
}

fn item(a: &App, i: usize) -> Option<(PItem, String)> {
    let d = a.discover.borrow();
    let m = d.items.get(i)?.clone();
    Some((m, d.cur_cat().map(|c| c.base.clone()).unwrap_or_default()))
}

fn open_item(a: &App, i: usize) {
    if let Some((m, base)) = item(a, i) {
        crate::ui::detail::open(a, &m, &base, "");
    }
}

fn item_menu(a: &App, i: usize) {
    let Some((m, src)) = item(a, i) else { return };
    let (m2, s2) = (m.clone(), src.clone());
    let opts: Vec<(String, Action)> = vec![
        (lumo_core::i18n::tr("Open", "Otvori").into(), Box::new(move || crate::ui::detail::open(&app(), &m2, &s2, ""))),
        menus::watchlist_option(&m, &src, None),
        menus::watched_option(&m, &src, None),
    ];
    dialogs::menu(&m.name, opts);
}

pub fn key(a: &App, k: KeyIn) -> bool {
    let cols = a.metrics().grid_columns();
    let (zone, ntypes, ncats, ngenres, nitems, cf) = {
        let d = a.discover.borrow();
        (d.zone, d.types.len() as i32, d.cats_model_len(), d.genre_options().len() as i32, d.items.len() as i32, d.chip_focus)
    };
    // fokus na izabran čip reda
    let sel_of = |z: i32| -> i32 {
        let d = a.discover.borrow();
        match z {
            1 => d.type_idx as i32,
            2 => d.cat_idx as i32,
            _ => d.genre_idx().max(0),
        }
    };
    let go_chips = |z: i32| {
        let s = sel_of(z);
        let mut d = a.discover.borrow_mut();
        d.zone = z;
        d.chip_focus = s;
    };
    match zone {
        0 => match k.k {
            K::Right if ntypes > 0 => go_chips(1),
            K::Down if ncats > 0 => go_chips(2),
            K::Ok | K::Space => {
                a.back();
                return true;
            }
            K::Up | K::Left | K::Right | K::Down => {}
            _ => return false,
        },
        1 | 2 | 3 => {
            let n = match zone {
                1 => ntypes,
                2 => ncats,
                _ => ngenres,
            };
            match k.k {
                K::Left => {
                    if cf > 0 {
                        a.discover.borrow_mut().chip_focus -= 1;
                    } else if zone == 1 {
                        a.discover.borrow_mut().zone = 0;
                    }
                }
                K::Right => {
                    if cf + 1 < n {
                        a.discover.borrow_mut().chip_focus += 1;
                    }
                }
                K::Up => match zone {
                    1 => a.discover.borrow_mut().zone = 0,
                    2 => go_chips(1),
                    _ => go_chips(2),
                },
                K::Down => match zone {
                    1 if ncats > 0 => go_chips(2),
                    2 if ngenres > 0 => go_chips(3),
                    _ => {
                        if nitems > 0 {
                            let mut d = a.discover.borrow_mut();
                            d.zone = 4;
                            if d.current < 0 {
                                d.current = 0;
                            }
                        }
                    }
                },
                K::Ok | K::Space => {
                    match zone {
                        1 => select_type(a, cf.max(0) as usize),
                        2 => select_catalog(a, cf.max(0) as usize),
                        _ => {
                            let v = a.discover.borrow().genre_options().get(cf.max(0) as usize).map(|x| x.0.clone());
                            if let Some(v) = v {
                                select_genre(a, &v);
                            }
                        }
                    }
                    // fokus ostaje na čipovima istog reda
                    let mut d = a.discover.borrow_mut();
                    d.zone = zone;
                    drop(d);
                }
                _ => return false,
            }
        }
        _ => {
            let mut d = a.discover.borrow_mut();
            match k.k {
                K::Left => d.current = (d.current - 1).max(0),
                K::Right => d.current = (d.current + 1).min(nitems - 1).max(0),
                K::Up => {
                    if d.current < cols {
                        drop(d);
                        go_chips(if ngenres > 0 { 3 } else { 2 });
                    } else {
                        d.current -= cols;
                    }
                }
                K::Down => {
                    if d.current + cols < nitems {
                        d.current += cols;
                    } else if (d.current / cols) < (nitems - 1) / cols {
                        d.current = nitems - 1;
                    }
                }
                K::PageDown => d.current = (d.current + cols * 3).min(nitems - 1).max(0),
                K::PageUp => d.current = (d.current - cols * 3).max(0),
                K::Ok => {
                    let i = d.current;
                    drop(d);
                    open_item(a, i.max(0) as usize);
                    return true;
                }
                K::Menu => {
                    let i = d.current;
                    drop(d);
                    item_menu(a, i.max(0) as usize);
                    return true;
                }
                _ => return false,
            }
            // pred kraj mreže: sledeća strana
            let near_end = a.discover.borrow().current >= nitems - cols * 2;
            if near_end {
                load(a, true);
            }
        }
    }
    push(a);
    true
}

impl Discover {
    fn cats_model_len(&self) -> i32 {
        self.types.get(self.type_idx).map(|t| t.catalogs.len() as i32).unwrap_or(0)
    }
}
