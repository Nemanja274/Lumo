//! Podešavanja (SettingsPage.qml): isti redovi i opcije kao na Androidu.

use crate::app::{app, spawn, App, KeyIn, K};
use crate::ui::dialogs::{self, Action, LoginOpts};
use crate::{MainWindow, Page, SettingRow, SettingsState, Theme, Tr};
use lumo_core::i18n::{self, is_sr, tr};
use lumo_core::prefs::{auto_buffer_mb, hwdec_names, intro_names, sub_size_names, BUFFER_OPTIONS_MB, HWDEC_VALUES};
use lumo_core::{lang, paths, quality};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

const SERBIAN: [&str; 3] = ["srp", "hrv", "bos"];
const ANDROID: bool = cfg!(target_os = "android");

pub struct Settings {
    keys: Vec<&'static str>,
    model: Rc<VecModel<SettingRow>>,
    /// 0 nazad, 1 spisak
    zone: i32,
    current: i32,
    /// veličina keša (računa se u pozadini)
    cache: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { keys: vec![], model: Rc::new(VecModel::default()), zone: 1, current: 0, cache: "…".into() }
    }
}

fn lang_label(codes: &str) -> String {
    let lst: Vec<&str> = codes.split(',').map(|x| x.trim()).filter(|x| !x.is_empty()).collect();
    if lst == SERBIAN {
        return tr("Serbian", "Srpski").into();
    }
    if lst == ["eng"] {
        return tr("English", "Engleski").into();
    }
    if lst.len() == 4 && lst[..3] == SERBIAN && lst[3] == "eng" {
        return tr("Serbian, English", "Srpski, Engleski").into();
    }
    format!("Custom: {}", lst.iter().map(|x| lang::display(Some(x))).collect::<Vec<_>>().join(", "))
}

/// Kratko: npr. "1080p, 720p · bez HDR, 3D, CAM".
fn quality_label(hidden: &BTreeSet<String>) -> String {
    if hidden.is_empty() {
        return tr("All", "Sve").into();
    }
    let short = |q: &str| match q {
        quality::UHD => "4K",
        quality::FHD => "1080p",
        quality::HD => "720p",
        quality::SD => "SD",
        quality::HDR => "HDR",
        quality::THREE_D => "3D",
        quality::CAM => "CAM",
        _ => "",
    };
    let res = [quality::UHD, quality::FHD, quality::HD, quality::SD];
    let mut parts = vec![];
    if res.iter().any(|r| hidden.contains(*r)) {
        parts.push(res.iter().filter(|r| !hidden.contains(**r)).map(|r| short(r)).collect::<Vec<_>>().join(", "));
    }
    let off: Vec<&str> = [quality::HDR, quality::THREE_D, quality::CAM].into_iter().filter(|x| hidden.contains(*x)).collect();
    if !off.is_empty() {
        parts.push(format!("{} {}", tr("no", "bez"), off.iter().map(|x| short(x)).collect::<Vec<_>>().join(", ")));
    }
    if hidden.contains(quality::UNKNOWN) {
        parts.push(tr("no unknown", "bez nepoznatih").into());
    }
    parts.join(" · ")
}

fn dir_size(d: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(d) else { return 0 };
    let mut total = 0;
    for e in rd.flatten() {
        match e.file_type() {
            Ok(t) if t.is_dir() => total += dir_size(&e.path()),
            Ok(_) => total += e.metadata().map(|m| m.len()).unwrap_or(0),
            Err(_) => {}
        }
    }
    total
}

/// Veličina keša (slike i odgovori addona) u MB.
fn cache_label() -> String {
    let c = paths::cache_dir();
    let total = dir_size(&c.join("http")) + dir_size(&c.join("images"));
    format!("{} MB", total / (1024 * 1024))
}

fn yes_no(b: bool, yes: &str, no: &str) -> String {
    if b { yes } else { no }.to_string()
}

/// s_settings: (ključ, naslov, vrednost, opis).
fn rows(a: &App, cache: &str) -> Vec<(&'static str, String, String, String)> {
    let p = &a.core.prefs;
    let st = &a.core.stremio;
    let (sv, mut ss) = if st.logged_in() {
        (
            st.email().filter(|e| !e.is_empty()).unwrap_or_else(|| tr("Connected", "Povezan").into()),
            tr(
                "My list, \"Continue watching\" and watched status sync with Stremio both ways.",
                "Moja lista, „Nastavi gledanje“ i odgledano se usklađuju sa Stremio-om u oba smera.",
            )
            .to_string(),
        )
    } else {
        (
            tr("Not connected", "Nije povezan").to_string(),
            tr(
                "Sign in to keep My list, \"Continue watching\" and watched status in sync with Stremio (two-way).",
                "Prijavi se da bi Moja lista, „Nastavi gledanje“ i odgledano bili isti kao na Stremio-u (u oba smera).",
            )
            .to_string(),
        )
    };
    let status = st.status_text();
    if !status.is_empty() {
        ss.push('\n');
        ss.push_str(&status);
    }
    let n = a.core.store.all().len();
    let addons_value = if is_sr() {
        if n % 10 == 1 && n % 100 != 11 { format!("{n} addon") } else { format!("{n} addona") }
    } else if n == 1 {
        "1 addon".into()
    } else {
        format!("{n} addons")
    };
    let buffer = p.buffer_mb();
    let hw = p.hwdec();
    let hw_i = HWDEC_VALUES.iter().position(|v| *v == hw).unwrap_or(0);
    let sub_names = sub_size_names();
    let inames = intro_names();
    let hnames = hwdec_names();
    let ui_lang_idx = i18n::LANGS.iter().position(|x| *x == p.ui_lang()).unwrap_or(0);
    let mut out: Vec<(&'static str, String, String, String)> = vec![
        ("language", tr("Language", "Jezik aplikacije").into(), i18n::LANG_NAMES[ui_lang_idx].into(), tr("Interface language (English or Serbian)", "Jezik korisničkog interfejsa (Engleski ili Srpski)").into()),
        ("stremio", tr("Stremio account", "Stremio nalog").into(), sv, ss),
        ("addons", tr("Addons", "Addoni").into(), addons_value, tr("Catalogs, streams and subtitles: add or remove addons", "Katalozi, izvori i titlovi: dodavanje i uklanjanje addona").into()),
        ("subLangs", tr("Subtitle languages", "Jezici titlova").into(), lang_label(&p.sub_langs()), tr("Only subtitles in these languages are shown in the player", "U plejeru se prikazuju samo titlovi na ovim jezicima").into()),
        ("autoSubs", tr("Auto-enable subtitles", "Automatski uključi titlove").into(), yes_no(p.auto_subs(), tr("Yes", "Da"), tr("No", "Ne")), tr("Picks the first subtitle matching your language order", "Bira prvi titl po redosledu jezika").into()),
        ("subSize", tr("Subtitle size", "Veličina titlova").into(), sub_names[p.sub_size().min(sub_names.len() - 1)].into(), tr("Can also be changed in the player (Subtitles → Size)", "Može da se menja i u plejeru (Titlovi → Veličina)").into()),
        (
            "autoSubSync",
            tr("Auto subtitle sync", "Automatska sinhronizacija titla").into(),
            yes_no(p.auto_sub_sync(), tr("On", "Uključena"), tr("Off", "Isključena")),
            tr(
                "Listens to speech in the video and aligns addon subtitles automatically (usually in 10–20 s of speech), then tracks them throughout the episode. Turning off restores original timing.",
                "Sluša govor u videu i sam poravna titl sa addona (obično za 10–20 s govora), pa ga prati kroz celu epizodu. Isključivanje vraća titl na originalno vreme.",
            )
            .into(),
        ),
        (
            "introMode",
            tr("Skip intro", "Preskakanje uvoda").into(),
            inames[(p.intro_mode().max(0) as usize).min(inames.len() - 1)].into(),
            tr(
                "Series intros are detected from audio (after two watched episodes, then a few seconds into every following episode) and online databases TheIntroDB and IntroDB. Marked in blue on the timeline.",
                "Uvod serije se prepoznaje iz zvuka (posle dve gledane epizode, pa u svakoj sledećoj par sekundi posle početka) i iz online baza TheIntroDB i IntroDB. Na vremenskoj liniji je označen plavom bojom.",
            )
            .into(),
        ),
        (
            "server",
            tr("Torrent sources", "Torrent izvori").into(),
            {
                let u = p.server_url();
                if u.is_empty() {
                    tr("Built-in engine", "Ugrađeni engine").into()
                } else {
                    u
                }
            },
            tr(
                "Built-in engine works standalone; a Stremio server (e.g. on another PC) is used if configured",
                "Ugrađeni engine radi sam; Stremio server (npr. na drugom računaru) se koristi ako je zadat",
            )
            .into(),
        ),
        (
            "buffer",
            tr("Video buffer", "Bafer za video").into(),
            if buffer <= 0 { format!("{} ({} MB)", tr("Automatic", "Automatski"), auto_buffer_mb()) } else { format!("{buffer} MB") },
            tr("How much video the player buffers ahead in RAM — more = smoother on slow internet", "Koliko videa plejer drži unapred u memoriji — više = otpornije na spor internet").into(),
        ),
        ("quality", tr("Stream quality", "Kvalitet izvora").into(), quality_label(&p.hidden_qualities()), tr("Disabled qualities are hidden from the streams list", "Isključeni kvaliteti se ne prikazuju u listi izvora").into()),
        (
            "hwdec",
            tr("Hardware decoding", "Hardversko dekodiranje").into(),
            hnames[hw_i].into(),
            tr(
                "Decode video on your GPU (lower CPU usage). If video looks wrong, try compatibility mode.",
                "Video dekodira grafička kartica (manje opterećenje procesora). Ako slika ne radi kako treba, probaj kompatibilni režim.",
            )
            .into(),
        ),
        (
            "ultra",
            "Ultra performance mode".into(),
            yes_no(p.ultra_performance(), tr("On", "Uključen"), tr("Off", "Isključen")),
            tr(
                "Disables all animations (focus, screen transitions, dialogs, player, scrolling) — for low-end devices",
                "Isključuje sve animacije (fokus, prelazi ekrana, dijalozi, plejer, skrolovanje) — za slab uređaj",
            )
            .into(),
        ),
        ("player", tr("Player", "Plejer").into(), if p.external_player() { external_name().into() } else { tr("Built-in", "Ugrađeni").into() }, String::new()),
        (
            "notifications",
            tr("On-screen notifications", "Obaveštenja na ekranu").into(),
            yes_no(p.notifications(), tr("On", "Uključena"), tr("Off", "Isključena")),
            tr(
                "Short status messages like \"Subtitle synced\", \"Resuming from…\", \"Next episode…\". Errors are always shown.",
                "Kratke poruke kao „Titl ponovo usklađen“, „Nastavljam od…“, „Sledeća epizoda…“. Greške se prikazuju uvek.",
            )
            .into(),
        ),
    ];
    if !ANDROID {
        out.push((
            "downloads",
            tr("Downloads folder", "Folder za preuzimanja").into(),
            a.core.downloads.root().to_string_lossy().to_string(),
            tr(
                "Where downloaded series (by season) and movies are saved. Existing downloads stay in the old folder.",
                "Gde se čuvaju preuzete serije (po sezonama) i filmovi. Već preuzeto ostaje u starom folderu.",
            )
            .into(),
        ));
    }
    out.push(("cache", tr("Clear cache", "Obriši keš").into(), cache.to_string(), tr("Images and cached addon responses", "Slike i keširani odgovori addona").into()));
    out.push(("version", tr("Version", "Verzija").into(), env!("CARGO_PKG_VERSION").into(), String::new()));
    let (upd_val, upd_sum) = crate::ui::update::settings_row(a);
    out.push(("update", tr("Check for updates", "Proveri ažuriranja").into(), upd_val, upd_sum));
    out
}

fn external_name() -> &'static str {
    if ANDROID {
        tr("External (VLC, Just Player…)", "Eksterni (VLC, Just Player…)")
    } else {
        tr("External (mpv, VLC…)", "Eksterni (mpv, VLC…)")
    }
}

fn push(a: &App) {
    let ui = a.ui();
    let g = ui.global::<SettingsState>();
    let s = a.settings.borrow();
    g.set_zone(s.zone);
    g.set_current(s.current);
}

/// Ponovo gradi redove (vrednosti); položaj i fokus ostaju.
fn build(a: &App) {
    let cache = a.settings.borrow().cache.clone();
    let r = rows(a, &cache);
    {
        let mut s = a.settings.borrow_mut();
        let items: Vec<SettingRow> = r
            .iter()
            .map(|(k, t, v, sm)| SettingRow { key: (*k).into(), title: t.as_str().into(), value: v.as_str().into(), summary: sm.as_str().into() })
            .collect();
        if s.model.row_count() == items.len() {
            for (i, it) in items.into_iter().enumerate() {
                if s.model.row_data(i).as_ref() != Some(&it) {
                    s.model.set_row_data(i, it);
                }
            }
        } else {
            s.model.set_vec(items);
        }
        s.keys = r.iter().map(|x| x.0).collect();
        let n = s.keys.len() as i32;
        s.current = s.current.clamp(0, (n - 1).max(0));
    }
    push(a);
}

/// Veličina keša u pozadini (čitanje foldera), pa osvežen red.
fn refresh_cache_size() {
    spawn(lumo_core::pool::bg(), cache_label, |label| {
        let a = app();
        a.settings.borrow_mut().cache = label;
        if a.in_stack(Page::Settings) {
            build(&a);
        }
    });
}

pub fn open(a: &App) {
    {
        let mut s = a.settings.borrow_mut();
        s.zone = 1;
        s.current = 0;
    }
    a.push(Page::Settings);
    build(a);
    refresh_cache_size();
}

/// Povratak na stranicu (npr. iz Addona: broj addona).
pub fn activated(a: &App) {
    build(a);
}

/// Promena biblioteke, addona ili Stremio stanja.
pub fn rev_changed(a: &App) {
    if a.in_stack(Page::Settings) {
        build(a);
    }
}

fn after_set(a: &App) {
    a.bump();
    build(a);
}

fn choose_bool(title: &str, labels: [&str; 2], current: bool, true_index: usize, set: impl FnOnce(bool) + 'static) {
    let labels: Vec<String> = labels.iter().map(|s| s.to_string()).collect();
    let sel = if current { true_index } else { 1 - true_index };
    dialogs::choose(title, &labels, sel as i32, move |i| {
        set(i == true_index);
        after_set(&app());
    });
}

fn activate(a: &App, key: &str) {
    let p = a.core.prefs.clone();
    match key {
        "language" => {
            let names: Vec<String> = i18n::LANG_NAMES.iter().map(|s| s.to_string()).collect();
            let sel = i18n::LANGS.iter().position(|x| *x == p.ui_lang()).unwrap_or(0);
            dialogs::choose(tr("Language", "Jezik aplikacije"), &names, sel as i32, move |i| {
                let code = i18n::LANGS[i.min(i18n::LANGS.len() - 1)];
                p.set_ui_lang(code);
                let a = app();
                a.ui().global::<Tr>().set_sr(is_sr());
                crate::ui::home::refresh_language(&a);
                crate::ui::update::refresh_language(&a);
                after_set(&a);
            });
        }
        "stremio" => stremio_dialog(a),
        "addons" => crate::ui::addons::open(a),
        "subLangs" => language_dialog(a),
        "autoSubs" => {
            let p2 = p.clone();
            choose_bool(tr("Auto-enable subtitles", "Automatski uključi titlove"), [tr("Yes", "Da"), tr("No", "Ne")], p.auto_subs(), 0, move |v| p2.set_auto_subs(v));
        }
        "subSize" => {
            let names: Vec<String> = sub_size_names().iter().map(|s| s.to_string()).collect();
            dialogs::choose(tr("Subtitle size", "Veličina titlova"), &names, p.sub_size() as i32, move |i| {
                p.set_sub_size(i);
                after_set(&app());
            });
        }
        "autoSubSync" => {
            let p2 = p.clone();
            choose_bool(tr("Auto subtitle sync", "Automatska sinhronizacija titla"), [tr("Off", "Isključena"), tr("On", "Uključena")], p.auto_sub_sync(), 1, move |v| p2.set_auto_sub_sync(v));
        }
        "introMode" => {
            let names: Vec<String> = intro_names().iter().map(|s| s.to_string()).collect();
            dialogs::choose(tr("Skip intro", "Preskakanje uvoda"), &names, p.intro_mode() as i32, move |i| {
                p.set_intro_mode(i as i64);
                after_set(&app());
            });
        }
        "server" => {
            let second = if ANDROID { tr("Stremio server on PC…", "Stremio server na računaru…") } else { "Stremio server…" };
            let cur = p.server_url();
            dialogs::choose(tr("Torrent sources", "Torrent izvori"), &[tr("Built-in engine", "Ugrađeni engine").to_string(), second.to_string()], if cur.is_empty() { 0 } else { 1 }, move |i| {
                if i == 0 {
                    p.set_server_url("");
                    after_set(&app());
                } else {
                    dialogs::input(tr("Stremio server URL", "Adresa Stremio servera"), "http://192.168.1.10:11470", &cur, false, move |v| {
                        let mut v = v.trim().trim_end_matches('/').to_string();
                        if !v.is_empty() && !v.contains("://") {
                            v = format!("http://{v}");
                        }
                        p.set_server_url(&v);
                        after_set(&app());
                    });
                }
            });
        }
        "buffer" => {
            let auto = auto_buffer_mb();
            let auto_lbl = tr("Automatic", "Automatski");
            let names: Vec<String> = BUFFER_OPTIONS_MB.iter().map(|mb| if *mb == 0 { format!("{auto_lbl} ({auto} MB)") } else { format!("{mb} MB") }).collect();
            let sel = BUFFER_OPTIONS_MB.iter().position(|x| *x == p.buffer_mb()).unwrap_or(0);
            dialogs::choose(tr("Video buffer", "Bafer za video"), &names, sel as i32, move |i| {
                p.set_buffer_mb(BUFFER_OPTIONS_MB[i.min(BUFFER_OPTIONS_MB.len() - 1)]);
                after_set(&app());
            });
        }
        "quality" => quality_dialog(a),
        "hwdec" => {
            let names: Vec<String> = hwdec_names().iter().map(|s| s.to_string()).collect();
            let hw = p.hwdec();
            let sel = HWDEC_VALUES.iter().position(|v| *v == hw).unwrap_or(0);
            dialogs::choose(tr("Hardware decoding", "Hardversko dekodiranje"), &names, sel as i32, move |i| {
                p.set_hwdec(HWDEC_VALUES[i.min(HWDEC_VALUES.len() - 1)]);
                // novi izbor: dekodiranje bez kopiranja se ponovo pokušava (posle restarta aplikacije)
                crate::player::video::reset_interop_marker();
                after_set(&app());
            });
        }
        "ultra" => {
            let p2 = p.clone();
            choose_bool("Ultra performance mode", [tr("Off", "Isključen"), tr("On", "Uključen")], p.ultra_performance(), 1, move |v| {
                p2.set_ultra_performance(v);
                let a = app();
                a.ui().global::<Theme>().set_ultra(v);
                crate::ui::images::set_low_memory(v);
            });
        }
        "player" => {
            let p2 = p.clone();
            choose_bool(tr("Player", "Plejer"), [tr("Built-in", "Ugrađeni"), external_name()], p.external_player(), 1, move |v| p2.set_external_player(v));
        }
        "notifications" => {
            let p2 = p.clone();
            choose_bool(tr("On-screen notifications", "Obaveštenja na ekranu"), [tr("Off", "Isključena"), tr("On", "Uključena")], p.notifications(), 1, move |v| p2.set_notifications(v));
        }
        "cache" => clear_cache(a),
        "downloads" => downloads_dialog(a),
        "update" => crate::ui::update::manual_check(a),
        _ => {}
    }
}

/// Kućice: štiklirano = prikazuje se. Podrazumevano je sve dozvoljeno.
fn quality_dialog(a: &App) {
    let hidden = a.core.prefs.hidden_qualities();
    let opts = quality::options();
    let labels: Vec<String> = opts.iter().map(|o| o.1.to_string()).collect();
    let checked: Vec<bool> = opts.iter().map(|o| !hidden.contains(o.0)).collect();
    dialogs::multi(
        tr("Show streams in quality", "Prikaži izvore u kvalitetu"),
        &labels,
        &checked,
        |c| {
            let newh: BTreeSet<String> = quality::OPTIONS.iter().zip(c.iter()).filter(|(_, on)| !**on).map(|(o, _)| o.0.to_string()).collect();
            let a = app();
            if quality::RESOLUTIONS.iter().all(|r| newh.contains(*r)) {
                a.toast(tr("Keep at least one resolution enabled", "Ostavi bar jednu rezoluciju"));
                return;
            }
            a.core.prefs.set_hidden_qualities(&newh);
            after_set(&a);
        },
        Some((
            tr("All", "Sve").into(),
            Box::new(|| {
                let a = app();
                a.core.prefs.set_hidden_qualities(&BTreeSet::new());
                after_set(&a);
            }) as Action,
        )),
    );
}

/// Srpski / Engleski (može oba) ili Custom: ručni unos ISO kodova.
fn language_dialog(a: &App) {
    let p = a.core.prefs.clone();
    let codes = p.sub_lang_list();
    let serb = codes.iter().any(|c| SERBIAN.contains(&c.as_str()));
    let eng = codes.iter().any(|c| c == "eng" || c == "en");
    let cur = p.sub_langs();
    dialogs::multi(
        tr("Subtitle languages", "Jezici titlova"),
        &[tr("English", "Engleski").to_string(), tr("Serbian", "Srpski").to_string()],
        &[eng, serb],
        |c| {
            let mut list: Vec<&str> = vec![];
            if c[0] {
                list.push("eng");
            }
            if c[1] {
                list.extend(SERBIAN);
            }
            let a = app();
            if list.is_empty() {
                a.toast(tr("Select at least one language (or Custom)", "Izaberi bar jedan jezik (ili Custom)"));
            } else {
                a.core.prefs.set_sub_langs(&list.join(","));
                after_set(&a);
            }
        },
        Some((
            "Custom…".into(),
            Box::new(move || {
                dialogs::input(
                    tr("Custom languages (ISO codes, in order)", "Custom jezici (ISO kodovi, redom)"),
                    tr("e.g. eng,srp,ger", "npr. srp,eng,ger"),
                    &cur,
                    false,
                    |v| {
                        let clean: Vec<String> = v.split([',', ' ', ';']).map(|x| x.trim().to_lowercase()).filter(|x| !x.is_empty()).collect();
                        if !clean.is_empty() {
                            let a = app();
                            a.core.prefs.set_sub_langs(&clean.join(","));
                            after_set(&a);
                        }
                    },
                );
            }) as Action,
        )),
    );
}

fn clear_cache(a: &App) {
    a.settings.borrow_mut().cache = "…".into();
    build(a);
    spawn(
        lumo_core::pool::bg(),
        || {
            lumo_core::http::clear_cache();
            // stari folder slika (Python verzija), ako postoji
            let img = paths::cache_dir().join("images");
            if img.exists() {
                let _ = std::fs::remove_dir_all(&img);
            }
            cache_label()
        },
        |label| {
            let a = app();
            a.settings.borrow_mut().cache = label;
            a.notice(tr("Cache cleared", "Keš obrisan"));
            if a.in_stack(Page::Settings) {
                build(&a);
            }
        },
    );
}

// --- folder za preuzimanja ------------------------------------------------------------------------

/// Novi folder za preuzimanja ("" = podrazumevani); vraća grešku ili None.
fn set_downloads_root(a: &App, value: &str) -> Option<String> {
    let v = value.trim();
    if v.is_empty() {
        a.core.prefs.set_downloads_dir("");
    } else {
        let p = expand_home(v);
        let ok = (|| -> std::io::Result<()> {
            std::fs::create_dir_all(&p)?;
            let probe = p.join(".lumo-proba");
            std::fs::write(&probe, b"ok")?;
            std::fs::remove_file(&probe)
        })();
        if ok.is_err() {
            return Some(tr("Cannot write to this folder.", "U ovaj folder nije moguće upisivati.").into());
        }
        a.core.prefs.set_downloads_dir(&p.to_string_lossy());
    }
    a.bump();
    None
}

fn expand_home(v: &str) -> PathBuf {
    if let Some(rest) = v.strip_prefix("~") {
        if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') {
            let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default();
            return home.join(rest.trim_start_matches(['/', '\\']));
        }
    }
    PathBuf::from(v)
}

fn apply_root(v: &str) {
    let a = app();
    if let Some(err) = set_downloads_root(&a, v) {
        a.toast(&err);
    }
    build(&a);
}

fn type_path(root: String) {
    let hint = if cfg!(windows) { tr("e.g. D:\\Videos\\Lumo", "npr. D:\\Video\\Lumo") } else { tr("e.g. /home/user/Videos/Lumo", "npr. /home/ja/Video/Lumo") };
    dialogs::input(tr("Downloads folder", "Folder za preuzimanja"), hint, &root, false, |v| apply_root(&v));
}

/// Folder za preuzimanja: izbor foldera, ručni unos putanje ili podrazumevani (Video/Lumo).
fn downloads_dialog(a: &App) {
    let root = a.core.downloads.root();
    let custom = !a.core.prefs.downloads_dir().is_empty();
    let root_s = root.to_string_lossy().to_string();
    let mut opts: Vec<(String, Action)> = vec![];
    {
        let r = root.clone();
        let rs = root_s.clone();
        opts.push((
            tr("Choose folder…", "Izaberi folder…").into(),
            Box::new(move || {
                crate::platform::pick_folder(tr("Downloads folder", "Folder za preuzimanja"), &r, move |res| match res {
                    Ok(Some(p)) => apply_root(&p.to_string_lossy()),
                    Ok(None) => {}
                    // nema sistemskog dijaloga: ručni unos
                    Err(()) => type_path(rs),
                });
            }),
        ));
    }
    {
        let rs = root_s.clone();
        opts.push((tr("Enter path…", "Upiši putanju…").into(), Box::new(move || type_path(rs))));
    }
    opts.push((tr("Open folder", "Otvori folder").into(), Box::new(|| crate::ui::downloads::open_folder(&app(), None))));
    if custom {
        opts.push((
            if cfg!(windows) {
                tr("Restore default (Videos\\Lumo)", "Vrati podrazumevani (Videos\\Lumo)")
            } else {
                tr("Restore default (Videos/Lumo)", "Vrati podrazumevani (Video/Lumo)")
            }
            .into(),
            Box::new(|| apply_root("")),
        ));
    }
    dialogs::menu(tr("Downloads folder", "Folder za preuzimanja"), opts);
}

// --- Stremio nalog ----------------------------------------------------------------------------

fn sync_now(notice: bool) {
    let a = app();
    if notice {
        a.notice(tr("Syncing…", "Sinhronizacija…"));
    }
    let core = a.core.clone();
    spawn(
        lumo_core::pool::bg(),
        move || core.stremio.sync(),
        |res| {
            let a = app();
            match &res.error {
                Some(e) => a.toast(&format!("{}: {}", tr("Sync failed", "Sinhronizacija nije uspela"), if e.is_empty() { tr("error", "greška") } else { e })),
                None => a.toast(&res.text()),
            }
            rev_changed(&a);
        },
    );
}

/// Stremio nalog: prijava (čuva se samo ključ sesije), ručna sinhronizacija, odjava.
fn stremio_dialog(a: &App) {
    let st = a.core.stremio.clone();
    let email = st.email().unwrap_or_default();
    if !st.logged_in() {
        dialogs::login(
            |email, pass| {
                let a = app();
                if email.trim().is_empty() || pass.is_empty() {
                    a.toast(tr("Enter e-mail and password", "Unesi e-mail i lozinku"));
                    return;
                }
                a.notice(tr("Signing in to Stremio…", "Prijavljivanje na Stremio…"));
                let core = a.core.clone();
                spawn(
                    lumo_core::pool::bg(),
                    move || core.stremio.connect(email.trim(), &pass).map_err(|e| e.to_string()),
                    |r| {
                        let a = app();
                        match r {
                            Ok(mail) => {
                                let msg = if is_sr() {
                                    format!("Prijavljen kao {mail} — usklađujem listu i istoriju…")
                                } else {
                                    format!("Signed in as {mail} — syncing list and watch history…")
                                };
                                a.toast(&msg);
                                rev_changed(&a);
                                sync_now(false);
                            }
                            Err(e) => {
                                a.toast(&format!("{}: {}", tr("Sign in failed", "Prijava nije uspela"), if e.is_empty() { tr("error", "greška").into() } else { e }));
                                rev_changed(&a);
                            }
                        }
                    },
                );
            },
            LoginOpts {
                title: Some(tr("Stremio account", "Stremio nalog").into()),
                ok_label: Some(tr("Sign in", "Prijavi se").into()),
                email: Some(email),
                message: Some(
                    tr(
                        "My list, \"Continue watching\" and watched episodes/movies will stay in sync between Lumo and Stremio both ways. Only the session key is saved (same as the Stremio app); your password is never stored.",
                        "Moja lista, „Nastavi gledanje“ i odgledane epizode i filmovi biće isti u Lumo-u i na Stremio-u, u oba smera. Čuva se samo ključ sesije (kao u Stremio aplikaciji), lozinka se ne čuva.",
                    )
                    .into(),
                ),
            },
        );
        return;
    }
    let em = email.clone();
    let opts: Vec<(String, Action)> = vec![
        (tr("Sync now", "Sinhronizuj sada").into(), Box::new(|| sync_now(true))),
        (
            tr("Sign out", "Odjavi se").into(),
            Box::new(move || {
                let msg = if is_sr() {
                    format!("Odjaviti se sa naloga {em}? Moja lista i istorija gledanja ostaju u Lumo-u.")
                } else {
                    format!("Sign out of {em}? Your list and watch history will remain in Lumo.")
                };
                dialogs::confirm(tr("Stremio account", "Stremio nalog"), &msg, tr("Sign out", "Odjavi se"), || {
                    let core = app().core.clone();
                    spawn(
                        lumo_core::pool::bg(),
                        move || core.stremio.logout(),
                        |_| {
                            let a = app();
                            a.toast(tr(
                                "Signed out of Stremio account. Your list and watch history remain in Lumo.",
                                "Odjavljen sa Stremio naloga. Moja lista i istorija ostaju u Lumo-u.",
                            ));
                            a.bump();
                            rev_changed(&a);
                        },
                    );
                });
            }),
        ),
    ];
    dialogs::menu(&format!("Stremio · {email}"), opts);
}

// --- vezivanje i tasteri ------------------------------------------------------------------------

fn activate_index(a: &App, i: i32) {
    let key = a.settings.borrow().keys.get(i.max(0) as usize).copied();
    if let Some(k) = key {
        activate(a, k);
    }
}

pub fn bind(ui: &MainWindow) {
    let g = ui.global::<SettingsState>();
    g.set_rows(ModelRc::from(app().settings.borrow().model.clone()));
    g.on_back(|| app().back());
    g.on_activate(|i| {
        let a = app();
        {
            let mut s = a.settings.borrow_mut();
            s.current = i;
            s.zone = 1;
        }
        push(&a);
        activate_index(&a, i);
    });
}

pub fn key(a: &App, k: KeyIn) -> bool {
    let (zone, cur, n) = {
        let s = a.settings.borrow();
        (s.zone, s.current, s.keys.len() as i32)
    };
    if zone == 0 {
        match k.k {
            K::Down => a.settings.borrow_mut().zone = 1,
            K::Ok | K::Space => {
                a.back();
                return true;
            }
            K::Up | K::Left | K::Right => {}
            _ => return false,
        }
    } else {
        match k.k {
            K::Up => {
                if cur <= 0 {
                    a.settings.borrow_mut().zone = 0;
                } else {
                    a.settings.borrow_mut().current -= 1;
                }
            }
            K::Down => {
                if cur + 1 < n {
                    a.settings.borrow_mut().current += 1;
                }
            }
            K::PageDown => a.settings.borrow_mut().current = (cur + 5).min(n - 1).max(0),
            K::PageUp => a.settings.borrow_mut().current = (cur - 5).max(0),
            K::Home => a.settings.borrow_mut().current = 0,
            K::End => a.settings.borrow_mut().current = (n - 1).max(0),
            K::Ok => {
                activate_index(a, cur);
                return true;
            }
            K::Left | K::Right => {}
            _ => return false,
        }
    }
    push(a);
    true
}
