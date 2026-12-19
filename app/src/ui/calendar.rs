//! Kalendar (CalendarPage.qml): kada izlaze epizode serija sa Moje liste. Levo mesec (dan sa
//! epizodama ima poster serije), desno spisak epizoda u mesecu po danima; izabran dan se vidi u oba.

use crate::app::{app, spawn, App, KeyIn, K};
use crate::ui::PItem;
use crate::{CalCell, CalEp, CalendarState, MainWindow, Page};
use chrono::{Datelike, NaiveDate};
use lumo_core::library::is_finished;
use lumo_core::releases::{self, day_label, local_date};
use lumo_core::watchlist::Item as WlItem;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::rc::Rc;

#[derive(Clone)]
struct Ep {
    id: String,
    meta_id: String,
    type_: String,
    name: String,
    poster: String,
    background: String,
    source: String,
    label: String,
    title: String,
    day: u32,
    date_label: String,
    past: bool,
    is_today: bool,
    watched: bool,
    season: i64,
    episode: i64,
}

pub struct Calendar {
    year: i32,
    month: u32,
    sel_day: u32,
    days: u32,
    first_weekday: u32,
    today: i32,
    series_count: usize,
    loaded_count: usize,
    next: String,
    eps: Vec<Ep>,
    refreshing: bool,
    cells: Rc<VecModel<CalCell>>,
    ep_model: Rc<VecModel<CalEp>>,
    /// 0 nazad, 1 prethodni, 2 sledeći, 3 danas, 4 osveži, 5 mesec, 6 spisak
    zone: i32,
    current: i32,
    list_seq: i32,
}

impl Default for Calendar {
    fn default() -> Self {
        Calendar {
            year: 2026,
            month: 1,
            sel_day: 1,
            days: 30,
            first_weekday: 0,
            today: -1,
            series_count: 0,
            loaded_count: 0,
            next: String::new(),
            eps: vec![],
            refreshing: false,
            cells: Rc::new(VecModel::default()),
            ep_model: Rc::new(VecModel::default()),
            zone: 5,
            current: -1,
            list_seq: 0,
        }
    }
}

fn days_in(y: i32, m: u32) -> u32 {
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    NaiveDate::from_ymd_opt(ny, nm, 1).and_then(|d| d.pred_opt()).map(|d| d.day()).unwrap_or(30)
}

/// Serije (i ostalo sa epizodama, ne filmovi) sa Moje liste.
fn calendar_series(a: &App) -> Vec<WlItem> {
    a.core.watchlist.all().into_iter().filter(|i| i.type_ != "movie").collect()
}

/// s_calendarMonth: ćelije dana i spisak epizoda po danima.
fn load_month(a: &App) {
    let (year, month) = {
        let c = a.calendar.borrow();
        (c.year, c.month)
    };
    let today = releases::today();
    let series: std::collections::HashMap<String, WlItem> = calendar_series(a).into_iter().map(|i| (i.id.clone(), i)).collect();
    let entries = a.core.releases.entries();
    let mut eps: Vec<Ep> = vec![];
    let mut upcoming: Option<((NaiveDate, String), String)> = None;
    let mut loaded = 0;
    for (sid, ent) in entries.iter() {
        let Some(it) = series.get(sid) else { continue };
        if ent.get("t").is_some_and(|v| !v.is_null() && v.as_i64() != Some(0)) {
            loaded += 1;
        }
        let name = ent.get("n").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from).unwrap_or_else(|| it.name.clone());
        let Some(rows) = ent.get("e").and_then(|v| v.as_array()) else { continue };
        for row in rows {
            let Some(r) = row.as_array() else { continue };
            if r.len() < 5 {
                continue;
            }
            let vid = r[0].as_str().unwrap_or("").to_string();
            let s = r[1].as_i64().unwrap_or(-1);
            let e = r[2].as_i64().unwrap_or(-1);
            let title = r[3].as_str().unwrap_or("").to_string();
            let Some(d) = local_date(r[4].as_str()) else { continue };
            let label = if s >= 0 && e >= 0 { format!("S{s} E{e}") } else { String::new() };
            let key = (d, name.to_lowercase());
            if d >= today && upcoming.as_ref().map(|u| key < u.0).unwrap_or(true) {
                let text = format!("{name}{} — {}. {}. {}.", if label.is_empty() { String::new() } else { format!(" {label}") }, d.day(), d.month(), d.year());
                upcoming = Some((key, text));
            }
            if d.year() != year || d.month() != month {
                continue;
            }
            let watched = a.core.library.progress(&vid).is_some_and(|p| is_finished(p[0], p[1]));
            eps.push(Ep {
                id: vid,
                meta_id: sid.clone(),
                type_: ent.get("ty").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from).unwrap_or_else(|| it.type_.clone()),
                name: name.clone(),
                poster: ent.get("p").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(String::from).or_else(|| it.poster.clone()).unwrap_or_default(),
                background: it.background.clone().unwrap_or_default(),
                source: it.source.clone().unwrap_or_default(),
                label,
                title,
                day: d.day(),
                date_label: day_label(d),
                past: d < today,
                is_today: d == today,
                watched,
                season: s,
                episode: e,
            });
        }
    }
    eps.sort_by(|x, y| (x.day, x.name.to_lowercase(), x.season, x.episode).cmp(&(y.day, y.name.to_lowercase(), y.season, y.episode)));
    let days = days_in(year, month);
    let first = NaiveDate::from_ymd_opt(year, month, 1).map(|d| d.weekday().num_days_from_monday()).unwrap_or(0);
    // ćelije: 42 mesta (6 nedelja), dan 0 = prazno
    let mut cells: Vec<CalCell> = vec![];
    for i in 0..42u32 {
        let day = i as i64 - first as i64 + 1;
        let valid = day >= 1 && day <= days as i64;
        if !valid {
            // šesti red samo kad mesec zaista ide do njega
            cells.push(CalCell { day: 0, count: 0, poster1: "".into(), poster2: "".into(), today: false });
            continue;
        }
        let day = day as u32;
        let mut posters: Vec<String> = vec![];
        let mut count = 0;
        for x in eps.iter().filter(|x| x.day == day) {
            count += 1;
            if !x.poster.is_empty() && !posters.contains(&x.poster) && posters.len() < 2 {
                posters.push(x.poster.clone());
            }
        }
        cells.push(CalCell {
            day: day as i32,
            count,
            poster1: posters.first().cloned().unwrap_or_default().into(),
            poster2: posters.get(1).cloned().unwrap_or_default().into(),
            today: today.year() == year && today.month() == month && today.day() == day,
        });
    }
    let mut prev_day = 0;
    let ep_items: Vec<CalEp> = eps
        .iter()
        .map(|x| {
            let show = x.day != prev_day;
            prev_day = x.day;
            CalEp {
                name: x.name.as_str().into(),
                line: if x.label.is_empty() { x.title.clone() } else { format!("{} · {}", x.label, x.title) }.into(),
                poster: x.poster.as_str().into(),
                mark: if x.watched {
                    "✓"
                } else if x.is_today {
                    lumo_core::i18n::tr("Today", "Danas")
                } else if x.past {
                    ""
                } else {
                    lumo_core::i18n::tr("Soon", "Uskoro")
                }
                .into(),
                day: x.day as i32,
                date_label: x.date_label.as_str().into(),
                show_date: show,
                watched: x.watched,
            }
        })
        .collect();
    {
        let mut c = a.calendar.borrow_mut();
        let same = c.eps.len() == eps.len() && c.eps.iter().zip(eps.iter()).all(|(p, q)| p.id == q.id);
        c.cells.set_vec(cells);
        if same {
            // iste epizode (npr. povratak sa detalja): samo osvežavanje (✓), redovi i fokus ostaju
            use slint::Model;
            for (k, e) in ep_items.into_iter().enumerate() {
                if c.ep_model.row_data(k).as_ref() != Some(&e) {
                    c.ep_model.set_row_data(k, e);
                }
            }
        } else {
            c.ep_model.set_vec(ep_items);
            if c.zone == 6 && eps.is_empty() {
                c.zone = 5;
            }
        }
        c.eps = eps;
        c.days = days;
        c.first_weekday = first;
        c.today = if today.year() == year && today.month() == month { today.day() as i32 } else { -1 };
        c.series_count = series.len();
        c.loaded_count = loaded;
        c.next = upcoming.map(|u| u.1).unwrap_or_default();
        if c.sel_day > days {
            c.sel_day = days;
        }
    }
    push(a);
}

fn empty_text(c: &Calendar) -> String {
    use lumo_core::i18n::tr;
    if c.series_count == 0 {
        return tr(
            "No series in My list.\nAdd a series to your list (\"+ My list\") to see upcoming episodes here.",
            "Na Mojoj listi nema serija.\nDodaj seriju na listu („+ Moja lista“) i ovde ćeš videti kada izlaze nove epizode.",
        )
        .into();
    }
    if c.refreshing && c.loaded_count < c.series_count {
        return tr("Loading episodes…", "Učitavanje epizoda…").into();
    }
    let mut t = tr("No episodes this month.", "Nema epizoda u ovom mesecu.").to_string();
    if !c.next.is_empty() {
        t.push_str(&format!("\n\n{}:\n{}", tr("Next episode", "Sledeća epizoda"), c.next));
    }
    t
}

/// Položaj epizode `current` u spisku (dp): datum 34 + 6, kartica 74, razmak 6.
fn list_top(c: &Calendar) -> f32 {
    let mut y = 0.0;
    let mut prev = 0;
    for (j, e) in c.eps.iter().enumerate() {
        if j as i32 >= c.current {
            break;
        }
        y += 74.0 + 6.0 + if e.day != prev { 40.0 } else { 0.0 };
        prev = e.day;
    }
    y
}

fn push(a: &App) {
    let ui = a.ui();
    let g = ui.global::<CalendarState>();
    let c = a.calendar.borrow();
    g.set_list_top(list_top(&c));
    g.set_weekdays(ModelRc::new(VecModel::from(releases::weekdays_short().iter().map(|s| SharedString::from(*s)).collect::<Vec<_>>())));
    g.set_title(format!("{} {}", releases::months()[(c.month as usize).saturating_sub(1).min(11)], c.year).into());
    g.set_sel_day(c.sel_day as i32);
    g.set_refreshing(c.refreshing);
    g.set_empty_text(empty_text(&c).into());
    g.set_zone(c.zone);
    g.set_current(c.current);
    g.set_list_seq(c.list_seq);
}

/// Spisak prati izabran dan: prva epizoda tog dana (ili prva posle njega).
fn sync_list(c: &mut Calendar) {
    if c.eps.is_empty() {
        c.current = -1;
        return;
    }
    let d = c.sel_day;
    c.current = c.eps.iter().position(|e| e.day >= d).unwrap_or(c.eps.len() - 1) as i32;
    c.list_seq += 1;
}

fn select_day(a: &App, d: u32) {
    {
        let mut c = a.calendar.borrow_mut();
        c.sel_day = d;
        sync_list(&mut c);
    }
    push(a);
}

fn shift_month(a: &App, delta: i32, day: Option<u32>) {
    {
        let mut c = a.calendar.borrow_mut();
        let mut m = c.month as i32 + delta;
        let mut y = c.year;
        if m < 1 {
            m = 12;
            y -= 1;
        } else if m > 12 {
            m = 1;
            y += 1;
        }
        c.year = y;
        c.month = m as u32;
    }
    load_month(a);
    {
        let mut c = a.calendar.borrow_mut();
        let days = c.days;
        c.sel_day = match day {
            Some(d) => d.min(days),
            None => {
                if delta < 0 {
                    days
                } else {
                    1
                }
            }
        };
        let t = releases::today();
        if day.is_none() && c.year == t.year() && c.month == t.month() {
            c.sel_day = t.day();
        }
        sync_list(&mut c);
    }
    push(a);
}

fn go_today(a: &App) {
    let t = releases::today();
    {
        let mut c = a.calendar.borrow_mut();
        c.year = t.year();
        c.month = t.month();
        c.sel_day = t.day();
    }
    load_month(a);
    {
        let mut c = a.calendar.borrow_mut();
        sync_list(&mut c);
        c.zone = 5;
    }
    push(a);
}

fn move_day(a: &App, delta: i32) {
    let (sel, days) = {
        let c = a.calendar.borrow();
        (c.sel_day as i32, c.days as i32)
    };
    let d = sel + delta;
    if d < 1 {
        shift_month(a, -1, None);
    } else if d > days {
        shift_month(a, 1, Some(1));
    } else {
        select_day(a, d as u32);
    }
}

/// Učitava epizode serija koje nisu skoro osvežene (posle 12 h, ili sve kad je force).
fn refresh(a: &App, force: bool) {
    {
        let mut c = a.calendar.borrow_mut();
        if c.refreshing {
            return;
        }
        c.refreshing = true;
    }
    push(a);
    let items = calendar_series(a);
    let core = a.core.clone();
    spawn(
        lumo_core::pool::bg(),
        move || {
            let todo = core.releases.stale(&items, force);
            let keep: std::collections::HashSet<String> = items.iter().map(|i| i.id.clone()).collect();
            let results: Vec<(WlItem, Option<std::sync::Arc<lumo_core::addon::Meta>>)> = lumo_core::pool::map_ordered(lumo_core::pool::net(), todo, {
                let core = core.clone();
                move |it: WlItem| {
                    let m = lumo_core::addon::api::meta(&core.store, &it.type_, &it.id, it.source.as_deref()).map(std::sync::Arc::new);
                    (it, m)
                }
            });
            let refs: Vec<(WlItem, Option<&lumo_core::addon::Meta>)> = results.iter().map(|(i, m)| (i.clone(), m.as_deref())).collect();
            let changed = core.releases.store(&refs, &keep);
            let failed = results.iter().filter(|(_, m)| m.is_none()).count();
            (changed, failed)
        },
        move |(changed, failed)| {
            let a = app();
            a.calendar.borrow_mut().refreshing = false;
            if !a.in_stack(Page::Calendar) {
                return;
            }
            if force || changed > 0 {
                load(&a);
            } else {
                push(&a);
            }
            if force && failed > 0 {
                let msg = if lumo_core::i18n::is_sr() {
                    format!("Za {failed} {} epizode trenutno nisu dostupne.", if failed == 1 { "seriju" } else { "serije" })
                } else {
                    format!("Episodes are currently unavailable for {failed} {}.", if failed == 1 { "series" } else { "series" })
                };
                a.toast(&msg);
            }
        },
    );
}

fn open_episode(a: &App, i: usize) {
    let Some(e) = a.calendar.borrow().eps.get(i).cloned() else { return };
    let m = PItem { id: e.meta_id.clone(), type_: e.type_.clone(), name: e.name.clone(), poster: e.poster.clone(), background: e.background.clone(), ..Default::default() };
    crate::ui::detail::open(a, &m, &e.source, &e.id);
}

fn focus_list_at_day(a: &App) {
    let mut c = a.calendar.borrow_mut();
    if c.eps.is_empty() {
        return;
    }
    sync_list(&mut c);
    c.zone = 6;
}

pub fn open(a: &App) {
    let t = releases::today();
    {
        let mut c = a.calendar.borrow_mut();
        c.year = t.year();
        c.month = t.month();
        c.sel_day = t.day();
        c.zone = 5;
    }
    a.push(Page::Calendar);
    load_month(a);
    {
        let mut c = a.calendar.borrow_mut();
        sync_list(&mut c);
    }
    push(a);
    refresh(a, false);
}

pub fn closed(a: &App) {
    if a.in_stack(Page::Calendar) {
        return;
    }
    let mut c = a.calendar.borrow_mut();
    c.eps.clear();
    c.cells.set_vec(vec![]);
    c.ep_model.set_vec(vec![]);
    c.next.clear();
}

/// Ponovo učitava mesec; spisak zadržava trenutnu epizodu kad je u fokusu, inače prati izabran dan.
fn load(a: &App) {
    let keep = {
        let c = a.calendar.borrow();
        if c.zone == 6 {
            c.current
        } else {
            -1
        }
    };
    load_month(a);
    {
        let mut c = a.calendar.borrow_mut();
        if c.zone == 6 && keep >= 0 && (keep as usize) < c.eps.len() {
            c.current = keep;
        } else {
            sync_list(&mut c);
        }
    }
    push(a);
}

/// ✓ posle gledanja.
pub fn activated(a: &App) {
    load(a);
}

pub fn sync_applied(a: &App) {
    if a.top() == Page::Calendar {
        refresh(a, false);
    }
}

pub fn bind(ui: &MainWindow) {
    let g = ui.global::<CalendarState>();
    g.set_weekdays(ModelRc::new(VecModel::from(releases::weekdays_short().iter().map(|s| SharedString::from(*s)).collect::<Vec<_>>())));
    {
        let a = app();
        let c = a.calendar.borrow();
        g.set_cells(ModelRc::from(c.cells.clone()));
        g.set_episodes(ModelRc::from(c.ep_model.clone()));
    }
    g.on_back(|| app().back());
    g.on_prev(|| shift_month(&app(), -1, None));
    g.on_next(|| shift_month(&app(), 1, None));
    g.on_today(|| go_today(&app()));
    g.on_refresh(|| refresh(&app(), true));
    g.on_pick_day(|d| {
        let a = app();
        a.calendar.borrow_mut().zone = 5;
        select_day(&a, d.max(1) as u32);
    });
    g.on_open_day(|d| {
        let a = app();
        select_day(&a, d.max(1) as u32);
        focus_list_at_day(&a);
        push(&a);
    });
    g.on_open_episode(|i| {
        let a = app();
        {
            let mut c = a.calendar.borrow_mut();
            c.current = i;
            c.zone = 6;
        }
        push(&a);
        open_episode(&a, i.max(0) as usize);
    });
}

pub fn key(a: &App, k: KeyIn) -> bool {
    let zone = a.calendar.borrow().zone;
    match zone {
        0..=4 => {
            match k.k {
                K::Left => {
                    let mut c = a.calendar.borrow_mut();
                    c.zone = (c.zone - 1).max(0);
                }
                K::Right => {
                    let mut c = a.calendar.borrow_mut();
                    c.zone = (c.zone + 1).min(4);
                }
                K::Down => a.calendar.borrow_mut().zone = 5,
                K::Ok | K::Space => {
                    match zone {
                        0 => a.back(),
                        1 => shift_month(a, -1, None),
                        2 => shift_month(a, 1, None),
                        3 => go_today(a),
                        _ => refresh(a, true),
                    }
                    return true;
                }
                K::Up => {}
                _ => return false,
            }
            push(a);
            true
        }
        5 => {
            let (sel, days, first, neps) = {
                let c = a.calendar.borrow();
                (c.sel_day as i32, c.days as i32, c.first_weekday as i32, c.eps.len())
            };
            match k.k {
                K::Left => move_day(a, -1),
                K::Right => {
                    let col = (first + sel - 1) % 7;
                    if col == 6 && neps > 0 {
                        focus_list_at_day(a);
                        push(a);
                    } else {
                        move_day(a, 1);
                    }
                }
                K::Up => {
                    if sel - 7 < 1 {
                        a.calendar.borrow_mut().zone = 1;
                        push(a);
                    } else {
                        select_day(a, (sel - 7) as u32);
                    }
                }
                K::Down => {
                    if sel + 7 > days {
                        shift_month(a, 1, Some((1 + (sel + 7 - days - 1)) as u32));
                    } else {
                        select_day(a, (sel + 7) as u32);
                    }
                }
                K::Ok | K::Space => {
                    focus_list_at_day(a);
                    push(a);
                }
                _ => return false,
            }
            true
        }
        _ => {
            let (cur, n) = {
                let c = a.calendar.borrow();
                (c.current, c.eps.len() as i32)
            };
            match k.k {
                K::Left => a.calendar.borrow_mut().zone = 5,
                K::Up => {
                    if cur <= 0 {
                        a.calendar.borrow_mut().zone = 3;
                    } else {
                        let mut c = a.calendar.borrow_mut();
                        c.current -= 1;
                        let d = c.eps[c.current as usize].day;
                        c.sel_day = d;
                    }
                }
                K::Down => {
                    if cur + 1 < n {
                        let mut c = a.calendar.borrow_mut();
                        c.current += 1;
                        let d = c.eps[c.current as usize].day;
                        c.sel_day = d;
                    }
                }
                K::Ok => {
                    if cur >= 0 {
                        open_episode(a, cur as usize);
                    }
                    return true;
                }
                _ => return false,
            }
            push(a);
            true
        }
    }
}
