//! Izvori (StreamsList.qml + StreamsPage.qml): stižu paralelno iz svih addona i prikazuju se redom
//! addona. Iznad liste su čipovi kvaliteta (Sve / 4K / 1080p / 720p / SD) — samo kvaliteti koji za
//! ovaj sadržaj postoje; izbor važi i za sledeće epizode (do kraja rada aplikacije).

use crate::app::{app, on_ui, App, KeyIn, K};
use crate::ui::dialogs::{self, Action};
use crate::ui::playback::{self, Ctx};
use crate::{MainWindow, Page, StreamItem, StreamsState};
use lumo_core::addon::Stream;
use lumo_core::quality;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

const QUALITY_ORDER: [&str; 4] = ["4k", "1080p", "720p", "sd"];

fn quality_name(q: &str) -> &'static str {
    match q {
        "4k" => "4K",
        "1080p" => "1080p",
        "720p" => "720p",
        _ => "SD",
    }
}

#[derive(Clone)]
pub struct Entry {
    pub stream: Stream,
    pub name: String,
    pub title: String,
    pub addon_line: String,
    pub res: &'static str,
    pub details: String,
    pub downloadable: bool,
}

impl Entry {
    fn of(s: Stream) -> Entry {
        let mut line = s.addon_name.clone();
        if s.is_torrent() {
            line.push_str(" · torrent");
        } else if s.yt_id.is_some() {
            line.push_str(" · YouTube");
        } else if s.url.is_none() && s.external_url.is_some() {
            line.push_str(lumo_core::i18n::tr(" · external link", " · spoljni link"));
        }
        let hash_line = s.info_hash.as_ref().map(|h| format!("infoHash: {h}"));
        let details: Vec<String> = [s.name.clone(), s.title.clone(), s.filename.clone(), s.url.clone().or(hash_line)].into_iter().flatten().filter(|x| !x.is_empty()).collect();
        Entry {
            name: s.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| s.addon_name.clone()),
            title: s.title.clone().or_else(|| s.filename.clone()).unwrap_or_default(),
            addon_line: line,
            res: quality::resolution(&s),
            details: details.join("\n\n"),
            downloadable: s.url.is_some() || s.info_hash.is_some(),
            stream: s,
        }
    }
    fn item(&self) -> StreamItem {
        StreamItem {
            name: self.name.as_str().into(),
            title: self.title.as_str().into(),
            addon_line: self.addon_line.as_str().into(),
            downloadable: self.downloadable,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Owner {
    Detail,
    Page,
}

static TOKENS: AtomicU64 = AtomicU64::new(1);

pub struct StreamsList {
    pub owner: Owner,
    pub ctx: Ctx,
    pub status: String,
    token: u64,
    cancel: Option<Arc<AtomicBool>>,
    groups: BTreeMap<usize, Vec<Entry>>,
    shown: Vec<Entry>,
    model: Rc<VecModel<StreamItem>>,
    chips_model: Rc<VecModel<SharedString>>,
    filter: String,
    qualities: Vec<&'static str>,
    filter_settled: bool,
    focused_once: bool,
    /// 0 čipovi, 1 lista
    pub zone: i32,
    pub chip_focus: i32,
    pub current: i32,
}

impl StreamsList {
    pub fn new(owner: Owner) -> StreamsList {
        StreamsList {
            owner,
            ctx: Ctx::default(),
            status: String::new(),
            token: 0,
            cancel: None,
            groups: BTreeMap::new(),
            shown: vec![],
            model: Rc::new(VecModel::default()),
            chips_model: Rc::new(VecModel::default()),
            filter: String::new(),
            qualities: vec![],
            filter_settled: false,
            focused_once: false,
            zone: 1,
            chip_focus: 0,
            current: -1,
        }
    }

    pub fn items_rc(&self) -> ModelRc<StreamItem> {
        ModelRc::from(self.model.clone())
    }
    pub fn chips_rc(&self) -> ModelRc<SharedString> {
        ModelRc::from(self.chips_model.clone())
    }
    pub fn chips_shown(&self) -> bool {
        self.qualities.len() >= 2
    }
    pub fn count(&self) -> usize {
        self.shown.len()
    }
    /// Bira najbolji učitani izvor prema kvalitetu, broju seedera i vrsti uređaja.
    pub fn best_entry(&self, a: &App) -> Option<Entry> {
        let all: Vec<Stream> = self.shown.iter().map(|e| e.stream.clone()).collect();
        let hidden = a.core.prefs.hidden_qualities();
        let pref = if self.filter.is_empty() { None } else { Some(self.filter.as_str()) };
        let low = lumo_core::prefs::is_low_ram_android();
        let best = quality::pick_best_stream(&all, &hidden, pref, low)?;
        let idx = all.iter().position(|s| std::ptr::eq(s, best))?;
        self.shown.get(idx).cloned()
    }
    pub fn chip_selected(&self) -> i32 {
        if self.filter.is_empty() {
            0
        } else {
            1 + self.qualities.iter().position(|q| *q == self.filter).map(|p| p as i32).unwrap_or(-1)
        }
    }

    pub fn cancel(&mut self) {
        if let Some(c) = self.cancel.take() {
            c.store(true, Ordering::SeqCst);
        }
        self.token = 0;
    }

    pub fn clear(&mut self) {
        self.cancel();
        self.groups.clear();
        self.shown.clear();
        self.model.set_vec(vec![]);
        self.qualities.clear();
        self.chips_model.set_vec(vec![]);
        self.filter.clear();
        self.status.clear();
        self.ctx = Ctx::default();
        self.current = -1;
        self.zone = 1;
    }

    /// Traži izvore za video (paralelno iz svih addona).
    pub fn load(&mut self, video_id: Option<&str>) {
        if let Some(v) = video_id {
            self.ctx.video_id = v.to_string();
        }
        self.cancel();
        self.groups.clear();
        self.shown.clear();
        self.model.set_vec(vec![]);
        self.qualities.clear();
        self.chips_model.set_vec(vec![]);
        self.filter.clear();
        self.filter_settled = false;
        self.focused_once = false;
        self.current = -1;
        self.zone = 1;
        self.status = lumo_core::i18n::tr("Searching for streams…", "Tražim izvore…").into();
        let token = TOKENS.fetch_add(1, Ordering::SeqCst);
        self.token = token;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(cancel.clone());
        let owner = self.owner;
        let a = app();
        let core = a.core.clone();
        let (type_, vid) = (self.ctx.type_.clone(), self.ctx.video_id.clone());
        lumo_core::pool::bg().execute(move || {
            let send_status = |t: String| {
                on_ui(move || {
                    with_list(owner, token, |l| {
                        l.status = t;
                        false
                    })
                })
            };
            let addons = lumo_core::addon::api::stream_addons(&core.store, &type_, &vid);
            if addons.is_empty() {
                send_status(
                    lumo_core::i18n::tr(
                        "No installed addon provides streams for this title.\nAdd a stream addon in Settings → Addons.",
                        "Nijedan instalirani addon ne daje izvore za ovaj sadržaj.\nDodaj addon sa izvorima u Podešavanja → Addoni.",
                    )
                    .into(),
                );
                return;
            }
            let total = addons.len();
            send_status(format!("{} (0/{total})", lumo_core::i18n::tr("Searching for streams…", "Tražim izvore…")));
            let hidden = core.prefs.hidden_qualities();
            let rx = lumo_core::addon::api::streams(addons, &type_, &vid);
            let (mut done, mut shown_total, mut hidden_count) = (0usize, 0usize, 0usize);
            let mut failed: Vec<String> = vec![];
            let server_set = !core.prefs.server_url().trim().is_empty();
            while let Ok(b) = rx.recv() {
                if cancel.load(Ordering::SeqCst) {
                    return;
                }
                done += 1;
                if b.error.is_some() {
                    failed.push(b.addon.name().to_string());
                }
                let n_all = b.streams.len();
                let shown: Vec<Stream> = b.streams.into_iter().filter(|s| hidden.is_empty() || quality::allowed(s, &hidden)).collect();
                hidden_count += n_all - shown.len();
                if !shown.is_empty() {
                    // Na desktopu sesija kreće unapred dok korisnik bira; na Androidu se torrent engine
                    // pokreće tek kad korisnik zaista izabere torrent izvor (štedi ~15–25 MB RAM-a za HTTP/Debrid).
                    if shown.iter().any(|s| s.is_torrent()) && !server_set && !cfg!(target_os = "android") {
                        lumo_core::torrent::engine().warm_up();
                    }
                    let items: Vec<Entry> = shown.into_iter().map(Entry::of).collect();
                    shown_total += items.len();
                    let idx = b.index;
                    on_ui(move || with_list(owner, token, |l| l.insert(idx, items)));
                }
                let sr = lumo_core::i18n::is_sr();
                let hidden_note = (hidden_count > 0).then(|| {
                    if sr {
                        format!("Skriveno {hidden_count} izvora zbog podešavanja kvaliteta.")
                    } else {
                        format!("{hidden_count} streams hidden by quality filter.")
                    }
                });
                let st = if done < total {
                    format!("{} ({done}/{total})", lumo_core::i18n::tr("Searching for streams…", "Tražim izvore…"))
                } else if shown_total == 0 && hidden_count > 0 {
                    if sr {
                        format!("Nema izvora u izabranom kvalitetu (skriveno {hidden_count}).\nKvalitet menjaš u Podešavanjima.")
                    } else {
                        format!("No streams in selected quality ({hidden_count} hidden).\nChange quality filters in Settings.")
                    }
                } else if shown_total == 0 && !failed.is_empty() {
                    format!("{}: {}", lumo_core::i18n::tr("No streams found. Addons did not respond", "Nema izvora. Addoni nisu odgovorili"), failed.join(", "))
                } else if shown_total == 0 {
                    lumo_core::i18n::tr("No streams found.", "Nema pronađenih izvora.").into()
                } else if !failed.is_empty() {
                    let mut v = vec![format!("{}: {}", lumo_core::i18n::tr("No response from", "Bez odgovora"), failed.join(", "))];
                    if let Some(h) = hidden_note {
                        v.push(h);
                    }
                    v.join("\n")
                } else {
                    hidden_note.unwrap_or_default()
                };
                send_status(st);
                if done >= total {
                    break;
                }
            }
        });
    }

    fn matches(&self, e: &Entry) -> bool {
        self.filter.is_empty() || e.res == self.filter
    }

    fn update_qualities(&mut self) {
        let mut seen = std::collections::HashSet::new();
        for items in self.groups.values() {
            for e in items {
                seen.insert(e.res);
            }
        }
        self.qualities = QUALITY_ORDER.iter().copied().filter(|q| seen.contains(q)).collect();
        let mut chips: Vec<SharedString> = vec![lumo_core::i18n::tr("All", "Sve").into()];
        if self.chips_shown() {
            chips.extend(self.qualities.iter().map(|q| SharedString::from(quality_name(q))));
        } else {
            chips.clear();
        }
        if self.chips_model.row_count() != chips.len() || (0..chips.len()).any(|i| self.chips_model.row_data(i).as_ref() != Some(&chips[i])) {
            self.chips_model.set_vec(chips);
        }
    }

    /// Novi odgovor addona: ubacuje se na mesto po redosledu addona.
    fn insert(&mut self, index: usize, items: Vec<Entry>) -> bool {
        self.groups.insert(index, items.clone());
        self.update_qualities();
        // zapamćen kvalitet (npr. 1080p iz prethodne epizode) važi ako ga ima među prvim izvorima
        if !self.filter_settled {
            self.filter_settled = true;
            let pref = app().stream_quality.borrow().clone();
            if !pref.is_empty() && self.chips_shown() && self.qualities.contains(&pref.as_str()) {
                self.filter = pref;
            }
        }
        let mut offset = 0;
        for (k, g) in &self.groups {
            if *k >= index {
                break;
            }
            offset += g.iter().filter(|e| self.matches(e)).count();
        }
        for e in items {
            if !self.matches(&e) {
                continue;
            }
            self.model.insert(offset, e.item());
            self.shown.insert(offset, e);
            if self.current >= offset as i32 && self.focused_once {
                self.current += 1;
            }
            offset += 1;
        }
        if !self.focused_once && !self.shown.is_empty() {
            self.focused_once = true;
            self.current = 0;
            return true;
        }
        false
    }

    /// Izbor čipa: lista se pravi ispočetka (samo izabrani kvalitet), fokus ostaje na čipovima.
    pub fn set_filter(&mut self, q: &str, by_user: bool) {
        if by_user {
            *app().stream_quality.borrow_mut() = q.to_string();
        }
        self.filter_settled = true;
        if q == self.filter {
            return;
        }
        self.filter = q.to_string();
        let all: Vec<Entry> = self.groups.values().flatten().filter(|e| self.matches(e)).cloned().collect();
        self.model.set_vec(all.iter().map(|e| e.item()).collect::<Vec<_>>());
        self.shown = all;
        self.current = if self.shown.is_empty() { -1 } else { 0 };
    }

    pub fn pick_chip(&mut self, i: i32) {
        let q = if i <= 0 { String::new() } else { self.qualities.get(i as usize - 1).map(|s| s.to_string()).unwrap_or_default() };
        self.chip_focus = i.max(0);
        self.set_filter(&q, true);
    }

    pub fn entry(&self, i: usize) -> Option<Entry> {
        self.shown.get(i).cloned()
    }

    /// Tasteri liste (fokus na izvorima/čipovima). Vraća Some(true) ako je obrađeno,
    /// Some(false) za "levo sa liste" (stranica vraća fokus levo), None ako nije obrađeno.
    pub fn key(&mut self, k: &KeyIn) -> Option<Action2> {
        if self.zone == 0 {
            let n = self.chips_model.row_count() as i32;
            match k.k {
                K::Left => {
                    if self.chip_focus > 0 {
                        self.chip_focus -= 1;
                    } else {
                        return Some(Action2::LeftOut);
                    }
                }
                K::Right => self.chip_focus = (self.chip_focus + 1).min(n - 1),
                K::Down => {
                    if !self.shown.is_empty() {
                        self.zone = 1;
                        if self.current < 0 {
                            self.current = 0;
                        }
                    }
                }
                K::Ok | K::Space => {
                    let i = self.chip_focus;
                    self.pick_chip(i);
                }
                K::Up => return Some(Action2::Handled),
                _ => return None,
            }
            return Some(Action2::Handled);
        }
        let n = self.shown.len() as i32;
        match k.k {
            K::Up => {
                if self.current <= 0 {
                    if self.chips_shown() {
                        self.zone = 0;
                        self.chip_focus = self.chip_selected();
                    } else {
                        return Some(Action2::UpOut);
                    }
                } else {
                    self.current -= 1;
                }
            }
            K::Down => {
                if n > 0 {
                    self.current = (self.current + 1).min(n - 1);
                }
            }
            K::PageDown => self.current = (self.current + 6).min(n - 1).max(0),
            K::PageUp => self.current = (self.current - 6).max(0),
            K::Left => return Some(Action2::LeftOut),
            K::Ok => {
                if self.current >= 0 {
                    return Some(Action2::Play(self.current as usize));
                }
            }
            K::Menu => {
                if self.current >= 0 {
                    return Some(Action2::Menu(self.current as usize));
                }
            }
            _ => return None,
        }
        Some(Action2::Handled)
    }
}

pub enum Action2 {
    Handled,
    LeftOut,
    UpOut,
    Play(usize),
    Menu(usize),
}

/// Pristup listi po vlasniku; odgovor starog zahteva (token) se odbacuje.
fn with_list(owner: Owner, token: u64, f: impl FnOnce(&mut StreamsList) -> bool) {
    let a = app();
    let first = {
        let mut l = match owner {
            Owner::Detail => std::cell::RefMut::map(a.detail.borrow_mut(), |d| &mut d.streams),
            Owner::Page => a.streams.borrow_mut(),
        };
        if l.token != token {
            return;
        }
        f(&mut l)
    };
    match owner {
        Owner::Detail => crate::ui::detail::streams_changed(&a, first),
        Owner::Page => {
            if first {
                // kad stignu prvi izvori, fokus ide na prvi (OK odmah pušta)
                let mut l = a.streams.borrow_mut();
                l.zone = 1;
                drop(l);
                a.streams_page_zone.set(1);
            }
            push_page(&a);
        }
    }
}

// --- akcije (zajedničke) -------------------------------------------------------------------------

pub fn play(a: &App, ctx: &Ctx, e: &Entry, force_external: bool) {
    let act = playback::play_action(&a.core, ctx, &e.stream, force_external);
    playback::run_action(a, ctx, act);
}

/// Preuzimanje izvora (direktan link / debrid ili torrent) u folder za preuzimanja.
pub fn download(a: &App, ctx: &Ctx, e: &Entry) {
    let (ok, text) = playback::download_start(&a.core, ctx, &e.stream);
    a.toast(&if ok {
        format!("{text} {}", lumo_core::i18n::tr("Track it in Library → Downloads.", "Prati ga u Biblioteka → Preuzimanja."))
    } else {
        text
    });
    #[cfg(target_os = "android")]
    if ok {
        crate::android::ask_notifications();
    }
}

pub fn options(ctx: &Ctx, e: &Entry) {
    use lumo_core::i18n::tr;
    let mut opts: Vec<(String, Action)> = vec![];
    {
        let (c, x) = (ctx.clone(), e.clone());
        opts.push((tr("Play", "Pusti").into(), Box::new(move || play(&app(), &c, &x, false))));
    }
    {
        let (c, x) = (ctx.clone(), e.clone());
        opts.push((tr("Play in external player", "Pusti u eksternom plejeru").into(), Box::new(move || play(&app(), &c, &x, true))));
    }
    if e.downloadable {
        let (c, x) = (ctx.clone(), e.clone());
        opts.push((tr("Download", "Preuzmi").into(), Box::new(move || download(&app(), &c, &x))));
    }
    {
        let x = e.clone();
        opts.push((
            tr("Stream details", "Detalji izvora").into(),
            Box::new(move || dialogs::message(&x.stream.addon_name, &x.details)),
        ));
    }
    let title = if e.name.is_empty() { e.stream.addon_name.clone() } else { e.name.clone() };
    dialogs::menu(&title.replace('\n', " "), opts);
}

// --- stranica Izvori (StreamsPage.qml) ------------------------------------------------------------

pub fn push_page(a: &App) {
    let ui = a.ui();
    let g = ui.global::<StreamsState>();
    let l = a.streams.borrow();
    g.set_status(l.status.as_str().into());
    g.set_quality_selected(l.chip_selected());
    g.set_right_zone(l.zone);
    g.set_chip_focus(l.chip_focus);
    g.set_current(l.current);
    g.set_zone(a.streams_page_zone.get());
}

pub fn bind(ui: &MainWindow) {
    let g = ui.global::<StreamsState>();
    {
        let a = app();
        let l = a.streams.borrow();
        g.set_streams(l.items_rc());
        g.set_quality_chips(l.chips_rc());
    }
    g.on_back(|| app().back());
    g.on_play(|i| {
        let a = app();
        let (ctx, e) = {
            let mut l = a.streams.borrow_mut();
            l.current = i;
            l.zone = 1;
            (l.ctx.clone(), l.entry(i as usize))
        };
        a.streams_page_zone.set(1);
        push_page(&a);
        if let Some(e) = e {
            play(&a, &ctx, &e, false);
        }
    });
    g.on_menu(|i| {
        let a = app();
        let (ctx, e) = {
            let mut l = a.streams.borrow_mut();
            l.current = i;
            (l.ctx.clone(), l.entry(i as usize))
        };
        push_page(&a);
        if let Some(e) = e {
            options(&ctx, &e);
        }
    });
    g.on_download(|i| {
        let a = app();
        let (ctx, e) = {
            let l = a.streams.borrow();
            (l.ctx.clone(), l.entry(i as usize))
        };
        if let Some(e) = e {
            download(&a, &ctx, &e);
        }
    });
    g.on_quality_pick(|i| {
        let a = app();
        a.streams.borrow_mut().pick_chip(i);
        push_page(&a);
    });
}

/// Otvara listu izvora za epizodu.
pub fn open(a: &App, ctx: Ctx) {
    {
        let ui = a.ui();
        let g = ui.global::<StreamsState>();
        g.set_name(ctx.name.as_str().into());
        g.set_label(ctx.label.clone().unwrap_or_default().into());
        g.set_background(if ctx.background.is_empty() { ctx.poster.as_str().into() } else { ctx.background.as_str().into() });
        let mut l = a.streams.borrow_mut();
        l.ctx = ctx;
        l.load(None);
    }
    a.streams_page_zone.set(0);
    a.push(Page::Streams);
    push_page(a);
}

/// Plejer -> lista izvora za drugu epizodu (Nav.replace): plejer se zatvara, izvori se otvaraju.
pub fn open_replace(a: &App, ctx: Ctx) {
    {
        let ui = a.ui();
        let g = ui.global::<StreamsState>();
        g.set_name(ctx.name.as_str().into());
        g.set_label(ctx.label.clone().unwrap_or_default().into());
        g.set_background(if ctx.background.is_empty() { ctx.poster.as_str().into() } else { ctx.background.as_str().into() });
        let mut l = a.streams.borrow_mut();
        l.ctx = ctx;
        l.load(None);
    }
    a.streams_page_zone.set(0);
    a.replace(Page::Streams);
    push_page(a);
}

pub fn closed(a: &App) {
    a.streams.borrow_mut().clear();
    if let Some(ui) = a.ui.upgrade() {
        let g = ui.global::<StreamsState>();
        g.set_background("".into());
        g.set_name("".into());
        g.set_label("".into());
        g.set_status("".into());
    }
}

pub fn key(a: &App, k: KeyIn) -> bool {
    if a.streams_page_zone.get() == 0 {
        match k.k {
            K::Right => {
                let has = a.streams.borrow().count() > 0 || a.streams.borrow().chips_shown();
                if has {
                    a.streams_page_zone.set(1);
                    let mut l = a.streams.borrow_mut();
                    if l.count() == 0 {
                        l.zone = 0;
                    } else if l.current < 0 {
                        l.current = 0;
                    }
                }
            }
            K::Ok | K::Space => {
                a.back();
                return true;
            }
            K::Down | K::Up => {}
            _ => return false,
        }
        push_page(a);
        return true;
    }
    let r = a.streams.borrow_mut().key(&k);
    match r {
        None => return false,
        Some(Action2::Handled) | Some(Action2::UpOut) => {}
        Some(Action2::LeftOut) => a.streams_page_zone.set(0),
        Some(Action2::Play(i)) => {
            let (ctx, e) = {
                let l = a.streams.borrow();
                (l.ctx.clone(), l.entry(i))
            };
            if let Some(e) = e {
                play(a, &ctx, &e, false);
            }
            return true;
        }
        Some(Action2::Menu(i)) => {
            let (ctx, e) = {
                let l = a.streams.borrow();
                (l.ctx.clone(), l.entry(i))
            };
            if let Some(e) = e {
                options(&ctx, &e);
            }
            return true;
        }
    }
    push_page(a);
    true
}
