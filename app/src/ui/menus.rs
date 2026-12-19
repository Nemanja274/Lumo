//! Zajedničke stavke menija (Menus.qml / Base.kt): Moja lista i odgledano.

use crate::app::{app, spawn};
use crate::ui::dialogs::{self, Action};
use crate::ui::PItem;

/// "Dodaj na Moju listu" / "Ukloni sa Moje liste".
pub fn watchlist_option(m: &PItem, source: &str, on_changed: Option<fn()>) -> (String, Action) {
    let a = app();
    let m = m.clone();
    if a.core.watchlist.contains(&m.id) {
        return (
            lumo_core::i18n::tr("Remove from My list", "Ukloni sa Moje liste").into(),
            Box::new(move || {
                app().core.watchlist.remove(&m.id, true);
                if let Some(f) = on_changed {
                    f();
                }
            }),
        );
    }
    let source = source.to_string();
    (
        lumo_core::i18n::tr("Add to My list", "Dodaj na Moju listu").into(),
        Box::new(move || {
            wl_add(&m, &source);
            if let Some(f) = on_changed {
                f();
            }
        }),
    )
}

pub fn wl_add(m: &PItem, source: &str) {
    let opt = |s: &str| if s.is_empty() { None } else { Some(s.to_string()) };
    let name = if m.name.is_empty() { m.id.clone() } else { m.name.clone() };
    app().core.watchlist.add(&m.id, &m.type_, &name, opt(&m.poster), opt(&m.background), opt(source), None, true);
}

/// Ceo naslov kao (ne)odgledan, u pozadini (može da traži listu epizoda sa addona).
pub fn set_watched(m: &PItem, source: &str, watched: bool, on_done: Option<fn()>) {
    let core = app().core.clone();
    let m = m.clone();
    let source = source.to_string();
    spawn(
        lumo_core::pool::bg(),
        move || core.set_title_watched(&m.id, &m.type_, &m.name, &m.poster, &source, watched),
        move |_| {
            app().bump();
            if let Some(f) = on_done {
                f();
            }
        },
    );
}

pub fn watched_option(m: &PItem, source: &str, on_changed: Option<fn()>) -> (String, Action) {
    let a = app();
    let m = m.clone();
    let source = source.to_string();
    if a.core.is_title_done(&m.id, &m.type_) {
        return (
            lumo_core::i18n::tr("Mark as unwatched", "Označi kao neodgledano").into(),
            Box::new(move || {
                if m.type_ == "movie" {
                    set_watched(&m, &source, false, on_changed);
                } else {
                    use lumo_core::i18n::{is_sr, tr};
                    let msg = if is_sr() {
                        format!("Skinuti ✓ sa svih epizoda serije „{}“?", m.name)
                    } else {
                        format!("Remove ✓ from all episodes of \"{}\"?", m.name)
                    };
                    dialogs::confirm(tr("Unwatched", "Neodgledano"), &msg, tr("Remove", "Skini"), move || set_watched(&m, &source, false, on_changed));
                }
            }),
        );
    }
    (lumo_core::i18n::tr("Mark as watched", "Označi kao odgledano").into(), Box::new(move || set_watched(&m, &source, true, on_changed)))
}
