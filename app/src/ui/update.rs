//! Automatsko i ručno ažuriranje putem GitHub Releases (Windows, CachyOS / Linux, Android).
//!
//! - Pri svakom pokretanju aplikacije proverava se najnovija verzija u pozadini.
//! - Ako postoji novija verzija i korisnik nije zatvorio obaveštenje u ovoj verziji, prikazuje se
//!   trajno obaveštenje u donjem desnom uglu (bez automatskog gašenja, sa X dugmetom).
//! - Klik na X trajno skriva obaveštenje dok se aplikacija ne ažurira na noviju verziju.
//! - Ručna provera u Podešavanjima (na samom dnu) uvek radi proveru i otvara dijalog ažuriranja.

use crate::app::{app, on_ui, spawn, try_app, App};
use crate::platform::InstallOutcome;
use crate::ui::dialogs::{self, Action};
use crate::{App as AppGlobal, MainWindow};
use lumo_core::downloads::human_size;
use lumo_core::update::{self, CheckResult, ReleaseInfo, CURRENT_VERSION};
use slint::ComponentHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
enum Status {
    #[default]
    Idle,
    NotConfigured,
    Checking,
    UpToDate,
    Available,
    Downloading {
        done: u64,
        total: u64,
    },
    Installing,
    Error(String),
}

#[derive(Default)]
pub struct Update {
    status: Status,
    release: Option<ReleaseInfo>,
    cancel: Option<Arc<AtomicBool>>,
    banner_shown: bool,
}

fn is_dismissed_for_current(a: &App) -> bool {
    a.core.prefs.update_dismissed_from() == CURRENT_VERSION
}

fn sync_banner(a: &App) {
    let ui = a.ui();
    let g = ui.global::<AppGlobal>();
    let u = a.update.borrow();
    if !u.banner_shown {
        g.set_update_shown(false);
        g.set_update_busy(false);
        return;
    }
    let ver = u.release.as_ref().map(|r| r.version.as_str()).unwrap_or("");
    let (title, sub, busy) = match &u.status {
        Status::Downloading { done, total } => {
            let sub = if *total > 0 {
                let pct = ((*done as u128 * 100) / *total as u128).min(100);
                format!("Preuzimanje {pct} % · {} / {}", human_size(*done), human_size(*total))
            } else if *done > 0 {
                format!("Preuzimanje · {}", human_size(*done))
            } else {
                "Pokretanje preuzimanja…".to_string()
            };
            (format!("Ažuriranje na v{ver}"), sub, true)
        }
        Status::Installing => (format!("Ažuriranje na v{ver}"), "Pokretanje instalacije…".to_string(), true),
        Status::Available => (format!("Nova verzija v{ver}"), "Klikni za ažuriranje".to_string(), false),
        _ => {
            g.set_update_shown(false);
            g.set_update_busy(false);
            return;
        }
    };
    g.set_update_title(title.into());
    g.set_update_subtitle(sub.into());
    g.set_update_busy(busy);
    g.set_update_shown(true);
}

fn refresh_ui(a: &App) {
    sync_banner(a);
    crate::ui::settings::rev_changed(a);
}

/// Tekst i opis za red „Proveri ažuriranja“ na dnu stranice Podešavanja.
pub fn settings_row(a: &App) -> (String, String) {
    let u = a.update.borrow();
    let rel_ver = u.release.as_ref().map(|r| r.version.as_str()).unwrap_or("");
    match &u.status {
        Status::Idle => {
            if !update::is_configured() {
                ("Nije podešeno".into(), format!("GitHub link za ažuriranje još nije podešen (verzija v{CURRENT_VERSION})."))
            } else {
                ("Proveri".into(), format!("Automatska provera pri pokretanju putem GitHub-a (trenutno v{CURRENT_VERSION})."))
            }
        }
        Status::NotConfigured => ("Nije podešeno".into(), format!("GitHub link za ažuriranje još nije podešen (verzija v{CURRENT_VERSION}).")),
        Status::Checking => ("Proveravam…".into(), "Provera najnovije verzije na GitHub-u…".into()),
        Status::UpToDate => ("Ažurno".into(), format!("Imaš najnoviju verziju (v{CURRENT_VERSION}). Klikni za ponovnu proveru.")),
        Status::Available => (format!("Nova v{rel_ver}"), format!("Dostupna je verzija v{rel_ver} (trenutno v{CURRENT_VERSION}) — klikni za instalaciju.")),
        Status::Downloading { done, total } => {
            let v = if *total > 0 {
                let pct = ((*done as u128 * 100) / *total as u128).min(100);
                format!("{pct} %")
            } else {
                "Preuzimanje…".into()
            };
            (v, format!("Preuzimanje verzije v{rel_ver}… Klikni za opcije."))
        }
        Status::Installing => ("Instalacija…".into(), format!("Pokreće se instalacija verzije v{rel_ver}…")),
        Status::Error(e) => ("Proveri ponovo".into(), format!("Poslednja provera nije uspela: {e}")),
    }
}

pub fn bind(ui: &MainWindow) {
    let g = ui.global::<AppGlobal>();
    g.on_update_open(|| open_from_banner(&app()));
    g.on_update_dismiss(|| dismiss(&app()));
}

/// Automatska provera pri pokretanju aplikacije (tiho u pozadini).
pub fn startup_check(a: &App) {
    // Ako je aplikacija ažurirana na noviju verziju, očisti stari zapis o zatvaranju obaveštenja.
    let prev_dismissed = a.core.prefs.update_dismissed_from();
    if !prev_dismissed.is_empty() && prev_dismissed != CURRENT_VERSION {
        a.core.prefs.set_update_dismissed_from("");
    }

    if !update::is_configured() {
        a.update.borrow_mut().status = Status::NotConfigured;
        return;
    }

    // Ne pokreći duplu proveru ako je korisnik već kliknuo ručnu proveru.
    if matches!(a.update.borrow().status, Status::Checking | Status::Downloading { .. } | Status::Installing) {
        return;
    }

    spawn(lumo_core::pool::bg(), update::check_latest, |res| {
        let Some(a) = try_app() else { return };
        // Ako je korisnik u međuvremenu već pokrenuo preuzimanje/instalaciju, ne diraj stanje.
        if matches!(a.update.borrow().status, Status::Downloading { .. } | Status::Installing) {
            return;
        }
        match res {
            Ok(CheckResult::NotConfigured) => {
                a.update.borrow_mut().status = Status::NotConfigured;
            }
            Ok(CheckResult::UpToDate(_)) => {
                let mut u = a.update.borrow_mut();
                u.status = Status::UpToDate;
                u.release = None;
                u.banner_shown = false;
            }
            Ok(CheckResult::Available(rel)) => {
                let show = !is_dismissed_for_current(&a);
                let mut u = a.update.borrow_mut();
                u.status = Status::Available;
                u.release = Some(rel);
                u.banner_shown = show;
            }
            Err(_) => {
                // Pri pokretanju bez mreže ne prikazujemo grešku.
            }
        }
        refresh_ui(&a);
    });
}

/// Ručna provera ažuriranja (iz Podešavanja, skroz dole).
pub fn manual_check(a: &App) {
    let existing = {
        let u = a.update.borrow();
        match &u.status {
            Status::Checking => {
                a.toast("Provera ažuriranja je već u toku…");
                return;
            }
            Status::Downloading { .. } => {
                drop(u);
                open_download_dialog(a);
                return;
            }
            Status::Installing => {
                a.toast("Instalacija ažuriranja je u toku…");
                return;
            }
            Status::Available => u.release.clone(),
            _ => None,
        }
    };
    if let Some(rel) = existing {
        show_update_dialog(a, rel);
        return;
    }

    if !update::is_configured() {
        a.update.borrow_mut().status = Status::NotConfigured;
        refresh_ui(a);
        a.toast("GitHub link za ažuriranje još nije podešen.");
        return;
    }

    a.update.borrow_mut().status = Status::Checking;
    refresh_ui(a);

    spawn(lumo_core::pool::bg(), update::check_latest, |res| {
        let Some(a) = try_app() else { return };
        match res {
            Ok(CheckResult::NotConfigured) => {
                a.update.borrow_mut().status = Status::NotConfigured;
                refresh_ui(&a);
                a.toast("GitHub link za ažuriranje još nije podešen.");
            }
            Ok(CheckResult::UpToDate(v)) => {
                {
                    let mut u = a.update.borrow_mut();
                    u.status = Status::UpToDate;
                    u.release = None;
                    u.banner_shown = false;
                }
                refresh_ui(&a);
                a.toast(&format!("Lumo je ažuran (v{v})."));
            }
            Ok(CheckResult::Available(rel)) => {
                let dismissed = is_dismissed_for_current(&a);
                {
                    let mut u = a.update.borrow_mut();
                    u.status = Status::Available;
                    u.release = Some(rel.clone());
                    // Ako je korisnik ranije kliknuo X na obaveštenju, ne palimo ga ponovo.
                    if !dismissed {
                        u.banner_shown = true;
                    }
                }
                refresh_ui(&a);
                show_update_dialog(&a, rel);
            }
            Err(e) => {
                a.update.borrow_mut().status = Status::Error(e.clone());
                refresh_ui(&a);
                a.toast(&format!("Provera ažuriranja nije uspela: {e}"));
            }
        }
    });
}

/// Klik na X na obaveštenju u donjem desnom uglu:
/// - ako traje preuzimanje: otkazuje preuzimanje i skriva obaveštenje;
/// - inače: trajno skriva obaveštenje za trenutnu verziju (ne pojavljuje se ponovo do ažuriranja).
pub fn dismiss(a: &App) {
    let was_busy = {
        let mut u = a.update.borrow_mut();
        u.banner_shown = false;
        if let Some(c) = u.cancel.take() {
            c.store(true, Ordering::Relaxed);
            true
        } else {
            false
        }
    };
    if !was_busy {
        a.core.prefs.set_update_dismissed_from(CURRENT_VERSION);
    }
    refresh_ui(a);
}

fn open_from_banner(a: &App) {
    let (status_kind, rel) = {
        let u = a.update.borrow();
        let k = match u.status {
            Status::Downloading { .. } => 1,
            Status::Installing => 2,
            _ => 0,
        };
        (k, u.release.clone())
    };
    match status_kind {
        1 => open_download_dialog(a),
        2 => a.toast("Instalacija ažuriranja je u toku…"),
        _ => {
            if let Some(r) = rel {
                show_update_dialog(a, r);
            }
        }
    }
}

fn open_download_dialog(a: &App) {
    let msg = {
        let u = a.update.borrow();
        let ver = u.release.as_ref().map(|r| r.version.as_str()).unwrap_or("");
        match u.status {
            Status::Downloading { done, total } if total > 0 => {
                let pct = ((done as u128 * 100) / total as u128).min(100);
                format!("Preuzimanje verzije v{ver}: {pct} % ({} od {}).", human_size(done), human_size(total))
            }
            Status::Downloading { done, .. } => format!("Preuzimanje verzije v{ver}: {}…", human_size(done)),
            _ => format!("Ažuriranje na verziju v{ver} je u toku."),
        }
    };
    dialogs::message_buttons(
        "Preuzimanje ažuriranja",
        &msg,
        vec![
            (
                "Otkaži preuzimanje".into(),
                Some(Box::new(|| {
                    let a = app();
                    let c = a.update.borrow_mut().cancel.take();
                    if let Some(c) = c {
                        c.store(true, Ordering::Relaxed);
                    }
                }) as Action),
            ),
            ("Zatvori".into(), None),
        ],
    );
}

fn trim_notes(notes: &str) -> String {
    let clean = notes.trim();
    if clean.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let mut count = 0usize;
    for ch in clean.chars() {
        if count >= 480 {
            out.push('…');
            break;
        }
        out.push(ch);
        count += 1;
    }
    out
}

fn show_update_dialog(_a: &App, rel: ReleaseInfo) {
    let mut msg = format!("Dostupna je nova verzija Lumo v{} (trenutno v{}).", rel.version, CURRENT_VERSION);
    if let Some(name) = &rel.asset_name {
        if rel.asset_size > 0 {
            msg.push_str(&format!("\nPaket: {name} ({})", human_size(rel.asset_size)));
        } else {
            msg.push_str(&format!("\nPaket: {name}"));
        }
    }
    let notes = trim_notes(&rel.notes);
    if !notes.is_empty() {
        msg.push_str("\n\nNovosti:\n");
        msg.push_str(&notes);
    }

    let mut buttons: Vec<(String, Option<Action>)> = vec![("Kasnije".into(), None)];
    if !rel.html_url.is_empty() {
        let url = rel.html_url.clone();
        buttons.push((
            "GitHub".into(),
            Some(Box::new(move || {
                crate::ui::playback::open_url(&url);
            }) as Action),
        ));
    }
    if rel.asset_url.is_some() {
        let rel_go = rel.clone();
        buttons.push((
            "Ažuriraj".into(),
            Some(Box::new(move || {
                start_download_and_install(&app(), rel_go);
            }) as Action),
        ));
    } else if !rel.html_url.is_empty() {
        // Nema direktnog fajla za ovu platformu: otvori GitHub stranicu izdanja.
        let url = rel.html_url.clone();
        buttons.pop();
        buttons.push((
            "Otvori GitHub".into(),
            Some(Box::new(move || {
                crate::ui::playback::open_url(&url);
            }) as Action),
        ));
    }

    dialogs::message_buttons(&format!("Ažuriranje · v{}", rel.version), &msg, buttons);
}

fn start_download_and_install(a: &App, rel: ReleaseInfo) {
    let (Some(url), Some(filename)) = (rel.asset_url.clone(), rel.asset_name.clone()) else {
        if !rel.html_url.is_empty() {
            crate::ui::playback::open_url(&rel.html_url);
        }
        return;
    };

    if matches!(a.update.borrow().status, Status::Downloading { .. } | Status::Installing) {
        return;
    }

    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut u = a.update.borrow_mut();
        u.release = Some(rel.clone());
        u.status = Status::Downloading { done: 0, total: rel.asset_size };
        u.cancel = Some(cancel.clone());
        // Tokom aktivnog preuzimanja prikaži napredak u donjem desnom uglu.
        u.banner_shown = true;
    }
    refresh_ui(a);

    let core = a.core.clone();
    let expected = rel.asset_size;
    let rel_after = rel.clone();

    lumo_core::pool::bg().execute(move || {
        let dl_res = update::download_asset(&url, &filename, expected, &cancel, |done, total| {
            on_ui(move || {
                let Some(a) = try_app() else { return };
                {
                    let mut u = a.update.borrow_mut();
                    if matches!(u.status, Status::Downloading { .. }) {
                        u.status = Status::Downloading { done, total };
                    }
                }
                refresh_ui(&a);
            });
        });

        let path = match dl_res {
            Ok(p) => p,
            Err(err) => {
                let cancelled = cancel.load(Ordering::Relaxed);
                on_ui(move || {
                    let Some(a) = try_app() else { return };
                    let dismissed = is_dismissed_for_current(&a);
                    {
                        let mut u = a.update.borrow_mut();
                        u.cancel = None;
                        u.status = if cancelled { Status::Available } else { Status::Error(err.clone()) };
                        u.banner_shown = !dismissed && matches!(u.status, Status::Available);
                    }
                    refresh_ui(&a);
                    if cancelled {
                        a.toast("Preuzimanje ažuriranja je otkazano.");
                    } else {
                        a.toast(&format!("Preuzimanje ažuriranja nije uspelo: {err}"));
                    }
                });
                return;
            }
        };

        // Pre pokretanja instalatera sačuvaj podatke na disk (posebno važno pre zatvaranja aplikacije).
        core.library.flush(2.0);
        core.watchlist.flush(2.0);

        on_ui(|| {
            let Some(a) = try_app() else { return };
            {
                let mut u = a.update.borrow_mut();
                u.cancel = None;
                u.status = Status::Installing;
            }
            refresh_ui(&a);
        });

        let outcome = crate::platform::install_update(&path);
        on_ui(move || {
            let Some(a) = try_app() else { return };
            handle_install_outcome(&a, outcome, rel_after);
        });
    });
}

fn handle_install_outcome(a: &App, outcome: InstallOutcome, rel: ReleaseInfo) {
    let dismissed = is_dismissed_for_current(a);
    match outcome {
        InstallOutcome::LaunchedAndExit => {
            let ui = a.ui();
            #[cfg(not(target_os = "android"))]
            crate::app::winstate::save(&ui, &a.core.prefs);
            let _ = ui.window().hide();
            let _ = slint::quit_event_loop();
        }
        InstallOutcome::Launched => {
            {
                let mut u = a.update.borrow_mut();
                u.status = Status::Available;
                u.banner_shown = !dismissed;
            }
            refresh_ui(a);
            a.toast("Instalater ažuriranja je pokrenut.");
        }
        InstallOutcome::NeedPermission => {
            {
                let mut u = a.update.borrow_mut();
                u.status = Status::Available;
                u.banner_shown = !dismissed;
            }
            refresh_ui(a);
            let rel_retry = rel.clone();
            dialogs::message_buttons(
                "Dozvola za instalaciju",
                "Omogući opciju „Instaliraj nepoznate aplikacije“ za Lumo u podešavanjima sistema, pa izaberi „Nastavi instalaciju“. Preuzeti APK je već sačuvan.",
                vec![
                    ("Kasnije".into(), None),
                    (
                        "Nastavi instalaciju".into(),
                        Some(Box::new(move || start_download_and_install(&app(), rel_retry)) as Action),
                    ),
                ],
            );
        }
        InstallOutcome::Failed(err) => {
            {
                let mut u = a.update.borrow_mut();
                u.status = Status::Error(err.clone());
                u.banner_shown = false;
            }
            refresh_ui(a);
            let mut btns: Vec<(String, Option<Action>)> = vec![("Zatvori".into(), None)];
            if !rel.html_url.is_empty() {
                let url = rel.html_url.clone();
                btns.push((
                    "Otvori GitHub".into(),
                    Some(Box::new(move || {
                        crate::ui::playback::open_url(&url);
                    }) as Action),
                ));
            }
            dialogs::message_buttons("Ažuriranje nije uspelo", &err, btns);
        }
    }
}
