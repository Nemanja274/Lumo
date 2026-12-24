//! Istraži (DiscoverPage.qml): tip (Serije / Filmovi…) -> katalog addona (Popularno, Novo…) ->
//! žanr ili godina; rezultati u mreži postera, sledeće strane se učitavaju same.

use crate::app::{app, spawn, App, KeyIn, K};
use crate::ui::dialogs::{self, Action};
use crate::ui::{catalog_name, menus, poster_of, type_label, type_order, PItem};
use crate::{DiscoverState, MainWindow, Page, Poster};
use lumo_core::genres::{genre_label, matches_all, pick_primary, MAX_MULTI_GENRES};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

static REQ: AtomicU64 = AtomicU64::new(1);
/// Koliko poklapanja prikupljamo po koraku učitavanja kad su spojena 2–3 žanra.
const MULTI_MIN_BATCH: usize = 24;
/// Najviše stranica kataloga koje proveravamo u jednom koraku (čuva brzinu i mrežu).
const MULTI_MAX_PAGES: usize = 6;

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
    /// Izabrani žanrovi (do MAX_MULTI_GENRES = 3 za žanrove, do 1 za godine).
    genres: Vec<String>,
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
    genres_sel_model: Rc<VecModel<bool>>,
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
            genres: vec![],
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
            genres_sel_model: Rc::new(VecModel::default()),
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
    fn multi_genre_enabled(&self) -> bool {
        self.cur_cat().is_some_and(|c| !c.years && !c.genres.is_empty())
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
        let opts = self.genre_options();
        if self.genres.is_empty() {
            opts.iter().position(|(v, _)| v.is_empty()).map(|p| p as i32).unwrap_or(-1)
        } else {
            let first = &self.genres[0];
            opts.iter().position(|(v, _)| v == first).map(|p| p as i32).unwrap_or(0)
        }
    }
    fn genre_summary(&self) -> String {
        if !self.multi_genre_enabled() || self.genres.is_empty() {
            return String::new();
        }
        let joined = self.genres.iter().map(|g| genre_label(g)).collect::<Vec<_>>().join(" + ");
        format!("{joined}  ·  {}/{MAX_MULTI_GENRES}", self.genres.len())
    }
    /// Zadržava žanrove iz prethodnog izbora koji postoje u trenutnom katalogu (do 3 za žanrove, 1 za godine).
    fn default_genres(&self, wanted: &[String]) -> Vec<String> {
        let Some(c) = self.cur_cat() else { return vec![] };
        if c.genres.is_empty() {
            return vec![];
        }
        let limit = if c.years { 1 } else { MAX_MULTI_GENRES };
        let mut kept: Vec<String> = wanted
            .iter()
            .filter(|w| c.genres.iter().any(|(v, _)| v == *w))
            .take(limit)
            .cloned()
            .collect();
        if kept.is_empty() && c.genre_required {
            kept.push(c.genres[0].0.clone());
        }
        kept
    }
    fn sync_genre_chips(&self) {
        let multi = self.multi_genre_enabled();
        let opts = self.genre_options();
        let mut labels = Vec::with_capacity(opts.len());
        let mut selected = Vec::with_capacity(opts.len());
        for (v, l) in opts {
            let is_sel = if v.is_empty() {
                self.genres.is_empty()
            } else {
                self.genres.iter().any(|g| g == &v)
            };
            if multi && is_sel && !v.is_empty() {
                labels.push(SharedString::from(format!("✓ {l}")));
            } else {
                labels.push(SharedString::from(l));
            }
            selected.push(is_sel);
        }
        self.genres_model.set_vec(labels);
        self.genres_sel_model.set_vec(selected);
    }
    fn sync_models(&self) {
        let t = self.types.get(self.type_idx);
        self.cats_model.set_vec(t.map(|t| t.catalogs.iter().map(|c| SharedString::from(c.name.as_str())).collect::<Vec<_>>()).unwrap_or_default());
        self.sync_genre_chips();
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
    g.set_genre_summary(d.genre_summary().into());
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
        g.set_genres_selected(ModelRc::from(d.genres_sel_model.clone()));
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
        let g = d.default_genres(&[]);
        d.genres = g;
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
    d.genres.clear();
    d.model.set_vec(vec![]);
    d.types_model.set_vec(vec![]);
    d.cats_model.set_vec(vec![]);
    d.genres_model.set_vec(vec![]);
    d.genres_sel_model.set_vec(vec![]);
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
        let cur = d.genres.clone();
        d.genres = d.default_genres(&cur);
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
        let cur = d.genres.clone();
        d.genres = d.default_genres(&cur);
        d.sync_models();
    }
    reload(a);
}

fn select_genre(a: &App, v: &str) {
    let mut hit_limit = false;
    let changed = {
        let mut d = a.discover.borrow_mut();
        let Some(c) = d.cur_cat().cloned() else { return };
        if c.years {
            // Godine (npr. 2026 / 2025): uvek pojedinačan izbor
            let next = if v.is_empty() { vec![] } else { vec![v.to_string()] };
            if next == d.genres {
                false
            } else {
                d.genres = next;
                true
            }
        } else if v.is_empty() {
            // "Svi žanrovi": čisti sve izabrane žanrove
            if d.genres.is_empty() {
                false
            } else {
                d.genres.clear();
                true
            }
        } else if let Some(pos) = d.genres.iter().position(|g| g == v) {
            // Već izabran -> isključi (osim kad je žanr obavezan i ostao je jedini)
            if c.genre_required && d.genres.len() == 1 {
                false
            } else {
                d.genres.remove(pos);
                true
            }
        } else if d.genres.len() < MAX_MULTI_GENRES {
            d.genres.push(v.to_string());
            true
        } else {
            hit_limit = true;
            false
        }
    };
    if hit_limit {
        a.toast(lumo_core::i18n::tr(
            "You can combine up to 3 genres — deselect one first.",
            "Možeš da kombinuješ najviše 3 žanra — isključi jedan pa izaberi novi.",
        ));
        return;
    }
    if !changed {
        return;
    }
    a.discover.borrow().sync_genre_chips();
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

struct LoadPage {
    items: Vec<PItem>,
    raw_advance: usize,
    exhausted: bool,
}

fn fetch_discover_page(
    ad: &lumo_core::addon::Addon,
    cat: &lumo_core::addon::CatalogDef,
    selected_genres: &[String],
    paged: bool,
    start_skip: usize,
) -> Result<LoadPage, ()> {
    // 0 ili 1 žanr: klasičan jedan zahtev katalogu
    if selected_genres.len() <= 1 {
        let mut ex: Vec<(String, String)> = vec![];
        if let Some(g) = selected_genres.first() {
            ex.push(("genre".into(), g.clone()));
        }
        if start_skip > 0 {
            ex.push(("skip".into(), start_skip.to_string()));
        }
        let raw = lumo_core::addon::api::catalog(ad, cat, &ex).map_err(|_| ())?;
        let n = raw.len();
        let items = raw.iter().map(PItem::from_preview).collect();
        return Ok(LoadPage { items, raw_advance: n, exhausted: n == 0 || !paged });
    }

    // 2 ili 3 žanra: povlači primarni (najuži) žanr i filtrira po `genres` polju svake stavke;
    // ako neki addon ne šalje `genres` u listi kataloga, radi presek paralelnih poziva po žanrovima.
    let primary = pick_primary(selected_genres).unwrap_or(&selected_genres[0]).to_string();
    let mut cur_skip = start_skip;
    let mut total_advance = 0usize;
    let mut out: Vec<PItem> = vec![];
    let mut seen: HashSet<String> = HashSet::new();
    let mut exhausted = false;

    for page_idx in 0..MULTI_MAX_PAGES {
        let mut ex = vec![("genre".into(), primary.clone())];
        if cur_skip > 0 {
            ex.push(("skip".into(), cur_skip.to_string()));
        }
        let raw = match lumo_core::addon::api::catalog(ad, cat, &ex) {
            Ok(v) => v,
            Err(_) => {
                if page_idx == 0 {
                    return Err(());
                }
                exhausted = true;
                break;
            }
        };
        let n = raw.len();
        if n == 0 {
            exhausted = true;
            break;
        }
        cur_skip += n;
        total_advance += n;

        let has_genre_meta = raw.iter().any(|m| !m.genres.is_empty());
        if !has_genre_meta && start_skip == 0 && page_idx == 0 {
            // Retki addon bez `genres` polja na stavkama: uradi presek (intersection) prvih stranica ostalih žanrova
            let mut primary_all = raw;
            if paged {
                let mut ex2 = vec![("genre".into(), primary.clone()), ("skip".into(), n.to_string())];
                if let Ok(more) = lumo_core::addon::api::catalog(ad, cat, &ex2) {
                    primary_all.extend(more);
                }
                let _ = &mut ex2;
            }
            let mut allowed_ids: Option<HashSet<String>> = None;
            for other in selected_genres.iter().filter(|g| g.as_str() != primary.as_str()) {
                let mut ids = HashSet::new();
                let mut oskip = 0usize;
                let pages = if paged { 3 } else { 1 };
                for _ in 0..pages {
                    let mut oex = vec![("genre".into(), other.clone())];
                    if oskip > 0 {
                        oex.push(("skip".into(), oskip.to_string()));
                    }
                    match lumo_core::addon::api::catalog(ad, cat, &oex) {
                        Ok(list) if !list.is_empty() => {
                            oskip += list.len();
                            for m in list {
                                ids.insert(m.id);
                            }
                        }
                        _ => break,
                    }
                }
                allowed_ids = Some(match allowed_ids {
                    None => ids,
                    Some(prev) => prev.intersection(&ids).cloned().collect(),
                });
            }
            if let Some(allowed) = allowed_ids {
                for m in primary_all {
                    if allowed.contains(&m.id) && seen.insert(m.id.clone()) {
                        out.push(PItem::from_preview(&m));
                    }
                }
            }
            return Ok(LoadPage { items: out, raw_advance: total_advance, exhausted: true });
        }

        for m in &raw {
            if matches_all(&m.genres, selected_genres) && seen.insert(m.id.clone()) {
                out.push(PItem::from_preview(m));
            }
        }
        if !paged || out.len() >= MULTI_MIN_BATCH {
            if !paged {
                exhausted = true;
            }
            break;
        }
    }
    Ok(LoadPage { items: out, raw_advance: total_advance, exhausted })
}

fn load(a: &App, more: bool) {
    let (c, selected_genres, skip, my) = {
        let mut d = a.discover.borrow_mut();
        let Some(c) = d.cur_cat().cloned() else { return };
        if d.loading {
            return;
        }
        if more && (!d.has_more || !c.paged || d.items.is_empty()) {
            return;
        }
        d.loading = true;
        (c, d.genres.clone(), if more { d.skip } else { 0 }, d.req)
    };
    let core = a.core.clone();
    spawn(
        lumo_core::pool::net(),
        move || {
            let Some(ad) = core.addon_by_url(&c.addon) else { return Err(()) };
            let Some(cat) = ad.manifest.catalogs.get(c.catalog) else { return Err(()) };
            fetch_discover_page(&ad, cat, &selected_genres, c.paged, skip)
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
                    Ok(page) => {
                        d.skip += page.raw_advance;
                        if page.exhausted {
                            d.has_more = false;
                        }
                        if page.items.is_empty() {
                            if page.exhausted || d.genres.len() <= 1 {
                                d.has_more = false;
                            }
                            if d.items.is_empty() {
                                d.message = if d.genres.len() > 1 {
                                    lumo_core::i18n::tr(
                                        "No titles match this genre combination.\nTry fewer or different genres.",
                                        "Nema naslova koji odgovaraju ovoj kombinaciji žanrova.\nProbaj manje ili druge žanrove.",
                                    )
                                } else {
                                    lumo_core::i18n::tr("No titles found for this selection.", "Nema naslova za ovaj izbor.")
                                }
                                .into();
                            }
                        } else {
                            let mut seen: HashSet<String> = d.items.iter().map(|x| x.id.clone()).collect();
                            let mut fresh = 0;
                            for mut m in page.items {
                                if !seen.insert(m.id.clone()) {
                                    continue;
                                }
                                m.shape = "poster".into(); // mreža je za postere
                                d.model.push(poster_of(&a.core, &m));
                                d.items.push(m);
                                fresh += 1;
                            }
                            if fresh == 0 && d.genres.len() <= 1 {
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
