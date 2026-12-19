//! Redovi postera (RowsView + CatalogRow): učitavanje kataloga po stranicama, fokus gore/dole
//! sa očuvanjem položaja, zamena stavki na mestu. Koriste ga početni ekran i pretraga.

use crate::app::{app, spawn, App, Metrics};
use crate::ui::{poster_of, PItem};
use crate::{Poster, Row};
use slint::{Model, ModelRc, VecModel};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Debug)]
pub enum RowKind {
    Catalog { addon: String, cat: usize, extra: Vec<(String, String)>, base: String, paged: bool },
    Continue,
    Watchlist,
}

impl RowKind {
    pub fn code(&self) -> &'static str {
        match self {
            RowKind::Catalog { .. } => "catalog",
            RowKind::Continue => "continue",
            RowKind::Watchlist => "watchlist",
        }
    }
    pub fn base(&self) -> &str {
        match self {
            RowKind::Catalog { base, .. } => base,
            _ => "",
        }
    }
}

pub struct RowState {
    pub key: String,
    pub title: String,
    pub kind: RowKind,
    pub items: Vec<PItem>,
    pub model: Rc<VecModel<Poster>>,
    pub loading: bool,
    pub loaded: bool,
    pub has_more: bool,
    pub skip: usize,
    pub focus: i32,
    pub scroll: f32,
    pub token: u64,
}

impl RowState {
    pub fn new(key: String, title: String, kind: RowKind) -> RowState {
        RowState {
            key,
            title,
            kind,
            items: vec![],
            model: Rc::new(VecModel::default()),
            loading: false,
            loaded: false,
            has_more: true,
            skip: 0,
            focus: 0,
            scroll: 0.0,
            token: 0,
        }
    }
    fn shape(&self) -> &str {
        self.items.first().map(|i| i.shape.as_str()).unwrap_or("poster")
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Owner {
    Home,
    Search,
}

static TOKENS: AtomicU64 = AtomicU64::new(1);

pub struct Rows {
    pub owner: Owner,
    pub rows: Vec<RowState>,
    pub model: Rc<VecModel<Row>>,
    /// fokusiran red (indeks u `rows`)
    pub current: i32,
}

impl Rows {
    pub fn new(owner: Owner) -> Rows {
        Rows { owner, rows: vec![], model: Rc::new(VecModel::default()), current: -1 }
    }

    pub fn model_rc(&self) -> ModelRc<Row> {
        ModelRc::from(self.model.clone())
    }

    fn row_data(r: &RowState) -> Row {
        Row {
            key: r.key.as_str().into(),
            title: r.title.as_str().into(),
            kind: r.kind.code().into(),
            status: if r.items.is_empty() && !r.loaded { lumo_core::i18n::tr("Loading…", "Učitavanje…").into() } else { "".into() },
            items: ModelRc::from(r.model.clone()),
            focus: r.focus,
        }
    }

    pub fn refresh_row(&self, i: usize) {
        if let Some(r) = self.rows.get(i) {
            self.model.set_row_data(i, Self::row_data(r));
        }
    }

    pub fn count(&self) -> usize {
        self.rows.len()
    }

    pub fn index_of(&self, key: &str) -> Option<usize> {
        self.rows.iter().position(|r| r.key == key)
    }

    pub fn clear(&mut self) {
        self.rows.clear();
        self.model.set_vec(vec![]);
        self.current = -1;
    }

    /// Novi redovi (stari se odbacuju; zakasneli odgovori se ignorišu po tokenu).
    pub fn set_rows(&mut self, rows: Vec<RowState>) {
        self.rows = rows;
        let data: Vec<Row> = self.rows.iter().map(Self::row_data).collect();
        self.model.set_vec(data);
        self.current = -1;
    }

    pub fn insert_row(&mut self, at: usize, r: RowState) {
        let at = at.min(self.rows.len());
        self.model.insert(at, Self::row_data(&r));
        self.rows.insert(at, r);
        if self.current >= at as i32 {
            self.current += 1;
        }
    }

    /// Uklanja red; vraća true ako je to bio fokusiran red.
    pub fn remove_key(&mut self, key: &str) -> bool {
        let Some(i) = self.index_of(key) else { return false };
        self.rows.remove(i);
        self.model.remove(i);
        let i = i as i32;
        if self.current == i {
            self.current = -1;
            return true;
        }
        if self.current > i {
            self.current -= 1;
        }
        false
    }

    /// Stavke "Nastavi gledanje"/"Moja lista": zamena na mestu (lista ne skače).
    pub fn set_items(&mut self, i: usize, items: Vec<PItem>) {
        let a = app();
        let r = &mut self.rows[i];
        let keep = r.items.len().min(items.len());
        for (k, it) in items.iter().enumerate().take(keep) {
            let old = &r.items[k];
            if old.id != it.id || (old.progress - it.progress).abs() > 1e-9 || old.poster != it.poster || old.name != it.name {
                r.model.set_row_data(k, poster_of(&a.core, it));
            }
        }
        if r.items.len() > items.len() {
            for k in (items.len()..r.items.len()).rev() {
                r.model.remove(k);
            }
        }
        for it in items.iter().skip(keep) {
            r.model.push(poster_of(&a.core, it));
        }
        r.items = items;
        r.loaded = true;
        if r.focus >= r.items.len() as i32 {
            r.focus = (r.items.len() as i32 - 1).max(0);
        }
        self.refresh_row(i);
    }

    /// Ponovo računa oznake postera (✓, napredak, epizoda) posle promene biblioteke.
    pub fn redeco(&self) {
        let a = app();
        for r in &self.rows {
            for (k, it) in r.items.iter().enumerate() {
                let p = poster_of(&a.core, it);
                if let Some(old) = r.model.row_data(k) {
                    if old.badge != p.badge || old.done != p.done || (old.fraction - p.fraction).abs() > 1e-6 {
                        r.model.set_row_data(k, p);
                    }
                }
            }
        }
    }

    // --- učitavanje kataloga -------------------------------------------------------------------

    /// Učitava katalog reda (prva stranica ili sledeća).
    pub fn load(&mut self, i: usize, more: bool) {
        let owner = self.owner;
        let Some(r) = self.rows.get_mut(i) else { return };
        let RowKind::Catalog { addon, cat, extra, paged, .. } = &r.kind else { return };
        if r.loading {
            return;
        }
        if more && (!r.has_more || !*paged || r.items.is_empty()) {
            return;
        }
        r.loading = true;
        let token = TOKENS.fetch_add(1, Ordering::SeqCst);
        r.token = token;
        let key = r.key.clone();
        let core = app().core.clone();
        let (addon, cat, mut extra) = (addon.clone(), *cat, extra.clone());
        let skip = if more { r.skip } else { 0 };
        if skip > 0 {
            extra.push(("skip".into(), skip.to_string()));
        }
        spawn(
            lumo_core::pool::net(),
            move || {
                let Some(a) = core.addon_by_url(&addon) else { return Ok(vec![]) };
                let Some(c) = a.manifest.catalogs.get(cat) else { return Ok(vec![]) };
                lumo_core::addon::api::catalog(&a, c, &extra).map(|v| v.iter().map(PItem::from_preview).collect::<Vec<_>>())
            },
            move |res| {
                let a = app();
                with_rows(&a, owner, |rows| rows.loaded(&key, token, res));
            },
        );
    }

    fn loaded(&mut self, key: &str, token: u64, res: Result<Vec<PItem>, lumo_core::http::HttpError>) -> Loaded {
        let Some(i) = self.index_of(key) else { return Loaded::Nothing };
        let a = app();
        let r = &mut self.rows[i];
        if r.token != token {
            return Loaded::Nothing;
        }
        r.loading = false;
        r.loaded = true;
        let arr = match res {
            Ok(v) => v,
            Err(_) => {
                r.has_more = false;
                let empty = r.items.is_empty();
                self.refresh_row(i);
                return if empty { Loaded::Emptied(key.to_string()) } else { Loaded::Nothing };
            }
        };
        r.skip += arr.len();
        if arr.is_empty() {
            r.has_more = false;
            let empty = r.items.is_empty();
            self.refresh_row(i);
            return if empty { Loaded::Emptied(key.to_string()) } else { Loaded::Nothing };
        }
        let first = r.items.is_empty();
        let mut seen: std::collections::HashSet<String> = r.items.iter().map(|x| x.id.clone()).collect();
        let mut fresh = 0;
        for it in arr {
            if !seen.insert(it.id.clone()) {
                continue;
            }
            r.model.push(poster_of(&a.core, &it));
            r.items.push(it);
            fresh += 1;
        }
        if fresh == 0 {
            r.has_more = false;
        }
        self.refresh_row(i);
        if first && !self.rows[i].items.is_empty() {
            return Loaded::First(i);
        }
        Loaded::Nothing
    }

    // --- fokus -----------------------------------------------------------------------------------

    fn pitch(m: &Metrics, shape: &str) -> (f32, f32) {
        let w = m.card_w(shape);
        (w, w + m.dp(14.0))
    }

    /// Indeks postera na datoj x poziciji reda (kao ListView.indexAt).
    fn index_at(&self, i: usize, x: f32) -> i32 {
        let m = app().metrics();
        let r = &self.rows[i];
        let n = r.items.len() as i32;
        if n == 0 {
            return -1;
        }
        let (_, pitch) = Self::pitch(&m, r.shape());
        let pad = m.gutter_list();
        let cx = x + r.scroll - pad;
        let j = ((cx + m.dp(7.0)) / pitch).floor() as i32;
        j.clamp(0, n - 1)
    }

    /// Sredina fokusiranog postera (x u redu).
    pub fn current_x(&self) -> f32 {
        let m = app().metrics();
        let Some(r) = usize::try_from(self.current).ok().and_then(|i| self.rows.get(i)) else { return m.gutter_list() + 1.0 };
        let (w, pitch) = Self::pitch(&m, r.shape());
        m.gutter_list() + r.focus as f32 * pitch - r.scroll + w / 2.0
    }

    /// Fokus na red `i`, poster najbliži x poziciji.
    pub fn focus_row(&mut self, i: usize, x: f32) -> bool {
        if i >= self.rows.len() || self.rows[i].items.is_empty() {
            return false;
        }
        let idx = self.index_at(i, x);
        let r = &mut self.rows[i];
        r.focus = if idx >= 0 { idx } else { r.focus.clamp(0, r.items.len() as i32 - 1) };
        self.current = i as i32;
        self.refresh_row(i);
        true
    }

    pub fn focus_first(&mut self) -> bool {
        let x = app().metrics().gutter_list() + 1.0;
        for i in 0..self.rows.len() {
            if self.focus_row(i, x) {
                return true;
            }
        }
        false
    }

    pub fn has_focus_row(&self) -> bool {
        usize::try_from(self.current).ok().is_some_and(|i| i < self.rows.len() && !self.rows[i].items.is_empty())
    }

    /// Gore: prethodni neprazan red; false = iznad nema reda.
    pub fn move_up(&mut self) -> bool {
        let x = self.current_x();
        let cur = self.current.max(0) as usize;
        for i in (0..cur.min(self.rows.len())).rev() {
            if self.focus_row(i, x) {
                return true;
            }
        }
        false
    }

    pub fn move_down(&mut self) -> bool {
        let x = self.current_x();
        let cur = self.current;
        for i in (cur + 1).max(0) as usize..self.rows.len() {
            if self.focus_row(i, x) {
                return true;
            }
        }
        false
    }

    /// Levo/desno u redu; pred kraj reda se učitava sledeća stranica.
    pub fn move_col(&mut self, d: i32) {
        let Some(i) = usize::try_from(self.current).ok().filter(|i| *i < self.rows.len()) else { return };
        let r = &mut self.rows[i];
        let n = r.items.len() as i32;
        if n == 0 {
            return;
        }
        let nf = (r.focus + d).clamp(0, n - 1);
        if nf != r.focus {
            r.focus = nf;
            self.refresh_row(i);
        }
        if nf >= n - 8 {
            self.load(i, true);
        }
    }

    pub fn set_focus(&mut self, i: usize, j: usize) {
        if i >= self.rows.len() {
            return;
        }
        self.current = i as i32;
        self.rows[i].focus = j as i32;
        self.refresh_row(i);
    }

    pub fn focused(&self) -> Option<(usize, usize)> {
        let i = usize::try_from(self.current).ok()?;
        let r = self.rows.get(i)?;
        let j = usize::try_from(r.focus).ok()?;
        if j < r.items.len() {
            Some((i, j))
        } else {
            None
        }
    }

    /// Korisnik je pomerio red (miš/dodir): pamti se položaj; pred kraj — sledeća stranica.
    pub fn scrolled(&mut self, i: usize, x: f32) {
        let m = app().metrics();
        let Some(r) = self.rows.get_mut(i) else { return };
        r.scroll = x;
        let n = r.items.len() as i32;
        if n == 0 {
            return;
        }
        let (_, pitch) = Self::pitch(&m, r.shape());
        let last = ((x + m.width - m.gutter_list()) / pitch).floor() as i32;
        if last >= n - 8 {
            self.load(i, true);
        }
    }
}

pub enum Loaded {
    Nothing,
    First(usize),
    Emptied(String),
}

/// Pristup redovima stranice (početna / pretraga) i obrada rezultata učitavanja.
fn with_rows(a: &App, owner: Owner, f: impl FnOnce(&mut Rows) -> Loaded) {
    let res = match owner {
        Owner::Home => f(&mut a.home.borrow_mut().rows),
        Owner::Search => f(&mut a.search.borrow_mut().rows),
    };
    match owner {
        Owner::Home => crate::ui::home::row_loaded(a, res),
        Owner::Search => crate::ui::search::row_loaded(a, res),
    }
}
