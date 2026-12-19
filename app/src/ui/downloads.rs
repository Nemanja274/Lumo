//! Preuzimanja (DownloadsPage.qml): prvo ono što se preuzima, pa preuzete serije (po epizodama) i
//! filmovi. OK: preuzeto = pusti, u toku = pauza/nastavak. Meni (desni klik / taster Meni): sve opcije.

use crate::app::{app, App, KeyIn, K};
use crate::ui::dialogs::{self, Action};
use crate::ui::playback::{self, Ctx};
use crate::ui::PItem;
use crate::{DlRow, DownloadsState, MainWindow, Page};
use lumo_core::downloads::{self as dl, Item as DlItem};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::path::Path;
use std::rc::Rc;

#[derive(Clone)]
struct Row {
    item: DlItem,
    group: String,
    missing: bool,
    /// epizoda ("S1 E3 · Naslov") ili naziv filma
    line: String,
}

impl Row {
    fn what(&self) -> String {
        if self.item.type_ == "movie" {
            self.item.name.clone()
        } else {
            format!("{} · {}", self.item.name, self.line)
        }
    }
}

pub struct Downloads {
    rows: Vec<Row>,
    model: Rc<VecModel<DlRow>>,
    /// 0 nazad, 1 otvori folder, 2 spisak
    zone: i32,
    current: i32,
}

impl Default for Downloads {
    fn default() -> Self {
        Downloads { rows: vec![], model: Rc::new(VecModel::default()), zone: 2, current: 0 }
    }
}

/// Na Androidu nema dugmeta "Otvori folder".
const HAS_FOLDER: bool = !cfg!(target_os = "android");

fn row_of(i: DlItem, group: Option<&str>) -> Row {
    let movie = i.type_ == "movie";
    let line = if movie {
        i.name.clone()
    } else if !i.label.is_empty() {
        i.label.clone()
    } else if !i.title.is_empty() {
        i.title.clone()
    } else {
        i.video_id.clone()
    };
    let missing = i.state == dl::DONE && !Path::new(&i.path).exists();
    let group = group
        .map(String::from)
        .unwrap_or_else(|| if movie { lumo_core::i18n::tr("Movies", "Filmovi").into() } else { i.name.clone() });
    Row { item: i, group, missing, line }
}

/// s_downloads: u toku (redom dodavanja), pa preuzete serije po epizodama, pa filmovi.
fn build(a: &App) -> (Vec<Row>, usize, usize) {
    let (mut active, mut done): (Vec<DlItem>, Vec<DlItem>) = a.core.downloads.items().into_iter().partition(|i| i.state != dl::DONE);
    active.sort_by_key(|i| i.added);
    done.sort_by(|x, y| (x.type_ == "movie", x.name.to_lowercase(), x.season, x.episode).cmp(&(y.type_ == "movie", y.name.to_lowercase(), y.season, y.episode)));
    let (na, nd) = (active.len(), done.len());
    let in_prog = lumo_core::i18n::tr("In progress", "U toku");
    let mut rows: Vec<Row> = active.into_iter().map(|i| row_of(i, Some(in_prog))).collect();
    rows.extend(done.into_iter().map(|i| row_of(i, None)));
    (rows, na, nd)
}

fn dl_row(r: &Row, show_group: bool) -> DlRow {
    let i = &r.item;
    let in_prog = lumo_core::i18n::tr("In progress", "U toku");
    DlRow {
        id: i.id.as_str().into(),
        group: r.group.as_str().into(),
        show_group,
        line: if r.group == in_prog && i.type_ != "movie" { format!("{} · {}", i.name, r.line) } else { r.line.clone() }.into(),
        status: playback::dl_status(i).into(),
        state: i.state.as_str().into(),
        progress: i.progress() as f32,
        poster: i.poster.as_str().into(),
    }
}

fn push(a: &App) {
    let ui = a.ui();
    let g = ui.global::<DownloadsState>();
    let d = a.downloads.borrow();
    g.set_zone(d.zone);
    g.set_current(d.current);
}

fn refresh(a: &App) {
    let (rows, na, nd) = build(a);
    let root = a.core.downloads.root().to_string_lossy().to_string();
    let info = if na > 0 || nd > 0 {
        if lumo_core::i18n::is_sr() {
            format!("{root}   ·   {}{nd} preuzeto", if na > 0 { format!("{na} u toku · ") } else { String::new() })
        } else {
            format!("{root}   ·   {}{nd} downloaded", if na > 0 { format!("{na} in progress · ") } else { String::new() })
        }
    } else {
        root
    };
    {
        let mut d = a.downloads.borrow_mut();
        let keep = d.current;
        let keep_id = d.rows.get(keep.max(0) as usize).map(|r| r.item.id.clone()).unwrap_or_default();
        let same = d.rows.len() == rows.len() && d.rows.iter().zip(rows.iter()).all(|(p, q)| p.item.id == q.item.id && p.group == q.group);
        let mut prev_group = String::new();
        let items: Vec<DlRow> = rows
            .iter()
            .map(|r| {
                let show = r.group != prev_group;
                prev_group = r.group.clone();
                dl_row(r, show)
            })
            .collect();
        if same {
            // napredak: redovi i fokus ostaju
            for (k, it) in items.into_iter().enumerate() {
                if d.model.row_data(k).as_ref() != Some(&it) {
                    d.model.set_row_data(k, it);
                }
            }
        } else {
            let at = if keep_id.is_empty() { None } else { rows.iter().position(|r| r.item.id == keep_id) };
            d.model.set_vec(items);
            let n = rows.len() as i32;
            d.current = if n == 0 { 0 } else { at.map(|x| x as i32).unwrap_or(keep.clamp(0, n - 1)) };
            if n == 0 && d.zone == 2 {
                d.zone = if HAS_FOLDER { 1 } else { 0 };
            }
        }
        d.rows = rows;
    }
    a.ui().global::<DownloadsState>().set_info(info.into());
    push(a);
}

pub fn open(a: &App) {
    a.push(Page::Downloads);
    {
        let mut d = a.downloads.borrow_mut();
        d.current = 0;
        d.zone = 2;
        // novo otvaranje: spisak se gradi iz početka
        d.rows.clear();
    }
    refresh(a);
}

pub fn activated(a: &App) {
    refresh(a);
}

pub fn closed(a: &App) {
    if a.in_stack(Page::Downloads) {
        return;
    }
    let mut d = a.downloads.borrow_mut();
    d.rows.clear();
    d.model.set_vec(vec![]);
}

pub fn dl_changed(a: &App) {
    if a.in_stack(Page::Downloads) {
        refresh(a);
    }
}

/// Otvara folder za preuzimanja (ili folder datog fajla, sa označenim fajlom) u menadžeru fajlova.
pub fn open_folder(a: &App, file: Option<&str>) {
    let target = match file {
        Some(f) if !f.is_empty() => Path::new(f).parent().map(|p| p.to_path_buf()).unwrap_or_else(|| a.core.downloads.root()),
        _ => a.core.downloads.root(),
    };
    let _ = std::fs::create_dir_all(&target);
    if !crate::platform::open_folder(&target, file.filter(|f| !f.is_empty()).map(Path::new)) {
        a.toast(lumo_core::i18n::tr("Could not open folder.", "Folder nije moguće otvoriti."));
    }
}

fn row(a: &App, i: i32) -> Option<Row> {
    if i < 0 {
        return None;
    }
    a.downloads.borrow().rows.get(i as usize).cloned()
}

fn play(a: &App, it: &DlItem) {
    let ctx = Ctx {
        type_: it.type_.clone(),
        meta_id: it.meta_id.clone(),
        video_id: it.video_id.clone(),
        name: it.name.clone(),
        poster: it.poster.clone(),
        background: it.background.clone(),
        label: if it.label.is_empty() { None } else { Some(it.label.clone()) },
    };
    playback::play_local(a, &ctx);
}

/// OK / klik: preuzeto = pusti, u toku = pauza, pauzirano ili greška = nastavak.
fn primary(a: &App, i: i32) {
    let Some(r) = row(a, i) else { return };
    let it = &r.item;
    if it.state == dl::DONE {
        if r.missing {
            a.toast(lumo_core::i18n::tr(
                "File unavailable (drive disconnected or folder deleted).",
                "Fajl nije dostupan (disk nije povezan ili je folder obrisan).",
            ));
        } else {
            play(a, it);
        }
    } else if it.state == dl::RUNNING || it.state == dl::QUEUED {
        a.core.downloads.pause(&it.id);
    } else {
        a.core.downloads.resume(&it.id);
    }
}

/// Radnje rade nad samom stavkom (ne nad pozicijom: spisak se menja dok je meni otvoren).
fn ask_delete(a: &App, r: &Row) {
    use lumo_core::i18n::{is_sr, tr};
    let id = r.item.id.clone();
    let what = r.what();
    if r.item.state == dl::DONE && r.missing {
        a.core.downloads.remove(&id, false);
    } else if r.item.state == dl::DONE {
        let msg = if is_sr() { format!("Obrisati preuzet fajl „{what}“ sa diska?") } else { format!("Delete downloaded file \"{what}\" from disk?") };
        dialogs::confirm(tr("Delete", "Obriši"), &msg, tr("Delete", "Obriši"), move || app().core.downloads.remove(&id, true));
    } else {
        let msg = if is_sr() {
            format!("Otkazati preuzimanje „{what}“? Preuzeti deo se briše.")
        } else {
            format!("Cancel download \"{what}\"? Partial data will be deleted.")
        };
        dialogs::confirm(tr("Cancel", "Otkaži"), &msg, tr("Cancel", "Otkaži"), move || app().core.downloads.remove(&id, true));
    }
}

fn options(a: &App, i: i32) {
    use lumo_core::i18n::tr;
    let Some(r) = row(a, i) else { return };
    let it = r.item.clone();
    let mut opts: Vec<(String, Action)> = vec![];
    let done_ok = it.state == dl::DONE && !r.missing;
    if done_ok {
        let x = it.clone();
        opts.push((tr("Play", "Pusti").into(), Box::new(move || play(&app(), &x))));
    }
    if it.state == dl::RUNNING || it.state == dl::QUEUED {
        let id = it.id.clone();
        opts.push((tr("Pause", "Pauziraj").into(), Box::new(move || app().core.downloads.pause(&id))));
    }
    if it.state == dl::PAUSED || it.state == dl::FAILED {
        let id = it.id.clone();
        opts.push((tr("Resume", "Nastavi").into(), Box::new(move || app().core.downloads.resume(&id))));
    }
    {
        let x = it.clone();
        opts.push((
            if it.type_ == "movie" { tr("Open movie", "Otvori film") } else { tr("Open series", "Otvori seriju") }.into(),
            Box::new(move || {
                let m = PItem { id: x.meta_id.clone(), type_: x.type_.clone(), name: x.name.clone(), poster: x.poster.clone(), background: x.background.clone(), ..Default::default() };
                let focus = if x.type_ == "movie" { "" } else { x.video_id.as_str() };
                crate::ui::detail::open(&app(), &m, &x.source, focus);
            }),
        ));
    }
    if done_ok {
        if HAS_FOLDER {
            let p = it.path.clone();
            opts.push((tr("Show in folder", "Prikaži u folderu").into(), Box::new(move || open_folder(&app(), Some(&p)))));
        }
        let id = it.id.clone();
        opts.push((tr("Remove from list (keep file)", "Ukloni sa spiska (fajl ostaje)").into(), Box::new(move || app().core.downloads.remove(&id, false))));
    }
    {
        let r2 = r.clone();
        opts.push((
            if r.missing {
                tr("Remove from list", "Ukloni sa spiska")
            } else if it.state == dl::DONE {
                tr("Delete file", "Obriši fajl")
            } else {
                tr("Cancel download", "Otkaži preuzimanje")
            }
            .into(),
            Box::new(move || ask_delete(&app(), &r2)),
        ));
    }
    dialogs::menu(&r.what(), opts);
}

pub fn bind(ui: &MainWindow) {
    let g = ui.global::<DownloadsState>();
    g.set_rows(ModelRc::from(app().downloads.borrow().model.clone()));
    g.on_back(|| app().back());
    g.on_open_folder(|| open_folder(&app(), None));
    fn select(a: &App, i: i32) {
        {
            let mut d = a.downloads.borrow_mut();
            d.current = i;
            d.zone = 2;
        }
        push(a);
    }
    g.on_primary(|i| {
        let a = app();
        select(&a, i);
        primary(&a, i);
    });
    g.on_menu(|i| {
        let a = app();
        select(&a, i);
        options(&a, i);
    });
    g.on_delete(|i| {
        let a = app();
        select(&a, i);
        if let Some(r) = row(&a, i) {
            ask_delete(&a, &r);
        }
    });
}

pub fn key(a: &App, k: KeyIn) -> bool {
    let (zone, n, cur) = {
        let d = a.downloads.borrow();
        (d.zone, d.rows.len() as i32, d.current)
    };
    match zone {
        0 | 1 => match k.k {
            K::Left => a.downloads.borrow_mut().zone = 0,
            K::Right => {
                if HAS_FOLDER {
                    a.downloads.borrow_mut().zone = 1;
                }
            }
            K::Down => {
                if n > 0 {
                    let mut d = a.downloads.borrow_mut();
                    d.zone = 2;
                    d.current = d.current.clamp(0, n - 1);
                }
            }
            K::Ok | K::Space => {
                if zone == 0 {
                    a.back();
                } else {
                    open_folder(a, None);
                }
                return true;
            }
            K::Up => {}
            _ => return false,
        },
        _ => match k.k {
            K::Up => {
                if cur <= 0 {
                    a.downloads.borrow_mut().zone = 0;
                } else {
                    a.downloads.borrow_mut().current -= 1;
                }
            }
            K::Down => {
                if cur + 1 < n {
                    a.downloads.borrow_mut().current += 1;
                }
            }
            K::PageDown => a.downloads.borrow_mut().current = (cur + 5).min(n - 1).max(0),
            K::PageUp => a.downloads.borrow_mut().current = (cur - 5).max(0),
            K::Home => a.downloads.borrow_mut().current = 0,
            K::End => a.downloads.borrow_mut().current = (n - 1).max(0),
            K::Ok => {
                primary(a, cur);
                return true;
            }
            K::Menu => {
                options(a, cur);
                return true;
            }
            K::Delete => {
                if let Some(r) = row(a, cur) {
                    ask_delete(a, &r);
                }
                return true;
            }
            K::Left | K::Right => {}
            _ => return false,
        },
    }
    push(a);
    true
}
