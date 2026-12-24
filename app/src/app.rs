//! Aplikacija: servisi jezgra (Core, deljeni između niti) i stanje interfejsa (App, samo UI nit).
//! Zamena za ui/backend.py + Main.qml (navigacija, dijalozi, poruke, prozor).

use crate::ui::dialogs::Dialogs;
use crate::{App as AppGlobal, Keys, MainWindow, Page, Theme, Tr};
use indexmap::IndexMap;
use lumo_core::addon::{self, store::AddonStore, Meta};
use lumo_core::downloads::Downloads;
use lumo_core::library::Library;
use lumo_core::prefs::Prefs;
use lumo_core::releases::Releases;
use lumo_core::stremio::sync::StremioSync;
use lumo_core::watchlist::Watchlist;
use parking_lot::Mutex;
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

// ------------------------------------------------------------------------------------------------
// Jezgro (sve niti)

pub struct Core {
    pub prefs: Arc<Prefs>,
    pub library: Arc<Library>,
    pub watchlist: Arc<Watchlist>,
    pub store: Arc<AddonStore>,
    pub stremio: Arc<StremioSync>,
    pub releases: Arc<Releases>,
    pub downloads: Arc<Downloads>,
    meta_cache: Mutex<IndexMap<String, Arc<Meta>>>,
    pub refreshed_manifests: AtomicBool,
}

impl Core {
    pub fn open() -> Arc<Core> {
        let prefs = Arc::new(Prefs::open());
        let library = Library::open();
        let watchlist = Watchlist::open();
        let store = Arc::new(AddonStore::open());
        let downloads = Downloads::open(Downloads::root_from_prefs(prefs.clone()));
        // ugrađeni torrent engine: folder za delove i DHT stanje (kao ENGINE.init u 1.x);
        // bez ovoga svaki torrent izvor javlja "Engine nije inicijalizovan."
        lumo_core::torrent::engine().init(lumo_core::paths::cache_dir());
        Arc::new_cyclic(|weak: &std::sync::Weak<Core>| {
            let w = weak.clone();
            let loader: lumo_core::stremio::sync::MetaLoader = Box::new(move |t: &str, id: &str| {
                let core = w.upgrade()?;
                core.meta_any(t, id, None)
            });
            Core {
                stremio: StremioSync::new(library.clone(), watchlist.clone(), loader),
                releases: Arc::new(Releases::open()),
                prefs,
                library,
                watchlist,
                store,
                downloads,
                meta_cache: Mutex::new(IndexMap::new()),
                refreshed_manifests: AtomicBool::new(false),
            }
        })
    }

    pub fn cache_get(&self, key: &str) -> Option<Arc<Meta>> {
        let mut c = self.meta_cache.lock();
        let i = c.get_index_of(key)?;
        let last = c.len() - 1;
        c.move_index(i, last);
        c.get(key).cloned()
    }

    /// Malo memorije (Android): keš detalja se prazni.
    pub fn cache_clear(&self) {
        self.meta_cache.lock().clear();
    }

    pub fn cache_put(&self, key: &str, m: Arc<Meta>) {
        let mut c = self.meta_cache.lock();
        c.shift_remove(key);
        c.insert(key.to_string(), m);
        let limit = if lumo_core::prefs::is_low_ram_android() {
            4
        } else if cfg!(target_os = "android") {
            8
        } else {
            24
        };
        while c.len() > limit {
            c.shift_remove_index(0);
        }
    }

    /// Meta iz keša ili sa addona (blokirajuće; pozadinska nit).
    pub fn meta_any(&self, type_: &str, id: &str, source: Option<&str>) -> Option<Arc<Meta>> {
        let key = format!("{type_}:{id}");
        if let Some(m) = self.cache_get(&key) {
            return Some(m);
        }
        let m = Arc::new(addon::api::meta(&self.store, type_, id, source)?);
        self.cache_put(&key, m.clone());
        Some(m)
    }

    /// Meta sa addona (uvek sveže; pozadinska nit) — "a_meta".
    pub fn meta_fetch(&self, type_: &str, id: &str, source: Option<&str>) -> Option<Arc<Meta>> {
        let m = Arc::new(addon::api::meta(&self.store, type_, id, source)?);
        self.cache_put(&format!("{type_}:{id}"), m.clone());
        if type_ != "movie" {
            self.library.refresh_done(&m, true);
        }
        Some(m)
    }

    pub fn addon_by_url(&self, url: &str) -> Option<addon::AddonRef> {
        self.store.all().iter().find(|a| a.transport_url == url).cloned()
    }

    pub fn addons_change_count(&self) -> u64 {
        self.store.change_count.load(Ordering::SeqCst)
    }
    pub fn watchlist_change_count(&self) -> u64 {
        self.watchlist.change_count.load(Ordering::SeqCst)
    }

    pub fn wl_source(&self, id: &str) -> String {
        self.watchlist.get(id).and_then(|i| i.source).unwrap_or_default()
    }

    /// Prvi start: podrazumevani addoni; postojeća instalacija: Torrentio jednom.
    pub fn ensure_home(&self) -> bool {
        if self.store.all().is_empty() {
            self.store.ensure_defaults();
            if self.store.all().iter().any(|a| a.manifest.id == addon::store::TORRENTIO_ID) {
                self.prefs.set_torrentio_added(true);
            }
            true
        } else if !self.prefs.torrentio_added() {
            self.store.ensure_torrentio_once(&self.prefs)
        } else {
            false
        }
    }

    pub fn is_title_done(&self, id: &str, type_: &str) -> bool {
        if self.library.is_done(id) {
            return true;
        }
        if type_ == "movie" {
            if let Some(p) = self.library.progress(id) {
                return lumo_core::library::is_finished(p[0], p[1]);
            }
        }
        false
    }

    /// Ceo naslov: film, ili sve izašle epizode serije (blokirajuće).
    pub fn set_title_watched(&self, id: &str, type_: &str, name: &str, poster: &str, source: &str, watched: bool) {
        let lib = &self.library;
        let key = format!("{type_}:{id}");
        let poster = if poster.is_empty() { None } else { Some(poster.to_string()) };
        if type_ == "movie" {
            let m = self.cache_get(&key);
            let vid = m.and_then(|m| m.default_video_id.clone()).unwrap_or_else(|| id.to_string());
            lib.set_watched(id, type_, name, poster.clone(), &vid, None, watched);
            if vid != id && !watched {
                lib.set_watched(id, type_, name, poster, id, None, false);
            }
            lib.set_done(id, watched, true);
            return;
        }
        let m = self.cache_get(&key).or_else(|| {
            let m = addon::api::meta(&self.store, type_, id, if source.is_empty() { None } else { Some(source) })?;
            let m = Arc::new(m);
            self.cache_put(&key, m.clone());
            Some(m)
        });
        match m {
            Some(m) => lib.mark_series(&m, watched),
            None => lib.set_done(id, watched, true),
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Tasteri

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum K {
    Up,
    Down,
    Left,
    Right,
    Ok,
    Back,
    Menu,
    Space,
    Tab,
    PageUp,
    PageDown,
    Home,
    End,
    Backspace,
    Delete,
    F11,
    Char(char),
    Other,
}

pub fn key_of(text: &str) -> K {
    let mut it = text.chars();
    let Some(c) = it.next() else { return K::Other };
    if it.next().is_some() {
        return K::Other;
    }
    match c {
        '\u{F700}' => K::Up,
        '\u{F701}' => K::Down,
        '\u{F702}' => K::Left,
        '\u{F703}' => K::Right,
        '\n' | '\r' => K::Ok,
        '\u{001b}' | '\u{F748}' => K::Back,
        '\u{F735}' => K::Menu,
        ' ' => K::Space,
        '\t' => K::Tab,
        '\u{F72C}' => K::PageUp,
        '\u{F72D}' => K::PageDown,
        '\u{F729}' => K::Home,
        '\u{F72B}' => K::End,
        '\u{0008}' => K::Backspace,
        '\u{007f}' => K::Delete,
        '\u{F70E}' => K::F11,
        c if !c.is_control() && !('\u{F700}'..='\u{F8FF}').contains(&c) => K::Char(c),
        _ => K::Other,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct KeyIn {
    pub k: K,
    pub shift: bool,
    pub ctrl: bool,
    pub repeat: bool,
    /// taster Escape (za razliku od tastera "nazad" na daljinskom / Backspace)
    pub esc: bool,
}

// ------------------------------------------------------------------------------------------------
// Mere (Theme.dp u Rust-u, za računanje položaja)

#[derive(Clone, Copy)]
pub struct Metrics {
    pub scale: f32,
    pub width: f32,
    pub height: f32,
    /// telefon uspravno (values-port/dimens.xml)
    pub phone: bool,
}

impl Metrics {
    pub fn dp(&self, v: f32) -> f32 {
        (v * self.scale).round()
    }
    pub fn poster_w(&self) -> f32 {
        self.dp(if self.phone { 104.0 } else { 118.0 })
    }
    pub fn poster_h(&self) -> f32 {
        self.dp(if self.phone { 156.0 } else { 177.0 })
    }
    pub fn gutter(&self) -> f32 {
        self.dp(if self.phone { 16.0 } else { 48.0 })
    }
    pub fn gutter_list(&self) -> f32 {
        self.dp(if self.phone { 12.0 } else { 44.0 })
    }
    /// Broj kolona mreže postera (Biblioteka, Istraži).
    pub fn grid_columns(&self) -> i32 {
        let cell = self.poster_w() + self.dp(14.0);
        (((self.width - self.gutter() * 2.0 + self.dp(14.0)) / cell).floor() as i32).max(2)
    }
    /// Širina kartice za dati oblik postera (kao PosterCard).
    pub fn card_w(&self, shape: &str) -> f32 {
        match shape {
            "landscape" => (self.poster_h() * 1.19).round(),
            "square" => (self.poster_h() * 0.85).round(),
            _ => self.poster_w(),
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Aplikacija (UI nit)

pub struct App {
    pub ui: slint::Weak<MainWindow>,
    pub core: Arc<Core>,
    stack: RefCell<Vec<Page>>,
    toast_timer: slint::Timer,
    metrics: Cell<Metrics>,
    pub dialogs: RefCell<Dialogs>,
    pub home: RefCell<crate::ui::home::Home>,
    pub search: RefCell<crate::ui::search::Search>,
    pub detail: RefCell<crate::ui::detail::Detail>,
    pub streams: RefCell<crate::ui::streams::StreamsList>,
    /// stranica Izvori: 0 dugme nazad, 1 lista
    pub streams_page_zone: Cell<i32>,
    /// kvalitet izabran u listi izvora (važi do kraja rada aplikacije, i za sledeće epizode)
    pub stream_quality: RefCell<String>,
    pub player: RefCell<crate::player::controller::Player>,
    pub library: RefCell<crate::ui::library::Library>,
    pub discover: RefCell<crate::ui::discover::Discover>,
    pub calendar: RefCell<crate::ui::calendar::Calendar>,
    pub downloads: RefCell<crate::ui::downloads::Downloads>,
    pub settings: RefCell<crate::ui::settings::Settings>,
    pub addons: RefCell<crate::ui::addons::Addons>,
    pub update: RefCell<crate::ui::update::Update>,
    rev_pending: Cell<bool>,
    dl_pending: Cell<bool>,
    /// preuzeti (završeni) id-jevi: kad se promene, oznake na posterima se osvežavaju
    dl_done_sig: RefCell<Option<Vec<String>>>,
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Aplikacija (samo na UI niti).
pub fn app() -> Rc<App> {
    APP.with(|a| a.borrow().clone()).expect("App nije pokrenut")
}

pub fn try_app() -> Option<Rc<App>> {
    APP.with(|a| a.borrow().clone())
}

/// Posao u pozadini; rezultat stiže na UI nit (`done`).
pub fn spawn<T: Send + 'static>(
    pool: &'static lumo_core::pool::Pool,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + Send + 'static,
) {
    pool.execute(move || {
        let v = work();
        let _ = slint::invoke_from_event_loop(move || done(v));
    });
}

/// Izvršava na UI niti (iz bilo koje niti).
pub fn on_ui(f: impl FnOnce() + Send + 'static) {
    let _ = slint::invoke_from_event_loop(f);
}

impl App {
    pub fn ui(&self) -> MainWindow {
        self.ui.upgrade().expect("prozor")
    }

    pub fn metrics(&self) -> Metrics {
        self.metrics.get()
    }

    pub fn top(&self) -> Page {
        *self.stack.borrow().last().unwrap_or(&Page::Home)
    }

    pub fn in_stack(&self, p: Page) -> bool {
        self.stack.borrow().contains(&p)
    }

    // --- poruke ------------------------------------------------------------------------------

    fn show_toast(&self, text: &str, ms: u64) {
        let ui = self.ui();
        let g = ui.global::<AppGlobal>();
        g.set_toast(text.into());
        g.set_toast_shown(true);
        let w = self.ui.clone();
        self.toast_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(ms), move || {
            if let Some(ui) = w.upgrade() {
                ui.global::<AppGlobal>().set_toast_shown(false);
            }
        });
    }

    /// Greška ili objašnjenje (uvek).
    pub fn toast(&self, text: &str) {
        self.show_toast(text, 3500);
    }

    /// Obaveštenje (samo ako su uključena u podešavanjima).
    pub fn notice(&self, text: &str) {
        if self.core.prefs.notifications() {
            self.show_toast(text, 2500);
        }
    }

    // --- navigacija ----------------------------------------------------------------------------

    fn set_top(&self) {
        let top = self.top();
        let ui = self.ui();
        ui.global::<AppGlobal>().set_top(top);
        self.dialogs.borrow_mut().close_silently(&ui);
    }

    /// Otvara stranicu (ako je već u steku, sve iznad nje se zatvara).
    pub fn push(&self, p: Page) {
        let removed: Vec<Page> = {
            let mut st = self.stack.borrow_mut();
            match st.iter().position(|x| *x == p) {
                Some(i) => st.drain(i + 1..).collect(),
                None => {
                    st.push(p);
                    vec![]
                }
            }
        };
        for r in removed.into_iter().rev() {
            self.page_closed(r);
        }
        self.set_top();
    }

    /// Zamenjuje vrh steka (plejer -> izvori sledeće epizode).
    pub fn replace(&self, p: Page) {
        let old = self.stack.borrow_mut().pop();
        if let Some(o) = old {
            if o != p {
                self.page_closed(o);
            }
        }
        if self.in_stack(p) {
            self.push(p);
            return;
        }
        self.stack.borrow_mut().push(p);
        self.set_top();
    }

    /// Zatvara datu stranicu ako je na vrhu.
    pub fn close_page(&self, p: Page) {
        if self.top() == p && self.stack.borrow().len() > 1 {
            self.pop();
        }
    }

    pub fn pop(&self) {
        let old = {
            let mut st = self.stack.borrow_mut();
            if st.len() <= 1 {
                return;
            }
            st.pop()
        };
        if let Some(o) = old {
            self.page_closed(o);
        }
        self.set_top();
        self.page_activated(self.top());
    }

    /// Nazad (Escape, taster nazad na mišu/daljinskom): stranica prvo sama (npr. sakrivanje kontrola).
    pub fn back(&self) {
        if self.dialogs.borrow().is_open() {
            let ui = self.ui();
            self.dialogs.borrow_mut().close_silently(&ui);
            return;
        }
        if self.page_back(self.top()) {
            return;
        }
        self.pop();
    }

    fn page_back(&self, p: Page) -> bool {
        match p {
            Page::Player => crate::player::page::back(self),
            Page::Settings => crate::ui::settings::back(self),
            _ => false,
        }
    }

    fn page_closed(&self, p: Page) {
        match p {
            Page::Search => crate::ui::search::closed(self),
            Page::Detail => crate::ui::detail::closed(self),
            Page::Streams => crate::ui::streams::closed(self),
            Page::Player => crate::player::page::closed(self),
            Page::Library => crate::ui::library::closed(self),
            Page::Discover => crate::ui::discover::closed(self),
            Page::Calendar => crate::ui::calendar::closed(self),
            Page::Downloads => crate::ui::downloads::closed(self),
            _ => {}
        }
    }

    fn page_activated(&self, p: Page) {
        match p {
            Page::Home => crate::ui::home::activated(self),
            Page::Detail => crate::ui::detail::activated(self),
            Page::Library => crate::ui::library::activated(self),
            Page::Calendar => crate::ui::calendar::activated(self),
            Page::Downloads => crate::ui::downloads::activated(self),
            Page::Settings => crate::ui::settings::activated(self),
            _ => {}
        }
    }

    /// Fokus tastature ponovo na stranicu (posle dijaloga i sl.).
    pub fn refocus(&self) {
        let ui = self.ui();
        let g = ui.global::<AppGlobal>();
        g.set_focus_seq(g.get_focus_seq() + 1);
    }

    // --- promene biblioteke / liste (lumo.rev) --------------------------------------------------

    /// Biblioteka, lista ili addoni su promenjeni: oznake na ekranu se osvežavaju (jednom po krugu).
    pub fn bump(&self) {
        if self.rev_pending.replace(true) {
            return;
        }
        slint::Timer::single_shot(Duration::from_millis(0), || {
            let a = app();
            a.rev_pending.set(false);
            crate::ui::home::rev_changed(&a);
            crate::ui::search::rev_changed(&a);
            crate::ui::detail::rev_changed(&a);
            crate::ui::library::rev_changed(&a);
            crate::ui::discover::rev_changed(&a);
            crate::ui::settings::rev_changed(&a);
            crate::ui::addons::rev_changed(&a);
        });
    }

    /// Preuzimanja su se promenila (napredak, stanje): oznake se osvežavaju najviše ~4 puta u sekundi.
    pub fn dl_bump(&self) {
        if self.dl_pending.replace(true) {
            return;
        }
        slint::Timer::single_shot(Duration::from_millis(250), || {
            let a = app();
            a.dl_pending.set(false);
            crate::ui::detail::dl_changed(&a);
            crate::ui::library::dl_changed(&a);
            crate::ui::downloads::dl_changed(&a);
            // završeno/obrisano preuzimanje menja oznake (lumo.rev), napredak ne
            let mut sig: Vec<String> = a.core.downloads.items().into_iter().filter(|i| i.state == lumo_core::downloads::DONE).map(|i| i.id).collect();
            sig.sort();
            let prev = a.dl_done_sig.replace(Some(sig.clone()));
            if prev.is_some_and(|p| p != sig) {
                a.bump();
            }
            #[cfg(target_os = "android")]
            a.downloads_notification();
        });
    }

    /// Android: obaveštenje sa napretkom dok se preuzima (servis drži proces živim), najviše
    /// jednom u 2 s; kad nema aktivnih, servis se gasi.
    #[cfg(target_os = "android")]
    fn downloads_notification(&self) {
        use lumo_core::downloads as dl;
        thread_local! {
            static LAST: Cell<Option<(std::time::Instant, usize)>> = const { Cell::new(None) };
        }
        let active: Vec<dl::Item> = self.core.downloads.items().into_iter().filter(|i| i.state == dl::RUNNING || i.state == dl::QUEUED).collect();
        let n = active.len();
        let now = std::time::Instant::now();
        let last = LAST.with(|l| l.get());
        if let Some((t, ln)) = last {
            if ln == n && n > 0 && now.duration_since(t) < Duration::from_secs(2) {
                return;
            }
            if ln == 0 && n == 0 {
                return;
            }
        } else if n == 0 {
            return;
        }
        LAST.with(|l| l.set(Some((now, n))));
        let first = active.first();
        let title = match first {
            None => lumo_core::i18n::tr("Download", "Preuzimanje").to_string(),
            Some(f) if n == 1 => {
                if f.type_ == "movie" {
                    f.name.clone()
                } else {
                    format!("{} · {}", f.name, f.label.split(" · ").next().unwrap_or(""))
                }
            }
            Some(_) => format!("{}: {n}", lumo_core::i18n::tr("Downloads", "Preuzimanja")),
        };
        let total: i64 = active.iter().map(|i| i.size.max(0)).sum();
        let done: i64 = active.iter().map(|i| i.done.max(0)).sum();
        let pct = if total > 0 { ((done * 100) / total).clamp(0, 100) as i32 } else { -1 };
        let speed: i64 = active.iter().map(|i| i.speed).sum();
        let mut text = if pct >= 0 { format!("{pct} %") } else { lumo_core::i18n::tr("Starting…", "Pokretanje…").to_string() };
        if speed > 0 {
            text.push_str(&format!(" · {}/s", dl::human_size(speed as u64)));
        }
        crate::android::downloads_notification(n, &title, &text, pct);
    }

    // --- tasteri -------------------------------------------------------------------------------

    fn key(&self, page: Page, text: &str, shift: bool, ctrl: bool, repeat: bool) -> bool {
        let k = KeyIn { k: key_of(text), shift, ctrl, repeat, esc: text == "\u{1b}" };
        let handled = match page {
            Page::Home => crate::ui::home::key(self, k),
            Page::Search => crate::ui::search::key(self, k),
            Page::Detail => crate::ui::detail::key(self, k),
            Page::Streams => crate::ui::streams::key(self, k),
            Page::Player => crate::player::page::key(self, k),
            Page::Library => crate::ui::library::key(self, k),
            Page::Discover => crate::ui::discover::key(self, k),
            Page::Calendar => crate::ui::calendar::key(self, k),
            Page::Downloads => crate::ui::downloads::key(self, k),
            Page::Settings => crate::ui::settings::key(self, k),
            Page::Addons => crate::ui::addons::key(self, k),
        };
        if handled {
            return true;
        }
        // F11: ceo ekran (svuda, desktop)
        if k.k == K::F11 && !cfg!(target_os = "android") {
            let ui = self.ui();
            let on = !ui.window().is_fullscreen();
            set_fullscreen(&ui, on);
            return true;
        }
        if k.k == K::Back {
            // Android: "nazad" na početnoj (bez dijaloga) izlazi iz aplikacije, kao ranije
            if cfg!(target_os = "android") && self.at_root() {
                return false;
            }
            self.back();
            return true;
        }
        false
    }

    /// Početna stranica bez otvorenog dijaloga (ništa da se zatvori tasterom "nazad").
    fn at_root(&self) -> bool {
        self.stack.borrow().len() <= 1 && !self.dialogs.borrow().is_open()
    }

    fn size_changed(&self, w: f32, h: f32) {
        let mut m = self.metrics.get();
        m.width = w;
        m.height = h;
        let ui = self.ui();
        #[cfg(not(target_os = "android"))]
        winstate::remember(&ui, w, h);
        let scale = if android_ui() {
            1.0
        } else {
            // Kao Main.qml: veličina interfejsa prati ekran, a ne prozor; tek kad je prozor mnogo
            // manji od ekrana, sve se smanji da raspored stane (najmanje ~1000×600 tačaka dizajna).
            let (sw, sh) = screen_size_logical(&ui).unwrap_or((w, h));
            let screen_scale = (sh * 0.94 / 860.0).min(sw / 1400.0);
            let fit = (w / 1000.0).min(h / 600.0);
            screen_scale.min(fit).clamp(0.85, 1.7)
        };
        if (scale - m.scale).abs() > 0.001 {
            m.scale = scale;
            ui.global::<Theme>().set_scale(scale);
        }
        let phone = android_ui() && w < 600.0;
        m.phone = phone;
        self.metrics.set(m);
        ui.global::<AppGlobal>().set_phone(phone);
        ui.global::<Theme>().set_phone(phone);
    }
}

/// Android raspored (na računaru samo za proveru: LUMO_ANDROID_UI=1 prikazuje TV/telefon izgled).
pub fn android_ui() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| cfg!(target_os = "android") || std::env::var_os("LUMO_ANDROID_UI").is_some())
}

/// Veličina ekrana (monitora) u logičkim tačkama.
fn screen_size_logical(ui: &MainWindow) -> Option<(f32, f32)> {
    #[cfg(not(target_os = "android"))]
    {
        use slint::winit_030::WinitWindowAccessor;
        let r = ui.window().with_winit_window(|w| {
            let m = w.current_monitor()?;
            let s = m.size();
            let f = m.scale_factor();
            Some(((s.width as f64 / f) as f32, (s.height as f64 / f) as f32))
        });
        return r.flatten();
    }
    #[allow(unreachable_code)]
    {
        let _ = ui;
        None
    }
}

// ------------------------------------------------------------------------------------------------
// Točkić miša i taster "nazad" na mišu (desktop)

/// Veći korak točkića (150 dp po zupcu, kao Main.qml; Slint sam pomera 60 px) i glatko klizanje
/// (Flickable animira). Shift + točkić = vodoravno. Dodirna tabla (piksel po piksel) ostaje kako jeste.
#[cfg(not(target_os = "android"))]
fn install_winit_hooks(ui: &MainWindow) {
    use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
    let cursor = Cell::new((0.0f32, 0.0f32));
    let shift = Cell::new(false);
    ui.window().on_winit_window_event(move |w, ev| {
        use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent as WE};
        match ev {
            WE::CursorMoved { position, .. } => {
                let p = position.to_logical::<f32>(w.scale_factor() as f64);
                cursor.set((p.x, p.y));
                crate::player::page::pointer_moved(p.x, p.y);
                EventResult::Propagate
            }
            WE::ModifiersChanged(m) => {
                shift.set(m.state().shift_key());
                EventResult::Propagate
            }
            WE::MouseWheel { delta: MouseScrollDelta::LineDelta(lx, ly), .. } => {
                let step = try_app().map(|a| a.metrics().dp(150.0)).unwrap_or(150.0);
                let (mut dx, mut dy) = (*lx, *ly);
                if dx == 0.0 && shift.get() {
                    dx = dy;
                    dy = 0.0;
                }
                let (x, y) = cursor.get();
                w.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                    position: slint::LogicalPosition::new(x, y),
                    delta_x: dx * step,
                    delta_y: dy * step,
                });
                EventResult::PreventDefault
            }
            WE::MouseInput { state: ElementState::Pressed, button: MouseButton::Back, .. } => {
                if let Some(a) = try_app() {
                    a.back();
                }
                EventResult::PreventDefault
            }
            _ => EventResult::Propagate,
        }
    });
}

// ------------------------------------------------------------------------------------------------
// Pokretanje

pub fn start(ui: &MainWindow, core: Arc<Core>) -> Rc<App> {
    let a = Rc::new(App {
        ui: ui.as_weak(),
        core: core.clone(),
        stack: RefCell::new(vec![Page::Home]),
        toast_timer: slint::Timer::default(),
        metrics: Cell::new(Metrics { scale: 1.0, width: 1280.0, height: 760.0, phone: false }),
        dialogs: RefCell::new(Dialogs::default()),
        home: RefCell::new(Default::default()),
        search: RefCell::new(Default::default()),
        detail: RefCell::new(Default::default()),
        streams: RefCell::new(crate::ui::streams::StreamsList::new(crate::ui::streams::Owner::Page)),
        streams_page_zone: Cell::new(0),
        stream_quality: RefCell::new(String::new()),
        player: RefCell::new(crate::player::controller::Player::new(core.clone(), ui.as_weak())),
        library: RefCell::new(Default::default()),
        discover: RefCell::new(Default::default()),
        calendar: RefCell::new(Default::default()),
        downloads: RefCell::new(Default::default()),
        settings: RefCell::new(Default::default()),
        addons: RefCell::new(Default::default()),
        update: RefCell::new(Default::default()),
        rev_pending: Cell::new(false),
        dl_pending: Cell::new(false),
        dl_done_sig: RefCell::new(None),
    });
    APP.with(|x| *x.borrow_mut() = Some(a.clone()));

    let g = ui.global::<AppGlobal>();
    g.set_android(android_ui());
    g.on_back(|| app().back());
    g.on_size_changed(|w, h| app().size_changed(w, h));
    ui.global::<Tr>().set_sr(lumo_core::i18n::is_sr());
    ui.global::<Theme>().set_ultra(core.prefs.ultra_performance());
    if core.prefs.ultra_performance() {
        crate::ui::images::set_low_memory(true);
    }
    ui.global::<Theme>().set_tv(false);
    ui.global::<Keys>().on_key(|p, t, s, c, r| app().key(p, t.as_str(), s, c, r));
    ui.global::<Keys>().on_release(|p, t| {
        if p == Page::Player {
            crate::player::page::release(&app(), t.as_str());
        }
    });
    #[cfg(not(target_os = "android"))]
    {
        install_winit_hooks(ui);
        winstate::restore(ui, &core.prefs);
        let weak = ui.as_weak();
        ui.window().on_close_requested(move || {
            if let (Some(ui), Some(a)) = (weak.upgrade(), try_app()) {
                winstate::save(&ui, &a.core.prefs);
            }
            slint::CloseRequestResponse::HideWindow
        });
    }
    crate::ui::images_bind(ui);
    crate::ui::dialogs::bind(ui);
    crate::ui::home::bind(ui);
    crate::ui::search::bind(ui);
    crate::ui::detail::bind(ui);
    crate::ui::streams::bind(ui);
    crate::ui::library::bind(ui);
    crate::ui::discover::bind(ui);
    crate::ui::calendar::bind(ui);
    crate::ui::downloads::bind(ui);
    crate::ui::settings::bind(ui);
    crate::ui::addons::bind(ui);
    crate::ui::update::bind(ui);
    crate::player::page::bind(ui);
    crate::player::video::install(ui);
    crate::player::video::set_on_event(|e| {
        crate::player::controller::later(move || crate::player::controller::with_player(|p| p.video_event(e)));
    });

    // promene sa Stremio naloga (drugi uređaj)
    core.stremio.set_on_applied(|res| {
        let changed = res.changed_local > 0;
        let restored = res.restored > 0;
        on_ui(move || {
            let a = app();
            if changed {
                a.bump();
                crate::ui::home::sync_applied(&a);
            }
            crate::ui::calendar::sync_applied(&a);
            crate::ui::settings::rev_changed(&a);
            if restored {
                a.toast(lumo_core::i18n::tr(
                    "My list and watch history were restored from your Stremio account (local data was corrupted or many items disappeared at once).",
                    "Moja lista i istorija gledanja su vraćene sa Stremio naloga (lokalni podaci su bili oštećeni ili je odjednom nestalo više stavki).",
                ));
            }
        });
    });
    // svaka promena biblioteke i liste osvežava oznake na ekranu (lumo.rev)
    core.library.add_listener(|_| on_ui(|| app().bump()));
    core.watchlist.add_listener(|_| on_ui(|| app().bump()));
    core.downloads.set_on_change(|| on_ui(|| app().dl_bump()));
    let size = ui.window().size().to_logical(ui.window().scale_factor());
    a.size_changed(size.width, size.height);
    crate::ui::home::build(&a);
    core.stremio.start();
    // nastavak preuzimanja prekinutih zatvaranjem aplikacije
    {
        let c = core.clone();
        slint::Timer::single_shot(Duration::from_millis(3000), move || c.downloads.start_pending());
    }
    // provera nove verzije na GitHub-u pri svakom pokretanju aplikacije
    slint::Timer::single_shot(Duration::from_millis(2000), || {
        if let Some(a) = try_app() {
            crate::ui::update::startup_check(&a);
        }
    });
    // Android: dodir na obaveštenje pre nego što je aplikacija bila pokrenuta
    #[cfg(target_os = "android")]
    slint::Timer::single_shot(Duration::from_millis(0), crate::android::open_pending);
    // Na računaru: mpv i video izlaz unapred; na Androidu tek pri puštanju ugrađenim plejerom (štedi ~30+ MB RAM-a)
    #[cfg(not(target_os = "android"))]
    slint::Timer::single_shot(Duration::from_millis(1500), || crate::player::controller::with_player(|p| p.warm_up()));
    a
}

/// Android: aplikacija ide u pozadinu / vraća se (Home, drugi program, eksterni plejer).
/// U pozadini se plejer pauzira, napredak čuva, a keš slika u RAM-u oslobađa; po povratku se
/// vidljive slike učitavaju sa lokalnog diska i video nastavlja ako je išao.
pub fn app_visible(visible: bool) {
    let Some(a) = try_app() else { return };
    thread_local! {
        static WAS_PLAYING: Cell<bool> = const { Cell::new(false) };
    }
    let ui = a.ui.upgrade();
    if visible {
        crate::ui::images::set_suspended(ui.as_ref(), false);
        // Lumo je ponovo na ekranu: proces više ne mora da se štiti servisom za torrent
        crate::platform::torrent_service(false);
        if WAS_PLAYING.with(|w| w.replace(false)) && a.top() == Page::Player {
            // video izlaz se ponovo pravi sa prvim iscrtavanjem: kratko sačekati
            slint::Timer::single_shot(Duration::from_millis(600), || {
                crate::player::controller::with_player(|p| p.play());
            });
        }
    } else {
        if a.top() == Page::Player {
            let playing = crate::player::controller::with_player(|p| p.is_playing());
            WAS_PLAYING.with(|w| w.set(playing));
            crate::player::controller::with_player(|p| p.background());
        } else {
            crate::player::controller::with_player(|p| p.release_mpv());
        }
        crate::ui::images::set_suspended(ui.as_ref(), true);
        a.core.cache_clear();
        lumo_core::torrent::engine().trim_idle();
        #[cfg(target_os = "android")]
        crate::android::purge_allocator();
        // sve na disk odmah (Android ume da ugasi proces u pozadini bez upozorenja)
        let core = a.core.clone();
        std::thread::spawn(move || {
            core.library.flush(2.0);
            core.watchlist.flush(2.0);
        });
    }
}

/// Android: sigurnosno buđenje prikaza slika pri povratku u fokus (Resume).
pub fn app_resumed() {
    if let Some(a) = try_app() {
        let ui = a.ui.upgrade();
        crate::ui::images::set_suspended(ui.as_ref(), false);
    }
}

/// Android `onTrimMemory(level)` / `onLowMemory()`: prilagođeno oslobađanje RAM-a bez gubitka stanja.
pub fn trim_memory(level: i32) {
    lumo_core::torrent::engine().trim_idle();
    if let Some(a) = try_app() {
        a.core.cache_clear();
        if a.top() != Page::Player {
            crate::player::controller::with_player(|p| p.release_mpv());
        }
    }
    let im = crate::ui::images::images();
    let mut g = im.borrow_mut();
    if level >= 15 {
        // RUNNING_CRITICAL (15), UI_HIDDEN (20), BACKGROUND (40+), onLowMemory (80)
        g.clear();
    } else if level >= 5 {
        // RUNNING_MODERATE (5) -> 50 %, RUNNING_LOW (10) -> 25 % najnovijih slika na ekranu
        g.trim_to_fraction(if level >= 10 { 4 } else { 2 });
    }
    drop(g);
    #[cfg(target_os = "android")]
    crate::android::purge_allocator();
}

/// Android: sistemu fali memorije — slike iz memorije i keš detalja se oslobađaju.
pub fn low_memory() {
    trim_memory(80);
}

/// Ceo ekran (desktop); na Androidu je aplikacija uvek preko celog ekrana.
pub fn set_fullscreen(ui: &MainWindow, on: bool) {
    if cfg!(target_os = "android") {
        return;
    }
    #[cfg(not(target_os = "android"))]
    if on && !ui.window().is_fullscreen() {
        winstate::before_fullscreen(ui);
    }
    ui.window().set_fullscreen(on);
    ui.global::<AppGlobal>().set_fullscreen(on);
}

// ------------------------------------------------------------------------------------------------
// Prozor (desktop): otvara se kao pri poslednjem zatvaranju (veličina, maksimizovan)

#[cfg(not(target_os = "android"))]
pub mod winstate {
    use crate::MainWindow;
    use lumo_core::prefs::Prefs;
    use serde_json::{json, Map, Value};
    use slint::ComponentHandle;
    use std::cell::Cell;
    use std::time::Duration;

    thread_local! {
        /// poslednja veličina prozora koji nije maksimizovan ni preko celog ekrana (logičke tačke)
        static NORMAL: Cell<(f32, f32)> = const { Cell::new((0.0, 0.0)) };
        /// bio je maksimizovan pre celog ekrana
        static WAS_MAX: Cell<bool> = const { Cell::new(false) };
    }

    pub fn remember(ui: &MainWindow, w: f32, h: f32) {
        let win = ui.window();
        if !win.is_maximized() && !win.is_fullscreen() && w > 0.0 && h > 0.0 {
            NORMAL.with(|n| n.set((w, h)));
        }
    }

    pub fn before_fullscreen(ui: &MainWindow) {
        WAS_MAX.with(|m| m.set(ui.window().is_maximized()));
    }

    /// Pre prikazivanja prozora: sačuvana veličina; maksimizovan i ograničenje na ekran posle prikaza.
    pub fn restore(ui: &MainWindow, prefs: &Prefs) {
        let g = prefs.window_geometry();
        let num = |k: &str| g.get(k).and_then(Value::as_f64).unwrap_or(0.0) as f32;
        let (w, h) = (num("w"), num("h"));
        let maximized = g.get("maximized").and_then(Value::as_bool).unwrap_or(false);
        if w > 0.0 && h > 0.0 {
            let (w, h) = (w.max(860.0), h.max(500.0));
            ui.window().set_size(slint::LogicalSize::new(w, h));
            NORMAL.with(|n| n.set((w, h)));
        }
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::from_millis(0), move || {
            let Some(ui) = weak.upgrade() else { return };
            // ne veće od ekrana (npr. sačuvano na većem monitoru)
            if let Some((sw, sh)) = super::screen_size_logical(&ui) {
                let s = ui.window().size().to_logical(ui.window().scale_factor());
                if s.width > sw || s.height > sh - 40.0 {
                    ui.window().set_size(slint::LogicalSize::new(s.width.min(sw), s.height.min(sh - 40.0)));
                }
            }
            if maximized {
                ui.window().set_maximized(true);
            }
        });
    }

    pub fn save(ui: &MainWindow, prefs: &Prefs) {
        let win = ui.window();
        let (mut w, mut h) = NORMAL.with(|n| n.get());
        if w <= 0.0 || h <= 0.0 {
            let s = win.size().to_logical(win.scale_factor());
            (w, h) = (s.width, s.height);
        }
        let maximized = win.is_maximized() || (win.is_fullscreen() && WAS_MAX.with(|m| m.get()));
        let mut m = Map::new();
        m.insert("w".into(), json!(w.round() as i64));
        m.insert("h".into(), json!(h.round() as i64));
        m.insert("maximized".into(), json!(maximized));
        prefs.set_window_geometry(m);
    }
}
