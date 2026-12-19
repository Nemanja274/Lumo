//! Addoni (AddonsPage.qml): dodavanje preko linka, uvoz iz Stremio naloga, osvežavanje, redosled.

use crate::app::{app, spawn, App, KeyIn, K};
use crate::ui::dialogs::{self, Action, LoginOpts};
use crate::{AddonRow, AddonsState, MainWindow, Page};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::rc::Rc;

#[derive(Clone)]
struct Item {
    url: String,
    plain_name: String,
}

pub struct Addons {
    items: Vec<Item>,
    model: Rc<VecModel<AddonRow>>,
    /// 0 nazad, 1 dugmad (0 dodaj, 1 uvezi, 2 osveži), 2 spisak
    zone: i32,
    index: i32,
    current: i32,
    status: String,
}

impl Default for Addons {
    fn default() -> Self {
        Addons { items: vec![], model: Rc::new(VecModel::default()), zone: 1, index: 0, current: 0, status: String::new() }
    }
}

fn push(a: &App) {
    let ui = a.ui();
    let g = ui.global::<AddonsState>();
    let s = a.addons.borrow();
    g.set_zone(s.zone);
    g.set_index(s.index);
    g.set_current(s.current);
    g.set_status(s.status.as_str().into());
}

/// s_addons: naziv sa verzijom, opis (ili link) i šta addon daje.
fn refresh_list(a: &App) {
    let all = a.core.store.all();
    let mut items = vec![];
    let mut rows = vec![];
    for ad in all.iter() {
        let m = &ad.manifest;
        let has = |n: &str| m.resources.iter().any(|r| r.name == n);
        let mut caps = vec![];
        if !m.catalogs.is_empty() {
            caps.push(lumo_core::i18n::tr("Catalogs", "Katalozi"));
        }
        if has("meta") {
            caps.push(lumo_core::i18n::tr("Details", "Detalji"));
        }
        if has("stream") {
            caps.push(lumo_core::i18n::tr("Streams", "Izvori"));
        }
        if has("subtitles") {
            caps.push(lumo_core::i18n::tr("Subtitles", "Titlovi"));
        }
        if m.configuration_required {
            caps.push(lumo_core::i18n::tr("⚠ requires configuration", "⚠ zahteva konfiguraciju"));
        }
        rows.push(AddonRow {
            name: if m.version.is_empty() { m.name.clone() } else { format!("{}  v{}", m.name, m.version) }.into(),
            description: m.description.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| ad.transport_url.clone()).into(),
            caps: caps.join(" · ").into(),
        });
        items.push(Item { url: ad.transport_url.clone(), plain_name: m.name.clone() });
    }
    {
        let mut s = a.addons.borrow_mut();
        let n = items.len() as i32;
        s.model.set_vec(rows);
        s.items = items;
        s.current = s.current.min(n - 1).max(0);
        if s.zone == 2 && n == 0 {
            s.zone = 1;
        }
    }
    push(a);
}

fn set_status(a: &App, t: &str) {
    a.addons.borrow_mut().status = t.to_string();
    push(a);
}

pub fn open(a: &App) {
    {
        let mut s = a.addons.borrow_mut();
        s.zone = 1;
        s.index = 0;
        s.current = 0;
        s.status.clear();
    }
    a.push(Page::Addons);
    refresh_list(a);
}

/// Promene addona (npr. osveženi manifesti u pozadini).
pub fn rev_changed(a: &App) {
    if a.in_stack(Page::Addons) {
        refresh_list(a);
    }
}

fn done_msg(r: Result<String, String>, err_prefix: &str, fallback: &str) {
    let a = app();
    match r {
        Ok(msg) => set_status(&a, &msg),
        Err(e) => set_status(&a, &format!("{err_prefix}{}", if e.is_empty() { fallback.to_string() } else { e })),
    }
    a.bump();
    if a.in_stack(Page::Addons) {
        refresh_list(&a);
    }
}

fn install(a: &App, url: String) {
    use lumo_core::i18n::tr;
    set_status(a, tr("Installing…", "Instaliram…"));
    let core = a.core.clone();
    spawn(
        lumo_core::pool::net(),
        move || core.store.install(&url).map(|ad| format!("{}: {}", tr("Installed", "Instaliran"), ad.name())).map_err(|e| e.to_string()),
        |r| done_msg(r, tr("Error: ", "Greška: "), tr("addon unavailable", "addon nije dostupan")),
    );
}

fn import_account(a: &App, email: String, pass: String) {
    use lumo_core::i18n::{is_sr, tr};
    if email.trim().is_empty() || pass.is_empty() {
        return;
    }
    set_status(a, tr("Signing in to Stremio…", "Prijavljivanje na Stremio…"));
    let core = a.core.clone();
    spawn(
        lumo_core::pool::net(),
        move || {
            let entries = lumo_core::stremio::api::fetch_addons(email.trim(), &pass).map_err(|e| e.to_string())?;
            let total = entries.len();
            let n = core.store.import_all(entries);
            Ok(if is_sr() {
                format!("Uvezeno novih addona: {n} (ukupno u nalogu: {total})")
            } else {
                format!("Imported {n} new addons (total on account: {total})")
            })
        },
        |r| done_msg(r, tr("Import failed: ", "Uvoz nije uspeo: "), tr("error", "greška")),
    );
}

/// Povezan Stremio nalog: addoni bez ponovne prijave.
fn import_session(a: &App) {
    use lumo_core::i18n::{is_sr, tr};
    set_status(a, tr("Fetching addons from Stremio account…", "Preuzimam addone sa Stremio naloga…"));
    let core = a.core.clone();
    spawn(
        lumo_core::pool::net(),
        move || {
            let key = core.stremio.auth_key().ok_or_else(|| tr("Not signed in to Stremio", "Nisi prijavljen na Stremio").to_string())?;
            let entries = lumo_core::stremio::api::addon_collection(&key).map_err(|e| e.to_string())?;
            let total = entries.len();
            let n = core.store.import_all(entries);
            Ok(if is_sr() {
                format!("Uvezeno novih addona: {n} (ukupno u nalogu: {total})")
            } else {
                format!("Imported {n} new addons (total on account: {total})")
            })
        },
        |r| done_msg(r, tr("Import failed: ", "Uvoz nije uspeo: "), tr("error", "greška")),
    );
}

fn refresh_manifests(a: &App) {
    use lumo_core::i18n::{is_sr, tr};
    set_status(a, tr("Refreshing…", "Osvežavam…"));
    let core = a.core.clone();
    spawn(
        lumo_core::pool::bg(),
        move || {
            let n = core.store.refresh_manifests();
            if n > 0 {
                if is_sr() { format!("Ažurirano addona: {n}") } else { format!("Updated addons: {n}") }
            } else {
                tr("All addons are up to date.", "Svi addoni su ažurni.").to_string()
            }
        },
        |msg| done_msg(Ok(msg), "", ""),
    );
}

fn press_button(a: &App, i: i32) {
    match i {
        0 => dialogs::input(lumo_core::i18n::tr("Add addon", "Dodaj addon"), "https://…/manifest.json", "", false, |url| {
            if !url.trim().is_empty() {
                install(&app(), url.trim().to_string());
            }
        }),
        1 => {
            if a.core.stremio.logged_in() {
                import_session(a);
            } else {
                dialogs::login(|email, pass| import_account(&app(), email, pass), LoginOpts::default());
            }
        }
        _ => refresh_manifests(a),
    }
}

fn addon_menu(a: &App, i: i32) {
    use lumo_core::i18n::{is_sr, tr};
    let Some(it) = a.addons.borrow().items.get(i.max(0) as usize).cloned() else { return };
    let (u1, u2, u3) = (it.url.clone(), it.url.clone(), it.url.clone());
    let name = it.plain_name.clone();
    let opts: Vec<(String, Action)> = vec![
        (
            tr("Move up", "Pomeri gore").into(),
            Box::new(move || {
                let a = app();
                a.core.store.move_by(&u1, -1);
                {
                    let mut s = a.addons.borrow_mut();
                    s.current = (s.current - 1).max(0);
                }
                a.bump();
                refresh_list(&a);
            }),
        ),
        (
            tr("Move down", "Pomeri dole").into(),
            Box::new(move || {
                let a = app();
                a.core.store.move_by(&u2, 1);
                {
                    let mut s = a.addons.borrow_mut();
                    let n = s.items.len() as i32;
                    s.current = (s.current + 1).min(n - 1).max(0);
                }
                a.bump();
                refresh_list(&a);
            }),
        ),
        (
            tr("Remove", "Ukloni").into(),
            Box::new(move || {
                let msg = if is_sr() { format!("Ukloniti „{name}“?") } else { format!("Remove \"{name}\"?") };
                dialogs::confirm(tr("Remove addon", "Ukloni addon"), &msg, tr("Remove", "Ukloni"), move || {
                    let a = app();
                    a.core.store.remove(&u3);
                    a.bump();
                    refresh_list(&a);
                });
            }),
        ),
    ];
    dialogs::menu(&it.plain_name, opts);
}

pub fn bind(ui: &MainWindow) {
    let g = ui.global::<AddonsState>();
    g.set_addons(ModelRc::from(app().addons.borrow().model.clone()));
    g.on_back(|| app().back());
    fn btn(i: i32) {
        let a = app();
        {
            let mut s = a.addons.borrow_mut();
            s.zone = 1;
            s.index = i;
        }
        push(&a);
        press_button(&a, i);
    }
    g.on_add(|| btn(0));
    g.on_import(|| btn(1));
    g.on_refresh(|| btn(2));
    g.on_pick(|i| {
        let a = app();
        {
            let mut s = a.addons.borrow_mut();
            s.zone = 2;
            s.current = i;
        }
        push(&a);
        addon_menu(&a, i);
    });
}

pub fn key(a: &App, k: KeyIn) -> bool {
    let (zone, index, cur, n) = {
        let s = a.addons.borrow();
        (s.zone, s.index, s.current, s.items.len() as i32)
    };
    let phone = a.metrics().phone;
    {
        let mut s = a.addons.borrow_mut();
        match zone {
            0 => match k.k {
                K::Down => {
                    s.zone = 1;
                    s.index = 0;
                }
                K::Ok | K::Space => {
                    drop(s);
                    a.back();
                    return true;
                }
                K::Up | K::Left | K::Right => {}
                _ => return false,
            },
            1 => match k.k {
                K::Up => {
                    if index == 0 {
                        s.zone = 0;
                    } else {
                        s.index -= 1;
                    }
                }
                K::Down => {
                    if index < 2 {
                        s.index += 1;
                    } else if phone && n > 0 {
                        // telefon: spisak je ispod dugmadi
                        s.zone = 2;
                    }
                }
                K::Right => {
                    if !phone && n > 0 {
                        s.zone = 2;
                    }
                }
                K::Ok | K::Space => {
                    drop(s);
                    press_button(a, index);
                    return true;
                }
                K::Left => {}
                _ => return false,
            },
            _ => match k.k {
                K::Up => {
                    if cur <= 0 {
                        if phone {
                            s.zone = 1;
                            s.index = 2;
                        }
                    } else {
                        s.current -= 1;
                    }
                }
                K::Down => {
                    if cur + 1 < n {
                        s.current += 1;
                    }
                }
                K::Left => {
                    if !phone {
                        s.zone = 1;
                    }
                }
                K::PageDown => s.current = (cur + 5).min(n - 1).max(0),
                K::PageUp => s.current = (cur - 5).max(0),
                K::Ok | K::Menu => {
                    drop(s);
                    addon_menu(a, cur);
                    return true;
                }
                K::Right => {}
                _ => return false,
            },
        }
    }
    push(a);
    true
}
