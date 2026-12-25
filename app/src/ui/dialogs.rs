//! Dijalozi: meni, izbor (radio), kućice, poruka/potvrda, unos teksta, prijava (Main.qml API).

use crate::app::{app, key_of, K};
use crate::{Dialog, MainWindow};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::rc::Rc;

pub type Action = Box<dyn FnOnce()>;

#[derive(Default, PartialEq, Clone, Copy)]
enum Kind {
    #[default]
    None,
    List,
    Multi,
    Message,
    Input,
    Login,
}

impl Kind {
    fn code(self) -> i32 {
        match self {
            Kind::None => 0,
            Kind::List => 1,
            Kind::Multi => 2,
            Kind::Message => 3,
            Kind::Input => 4,
            Kind::Login => 5,
        }
    }
}

enum OnPick {
    None,
    Pick(Box<dyn FnOnce(usize)>),
}

#[derive(Default)]
pub struct Dialogs {
    /// dugmad koja ostavljaju dijalog otvoren (npr. ručna sinhronizacija titla)
    keep: Vec<Option<Rc<dyn Fn()>>>,
    message_fn: Option<Rc<dyn Fn() -> String>>,
    kind: Kind,
    options: Vec<Option<Action>>,
    on_pick: Option<OnPick>,
    checked: Vec<bool>,
    on_multi: Option<Box<dyn FnOnce(Vec<bool>)>>,
    buttons: Vec<Option<Action>>,
    on_input: Option<Box<dyn FnOnce(String)>>,
    on_login: Option<Box<dyn FnOnce(String, String)>>,
    option_count: usize,
    zone: i32,
    index: i32,
    button: i32,
    seq: i32,
    preedit1: String,
    cursor1: i32,
    preedit2: String,
    cursor2: i32,
}

/// Opcije za prijavu (InputDialog.openLogin).
#[derive(Default)]
pub struct LoginOpts {
    pub title: Option<String>,
    pub message: Option<String>,
    pub ok_label: Option<String>,
    pub email: Option<String>,
}

fn strings(v: &[String]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.iter().map(SharedString::from).collect::<Vec<_>>()))
}

impl Dialogs {
    pub fn is_open(&self) -> bool {
        self.kind != Kind::None
    }

    fn reset(&mut self) {
        let seq = self.seq;
        *self = Dialogs::default();
        self.seq = seq;
    }

    /// Zatvara bez akcije (nova stranica, Escape, klik pored dijaloga).
    pub fn close_silently(&mut self, ui: &MainWindow) {
        if self.kind == Kind::None {
            return;
        }
        self.reset();
        ui.global::<Dialog>().set_kind(0);
    }

    fn open(&mut self, ui: &MainWindow, kind: Kind, title: &str, message: &str, buttons: &[String]) {
        self.kind = kind;
        self.seq += 1;
        let g = ui.global::<Dialog>();
        g.set_title(title.into());
        g.set_message(message.into());
        g.set_buttons(strings(buttons));
        g.set_text1("".into());
        g.set_text2("".into());
        g.set_hint1("".into());
        g.set_hint2("".into());
        g.set_password1(false);
        g.set_radio(false);
        g.set_selected(-1);
        g.set_options(strings(&[]));
        g.set_option_colors(ModelRc::new(VecModel::<slint::Color>::default()));
        g.set_checked(ModelRc::new(VecModel::<bool>::default()));
        self.sync(ui);
        g.set_kind(kind.code());
        g.set_seq(self.seq);
    }

    fn sync(&self, ui: &MainWindow) {
        let g = ui.global::<Dialog>();
        g.set_zone(self.zone);
        g.set_index(self.index);
        g.set_button(self.button);
    }
}

// --- javni API (kao Nav.menu / Nav.choose / ...) ---------------------------------------------------

/// Meni: opcije sa akcijama.
pub fn menu(title: &str, options: Vec<(String, Action)>) {
    let a = app();
    let ui = a.ui();
    let mut d = a.dialogs.borrow_mut();
    d.reset();
    let labels: Vec<String> = options.iter().map(|(l, _)| l.clone()).collect();
    d.option_count = labels.len();
    d.options = options.into_iter().map(|(_, f)| Some(f)).collect();
    d.on_pick = Some(OnPick::None);
    d.open(&ui, Kind::List, title, "", &[]);
    ui.global::<Dialog>().set_options(strings(&labels));
}

/// Izbor jedne opcije (radio) sa ✓ na trenutnoj.
pub fn choose(title: &str, labels: &[String], selected: i32, on_pick: impl FnOnce(usize) + 'static) {
    choose_colored(title, labels, &[], selected, on_pick);
}

/// Izbor jedne opcije (radio) sa opcionim krugom boje pored svake stavke.
pub fn choose_colored(title: &str, labels: &[String], colors: &[slint::Color], selected: i32, on_pick: impl FnOnce(usize) + 'static) {
    let a = app();
    let ui = a.ui();
    let mut d = a.dialogs.borrow_mut();
    d.reset();
    d.option_count = labels.len();
    d.on_pick = Some(OnPick::Pick(Box::new(on_pick)));
    d.index = selected.max(0);
    d.buttons = vec![None];
    d.open(&ui, Kind::List, title, "", &[lumo_core::i18n::tr("Cancel", "Otkaži").to_string()]);
    let g = ui.global::<Dialog>();
    g.set_options(strings(labels));
    g.set_option_colors(ModelRc::new(VecModel::from(colors.to_vec())));
    g.set_radio(true);
    g.set_selected(selected);
}

/// Kućice (više izbora).
pub fn multi(title: &str, labels: &[String], checked: &[bool], on_ok: impl FnOnce(Vec<bool>) + 'static, neutral: Option<(String, Action)>) {
    let a = app();
    let ui = a.ui();
    let mut d = a.dialogs.borrow_mut();
    d.reset();
    d.option_count = labels.len();
    d.checked = checked.to_vec();
    d.checked.resize(labels.len(), false);
    d.on_multi = Some(Box::new(on_ok));
    let mut names = vec![];
    if let Some((l, f)) = neutral {
        names.push(l);
        d.buttons.push(Some(f));
    }
    names.push(lumo_core::i18n::tr("Cancel", "Otkaži").into());
    d.buttons.push(None);
    names.push(lumo_core::i18n::tr("OK", "U redu").into());
    d.buttons.push(None); // poseban slučaj: potvrda kućica
    d.open(&ui, Kind::Multi, title, "", &names);
    let g = ui.global::<Dialog>();
    g.set_options(strings(labels));
    g.set_checked(ModelRc::new(VecModel::from(d.checked.clone())));
}

/// Potvrda: "Otkaži" + dugme sa akcijom (fokus na potvrdi).
pub fn confirm(title: &str, message: &str, ok_text: &str, on_ok: impl FnOnce() + 'static) {
    message_buttons(title, message, vec![(lumo_core::i18n::tr("Cancel", "Otkaži").into(), None), (ok_text.to_string(), Some(Box::new(on_ok) as Action))]);
}

/// Poruka sa dugmadima (podrazumevano "OK" / "U redu").
pub fn message_buttons(title: &str, message: &str, buttons: Vec<(String, Option<Action>)>) {
    let a = app();
    let ui = a.ui();
    let mut d = a.dialogs.borrow_mut();
    d.reset();
    let mut buttons = buttons;
    if buttons.is_empty() {
        buttons.push((lumo_core::i18n::tr("OK", "U redu").into(), None));
    }
    let names: Vec<String> = buttons.iter().map(|(l, _)| l.clone()).collect();
    d.buttons = buttons.into_iter().map(|(_, f)| f).collect();
    d.zone = 1;
    d.button = d.buttons.len() as i32 - 1;
    d.open(&ui, Kind::Message, title, message, &names);
}

/// Dugmad sa akcijom ostavljaju dijalog otvoren (poruka se osvežava); None zatvara.
pub fn repeat_buttons(title: &str, message: &str, buttons: Vec<(String, Option<Rc<dyn Fn()>>)>, message_fn: Rc<dyn Fn() -> String>) {
    let a = app();
    let ui = a.ui();
    let mut d = a.dialogs.borrow_mut();
    d.reset();
    let names: Vec<String> = buttons.iter().map(|(l, _)| l.clone()).collect();
    d.buttons = buttons.iter().map(|_| None).collect();
    d.keep = buttons.into_iter().map(|(_, f)| f).collect();
    d.message_fn = Some(message_fn);
    d.zone = 1;
    d.button = d.buttons.len() as i32 - 1;
    d.open(&ui, Kind::Message, title, message, &names);
}

pub fn message(title: &str, message: &str) {
    message_buttons(title, message, vec![]);
}

/// Unos teksta.
pub fn input(title: &str, hint: &str, initial: &str, password: bool, on_ok: impl FnOnce(String) + 'static) {
    let a = app();
    let ui = a.ui();
    let mut d = a.dialogs.borrow_mut();
    d.reset();
    d.on_input = Some(Box::new(on_ok));
    d.buttons = vec![None, None];
    d.open(&ui, Kind::Input, title, "", &[lumo_core::i18n::tr("Cancel", "Otkaži").to_string(), lumo_core::i18n::tr("OK", "U redu").to_string()]);
    let g = ui.global::<Dialog>();
    g.set_hint1(hint.into());
    g.set_text1(initial.into());
    g.set_password1(password);
}

/// Prijava na Stremio nalog (e-mail + lozinka; lozinka se nikad ne čuva).
pub fn login(on_ok: impl FnOnce(String, String) + 'static, opts: LoginOpts) {
    let a = app();
    let ui = a.ui();
    let mut d = a.dialogs.borrow_mut();
    d.reset();
    d.on_login = Some(Box::new(on_ok));
    d.buttons = vec![None, None];
    use lumo_core::i18n::tr;
    let title = opts.title.unwrap_or_else(|| tr("Stremio account", "Stremio nalog").into());
    let msg = opts.message.unwrap_or_else(|| {
        tr(
            "Your password is only used once to fetch your addon list and is never saved.",
            "Lozinka se koristi samo za jednokratno preuzimanje liste addona i ne čuva se.",
        )
        .into()
    });
    let ok = opts.ok_label.unwrap_or_else(|| tr("Import", "Uvezi").into());
    d.open(&ui, Kind::Login, &title, &msg, &[tr("Cancel", "Otkaži").to_string(), ok]);
    let g = ui.global::<Dialog>();
    g.set_hint1(tr("E-mail", "E-mail").into());
    g.set_hint2(tr("Password", "Lozinka").into());
    g.set_text1(opts.email.unwrap_or_default().into());
}

// --- obrada (UI nit) ---------------------------------------------------------------------------

enum Run {
    Nothing,
    Act(Action),
    Pick(Box<dyn FnOnce(usize)>, usize),
    Multi(Box<dyn FnOnce(Vec<bool>)>, Vec<bool>),
    Input(Box<dyn FnOnce(String)>, String),
    Login(Box<dyn FnOnce(String, String)>, String, String),
}

fn finish(run: Run) {
    let a = app();
    {
        let ui = a.ui();
        a.dialogs.borrow_mut().close_silently(&ui);
    }
    match run {
        Run::Nothing => {}
        Run::Act(f) => f(),
        Run::Pick(f, i) => f(i),
        Run::Multi(f, v) => f(v),
        Run::Input(f, t) => f(t),
        Run::Login(f, e, p) => f(e, p),
    }
    // fokus nazad na stranicu (ako nije otvoren novi dijalog)
    if !a.dialogs.borrow().is_open() {
        a.refocus();
    }
}

fn pick(i: usize) {
    let a = app();
    let run = {
        let mut d = a.dialogs.borrow_mut();
        if i >= d.option_count {
            return;
        }
        match d.kind {
            Kind::Multi => {
                d.checked[i] = !d.checked[i];
                d.index = i as i32;
                d.zone = 0;
                let ui = a.ui();
                ui.global::<Dialog>().set_checked(ModelRc::new(VecModel::from(d.checked.clone())));
                d.sync(&ui);
                return;
            }
            Kind::List => match d.on_pick.take() {
                Some(OnPick::Pick(f)) => Run::Pick(f, i),
                _ => match d.options.get_mut(i).and_then(|o| o.take()) {
                    Some(f) => Run::Act(f),
                    None => Run::Nothing,
                },
            },
            _ => return,
        }
    };
    finish(run);
}

fn press(i: usize) {
    let a = app();
    let ui = a.ui();
    // dugme koje ostavlja dijalog otvoren
    let keep = a.dialogs.borrow().keep.get(i).cloned().flatten();
    if let Some(f) = keep {
        {
            let mut d = a.dialogs.borrow_mut();
            d.zone = 1;
            d.button = i as i32;
            d.sync(&ui);
        }
        f();
        let mf = a.dialogs.borrow().message_fn.clone();
        if let Some(mf) = mf {
            ui.global::<Dialog>().set_message(mf().into());
        }
        return;
    }
    let run = {
        let mut d = a.dialogs.borrow_mut();
        if i >= d.buttons.len() {
            return;
        }
        let last = i + 1 == d.buttons.len();
        match d.kind {
            Kind::Multi if last => match d.on_multi.take() {
                Some(f) => Run::Multi(f, d.checked.clone()),
                None => Run::Nothing,
            },
            Kind::Input if last => {
                let raw = ui.global::<Dialog>().get_text1().to_string();
                let t = lumo_core::suggest::compose_text(&raw, &d.preedit1, d.cursor1);
                match d.on_input.take() {
                    Some(f) => Run::Input(f, t),
                    None => Run::Nothing,
                }
            }
            Kind::Login if last => {
                let g = ui.global::<Dialog>();
                let e = lumo_core::suggest::compose_text(&g.get_text1(), &d.preedit1, d.cursor1);
                let p = lumo_core::suggest::compose_text(&g.get_text2(), &d.preedit2, d.cursor2);
                match d.on_login.take() {
                    Some(f) => Run::Login(f, e, p),
                    None => Run::Nothing,
                }
            }
            _ => match d.buttons[i].take() {
                Some(f) => Run::Act(f),
                None => Run::Nothing,
            },
        }
    };
    // lozinka ne ostaje u polju
    ui.global::<Dialog>().set_text2("".into());
    finish(run);
}

fn field_accepted(i: i32) {
    let a = app();
    let (kind, n) = {
        let d = a.dialogs.borrow();
        (d.kind, d.buttons.len())
    };
    if kind == Kind::Login && i == 0 {
        let ui = a.ui();
        let mut d = a.dialogs.borrow_mut();
        d.index = 1;
        d.sync(&ui);
        return;
    }
    if n > 0 {
        press(n - 1);
    }
}

fn key(text: &str, _shift: bool) -> bool {
    let a = app();
    let ui = a.ui();
    let k = key_of(text);
    if k == K::Back {
        a.dialogs.borrow_mut().close_silently(&ui);
        a.refocus();
        return true;
    }
    let mut d = a.dialogs.borrow_mut();
    let nb = d.buttons.len() as i32;
    let fields = match d.kind {
        Kind::Input => 1,
        Kind::Login => 2,
        _ => 0,
    };
    let has_list = matches!(d.kind, Kind::List | Kind::Multi);
    if d.zone == 1 {
        match k {
            K::Left => d.button = (d.button - 1).max(0),
            K::Right => d.button = (d.button + 1).min(nb - 1),
            K::Up => {
                if has_list && d.option_count > 0 {
                    d.zone = 0;
                } else if fields > 0 {
                    d.zone = 0;
                    d.index = fields - 1;
                } else {
                    return true;
                }
            }
            K::Ok | K::Space => {
                let b = d.button.max(0) as usize;
                drop(d);
                press(b);
                return true;
            }
            K::Down => return true,
            _ => return false,
        }
        d.sync(&ui);
        return true;
    }
    if has_list {
        match k {
            K::Up => d.index = (d.index - 1).max(0),
            K::Down => {
                if d.index + 1 < d.option_count as i32 {
                    d.index += 1;
                } else if nb > 0 {
                    d.zone = 1;
                    d.button = nb - 1;
                }
            }
            K::PageUp => d.index = (d.index - 8).max(0),
            K::PageDown => d.index = (d.index + 8).min(d.option_count as i32 - 1),
            K::Ok | K::Space => {
                let i = d.index.max(0) as usize;
                drop(d);
                pick(i);
                return true;
            }
            K::Left | K::Right => return true,
            _ => return false,
        }
        d.sync(&ui);
        return true;
    }
    if fields > 0 {
        match k {
            K::Up => {
                if d.index > 0 {
                    d.index -= 1;
                } else {
                    return true;
                }
            }
            K::Down => {
                if d.index + 1 < fields {
                    d.index += 1;
                } else {
                    d.zone = 1;
                    d.button = nb - 1;
                }
            }
            _ => return false,
        }
        d.sync(&ui);
        return true;
    }
    false
}

fn hover_option(_i: i32) {}

pub fn bind(ui: &MainWindow) {
    let g = ui.global::<Dialog>();
    g.on_pick(|i| pick(i.max(0) as usize));
    g.on_press(|i| press(i.max(0) as usize));
    g.on_dismiss(|| {
        let a = app();
        let ui = a.ui();
        a.dialogs.borrow_mut().close_silently(&ui);
        a.refocus();
    });
    g.on_key(|t, s| key(t.as_str(), s));
    g.on_field_accepted(field_accepted);
    g.on_hover_option(hover_option);
    g.on_preedit_changed(|idx, pre, cur| {
        let a = app();
        let Ok(mut d) = a.dialogs.try_borrow_mut() else { return };
        if idx == 0 {
            d.preedit1 = pre.to_string();
            d.cursor1 = cur;
        } else {
            d.preedit2 = pre.to_string();
            d.cursor2 = cur;
        }
    });
    g.on_focus_field(|idx| {
        let a = app();
        let ui = a.ui();
        let synced = {
            let Ok(mut d) = a.dialogs.try_borrow_mut() else { return };
            if matches!(d.kind, Kind::Input | Kind::Login) && (d.zone != 0 || d.index != idx) {
                d.zone = 0;
                d.index = idx;
                Some((d.zone, d.index, d.button))
            } else {
                None
            }
        };
        if let Some((zone, index, button)) = synced {
            let g = ui.global::<Dialog>();
            g.set_zone(zone);
            g.set_index(index);
            g.set_button(button);
        }
    });
    let _ = Rc::new(0);
    let _: Option<&dyn Model<Data = bool>> = None;
}
