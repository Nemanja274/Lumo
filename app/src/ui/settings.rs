//! Podešavanja (SettingsPage.qml): isti redovi i opcije kao na Androidu.

use crate::app::{app, spawn, App, KeyIn, K};
use crate::ui::dialogs::{self, Action, LoginOpts};
use crate::{MainWindow, Page, SettingRow, SettingsState, Theme, Tr};
use lumo_core::i18n::{self, is_sr, tr};
use lumo_core::prefs::{
    auto_buffer_mb, hwdec_names, intro_names, sub_bg_opacity_label, sub_opacity_label, sub_size_names, BUFFER_OPTIONS_MB, HWDEC_VALUES, SUB_BG_COLORS, SUB_BG_OPACITIES, SUB_EDGES, SUB_EDGE_COLORS,
    SUB_FONT_COLORS, SUB_OPACITIES,
};
use lumo_core::{lang, paths, quality};
use slint::{Color, ComponentHandle, Model, ModelRc, VecModel};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

const SERBIAN: [&str; 3] = ["srp", "hrv", "bos"];
const ANDROID: bool = cfg!(target_os = "android");

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum SubPage {
    #[default]
    Main,
    Advanced,
    Subtitles,
}

impl SubPage {
    fn code(self) -> i32 {
        match self {
            SubPage::Main => 0,
            SubPage::Advanced => 1,
            SubPage::Subtitles => 2,
        }
    }
}

pub struct Settings {
    keys: Vec<&'static str>,
    model: Rc<VecModel<SettingRow>>,
    /// 0 nazad, 1 spisak
    zone: i32,
    current: i32,
    /// trenutni podmeni (Glavna / Napredna / Izgled titlova)
    subpage: SubPage,
    /// zapamćen indeks u glavnom meniju pre ulaska u podmeni
    main_current: i32,
    view_seq: i32,
    /// veličina keša (računa se u pozadini)
    cache: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            keys: vec![],
            model: Rc::new(VecModel::default()),
            zone: 1,
            current: 0,
            subpage: SubPage::Main,
            main_current: 0,
            view_seq: 0,
            cache: "…".into(),
        }
    }
}

struct ItemSpec {
    key: &'static str,
    group: &'static str,
    icon: &'static str,
    title: String,
    value: String,
    summary: String,
    chevron: bool,
    muted_value: bool,
    swatch: Option<Color>,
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

/// Glavni ekran podešavanja, grupisan po kategorijama.
fn main_rows(a: &App) -> Vec<ItemSpec> {
    let p = &a.core.prefs;
    let st = &a.core.stremio;
    let logged_in = st.logged_in();
    let (sv, mut ss) = if logged_in {
        (
            st.email().filter(|e| !e.is_empty()).unwrap_or_else(|| tr("Connected", "Povezan").into()),
            tr(
                "My list, \"Continue watching\" and watched status sync with Stremio both ways",
                "Moja lista, „Nastavi gledanje“ i odgledano se usklađuju sa Stremio-om u oba smera",
            )
            .to_string(),
        )
    } else {
        (
            tr("Not connected", "Nije povezan").to_string(),
            tr(
                "Sign in to sync My list, \"Continue watching\" and watched history with Stremio",
                "Prijavi se za usklađivanje Moje liste, „Nastavi gledanje“ i istorije sa Stremio-om",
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
    let sub_style = p.sub_style();
    let inames = intro_names();
    let ui_lang_idx = i18n::LANGS.iter().position(|x| *x == p.ui_lang()).unwrap_or(0);
    let g_general = tr("GENERAL", "OPŠTE");
    let g_subs = tr("SUBTITLES", "TITLOVI");
    let g_playback = tr("PLAYBACK", "REPRODUKCIJA");
    let g_system = tr("SYSTEM", "SISTEM");

    let mut out = vec![
        ItemSpec {
            key: "language",
            group: g_general,
            icon: "language",
            title: tr("Language", "Jezik aplikacije").into(),
            value: i18n::LANG_NAMES[ui_lang_idx].into(),
            summary: tr("Interface language (English or Serbian)", "Jezik korisničkog interfejsa (Engleski ili Srpski)").into(),
            chevron: false,
            muted_value: false,
            swatch: None,
        },
        ItemSpec {
            key: "stremio",
            group: g_general,
            icon: "person",
            title: tr("Stremio account", "Stremio nalog").into(),
            value: sv,
            summary: ss,
            chevron: false,
            muted_value: !logged_in,
            swatch: None,
        },
        ItemSpec {
            key: "addons",
            group: g_general,
            icon: "extension",
            title: tr("Addons", "Addoni").into(),
            value: addons_value,
            summary: tr("Catalogs, streams and subtitles: add, reorder or remove addons", "Katalozi, izvori i titlovi: dodavanje, redosled i uklanjanje addona").into(),
            chevron: true,
            muted_value: false,
            swatch: None,
        },
        ItemSpec {
            key: "subLangs",
            group: g_subs,
            icon: "subtitles",
            title: tr("Subtitle languages", "Jezici titlova").into(),
            value: lang_label(&p.sub_langs()),
            summary: tr("Only subtitles in these languages are shown in the player", "U plejeru se prikazuju samo titlovi na ovim jezicima").into(),
            chevron: false,
            muted_value: false,
            swatch: None,
        },
        ItemSpec {
            key: "autoSubs",
            group: g_subs,
            icon: "check",
            title: tr("Auto-enable subtitles", "Automatski uključi titlove").into(),
            value: yes_no(p.auto_subs(), tr("Yes", "Da"), tr("No", "Ne")),
            summary: tr("Picks the first subtitle matching your language order", "Bira prvi titl po redosledu jezika").into(),
            chevron: false,
            muted_value: !p.auto_subs(),
            swatch: None,
        },
        ItemSpec {
            key: "subStyle",
            group: g_subs,
            icon: "palette",
            title: tr("Subtitle appearance", "Izgled titlova").into(),
            value: sub_style.summary(),
            summary: tr(
                "Font color, opacity, size, character edge & background (also available live in the player)",
                "Boja teksta, providnost, veličina, ivica slova i pozadina (dostupno i uživo u plejeru)",
            )
            .into(),
            chevron: true,
            muted_value: false,
            swatch: Some(crate::player::page::color_of(sub_style.font_color(), 100)),
        },
        ItemSpec {
            key: "autoSubSync",
            group: g_subs,
            icon: "sync",
            title: tr("Auto subtitle sync", "Automatska sinhronizacija titla").into(),
            value: yes_no(p.auto_sub_sync(), tr("On", "Uključena"), tr("Off", "Isključena")),
            summary: tr(
                "Listens to speech and aligns addon subtitles automatically throughout the episode",
                "Sluša govor i automatski poravnava titl sa addona kroz celu epizodu",
            )
            .into(),
            chevron: false,
            muted_value: !p.auto_sub_sync(),
            swatch: None,
        },
        ItemSpec {
            key: "introMode",
            group: g_playback,
            icon: "next",
            title: tr("Skip intro", "Preskakanje uvoda").into(),
            value: inames[(p.intro_mode().max(0) as usize).min(inames.len() - 1)].into(),
            summary: tr(
                "Detects series intros from audio and online databases (TheIntroDB / IntroDB)",
                "Prepoznaje uvod serije iz zvuka i online baza (TheIntroDB / IntroDB)",
            )
            .into(),
            chevron: false,
            muted_value: p.intro_mode() == 0,
            swatch: None,
        },
        ItemSpec {
            key: "autoNext",
            group: g_playback,
            icon: "play",
            title: tr("Auto-play next episode", "Automatski sledeća epizoda").into(),
            value: yes_no(p.auto_next_episode(), tr("On", "Uključeno"), tr("Off", "Isključeno")),
            summary: tr(
                "Shows a countdown near the end of an episode and starts the next one automatically",
                "Prikazuje odbrojavanje pred kraj epizode i automatski pušta sledeću",
            )
            .into(),
            chevron: false,
            muted_value: !p.auto_next_episode(),
            swatch: None,
        },
        ItemSpec {
            key: "seekStep",
            group: g_playback,
            icon: "forward",
            title: tr("Quick seek step", "Korak brzog premotavanja").into(),
            value: format!("{} s", p.seek_step_secs()),
            summary: tr(
                "Skip amount for Left/Right arrows and rewind/forward buttons in the player",
                "Koliko sekundi preskaču strelice levo/desno i dugmad za premotavanje u plejeru",
            )
            .into(),
            chevron: false,
            muted_value: false,
            swatch: None,
        },
        ItemSpec {
            key: "autoSoundEq",
            group: g_playback,
            icon: "equalizer",
            title: tr("Auto sound equalizer", "Automatski ekvilajzer zvuka").into(),
            value: yes_no(p.auto_sound_eq(), tr("On", "Uključen"), tr("Off", "Isključen")),
            summary: tr(
                "Brings up quiet dialogue and softens loud sound effects automatically (also in player Audio menu)",
                "Automatski pojačava tih govor i utišava preglasne efekte i eksplozije (dostupno i u Audio meniju plejera)",
            )
            .into(),
            chevron: false,
            muted_value: !p.auto_sound_eq(),
            swatch: None,
        },
        ItemSpec {
            key: "quality",
            group: g_playback,
            icon: "hd",
            title: tr("Stream quality", "Kvalitet izvora").into(),
            value: quality_label(&p.hidden_qualities()),
            summary: tr("Disabled qualities are hidden from the streams list", "Isključeni kvaliteti se ne prikazuju u listi izvora").into(),
            chevron: false,
            muted_value: false,
            swatch: None,
        },
    ];
    if !ANDROID {
        out.push(ItemSpec {
            key: "downloads",
            group: g_playback,
            icon: "folder",
            title: tr("Downloads folder", "Folder za preuzimanja").into(),
            value: a.core.downloads.root().to_string_lossy().to_string(),
            summary: tr(
                "Where downloaded series and movies are saved (existing downloads stay where they are)",
                "Gde se čuvaju preuzete serije i filmovi (već preuzeto ostaje u starom folderu)",
            )
            .into(),
            chevron: false,
            muted_value: true,
            swatch: None,
        });
    }
    out.push(ItemSpec {
        key: "advanced",
        group: g_system,
        icon: "tune",
        title: tr("Advanced settings", "Napredna podešavanja").into(),
        value: tr("10 options", "10 opcija").into(),
        summary: tr(
            "Privacy mode, proxy, torrent sources, video buffer, hardware decoding, ultra mode, player, cache",
            "Privatnost, proxy, torrent izvori, bafer, hardversko dekodiranje, ultra režim, plejer, keš",
        )
        .into(),
        chevron: true,
        muted_value: true,
        swatch: None,
    });
    let (upd_val, upd_sum) = crate::ui::update::settings_row(a);
    let upd_muted = upd_val == tr("Up to date", "Ažurno") || upd_val == tr("Not configured", "Nije podešeno");
    out.push(ItemSpec {
        key: "update",
        group: g_system,
        icon: "update",
        title: tr("Check for updates", "Proveri ažuriranja").into(),
        value: upd_val,
        summary: upd_sum,
        chevron: false,
        muted_value: upd_muted,
        swatch: None,
    });
    out
}

/// Podmeni „Izgled titlova“ (sa pregledom uživo iznad).
fn subtitle_rows(a: &App) -> Vec<ItemSpec> {
    let st = a.core.prefs.sub_style();
    let sizes = sub_size_names();
    let fc = st.font_color();
    let ec = st.edge_color();
    let bc = st.bg_color();
    let no_edge = st.edge().code == 0;
    let no_bg = st.bg_opacity == 0;
    let g_text = tr("TEXT", "TEKST");
    let g_edge = tr("CHARACTER EDGE", "IVICA SLOVA");
    let g_bg = tr("BACKGROUND", "POZADINA");
    let g_reset = tr("ACTIONS", "RADNJE");

    vec![
        ItemSpec {
            key: "subFontColor",
            group: g_text,
            icon: "palette",
            title: tr("Font color", "Boja teksta").into(),
            value: fc.label().into(),
            summary: tr("Color of subtitle lettering", "Boja slova titla").into(),
            chevron: false,
            muted_value: false,
            swatch: Some(crate::player::page::color_of(fc, 100)),
        },
        ItemSpec {
            key: "subFontOpacity",
            group: g_text,
            icon: "opacity",
            title: tr("Font opacity", "Providnost teksta").into(),
            value: sub_opacity_label(st.font_opacity),
            summary: tr("Transparency of subtitle text", "Providnost slova titla").into(),
            chevron: false,
            muted_value: false,
            swatch: None,
        },
        ItemSpec {
            key: "subSize",
            group: g_text,
            icon: "format-size",
            title: tr("Font size", "Veličina teksta").into(),
            value: sizes[st.size_idx.min(sizes.len() - 1)].into(),
            summary: tr("Scales proportionally with screen height", "Skalira se proporcionalno visini ekrana").into(),
            chevron: false,
            muted_value: false,
            swatch: None,
        },
        ItemSpec {
            key: "subEdge",
            group: g_edge,
            icon: "layers",
            title: tr("Character edge", "Ivica slova").into(),
            value: st.edge().label().into(),
            summary: tr("None, Raised, Depressed, Uniform outline, or Drop Shadow", "Bez ivice, Izdignuto, Uvučeno, Okvir ili Senka").into(),
            chevron: false,
            muted_value: no_edge,
            swatch: None,
        },
        ItemSpec {
            key: "subEdgeColor",
            group: g_edge,
            icon: "palette",
            title: tr("Edge color", "Boja ivice").into(),
            value: ec.label().into(),
            summary: tr("Color of the outline or shadow around letters", "Boja okvira ili senke oko slova").into(),
            chevron: false,
            muted_value: no_edge,
            swatch: Some(crate::player::page::color_of(ec, 100)),
        },
        ItemSpec {
            key: "subBgColor",
            group: g_bg,
            icon: "backdrop",
            title: tr("Background color", "Boja pozadine").into(),
            value: bc.label().into(),
            summary: tr("Color of the backdrop behind subtitle lines", "Boja pozadine iza redova titla").into(),
            chevron: false,
            muted_value: no_bg,
            swatch: Some(crate::player::page::color_of(bc, 100)),
        },
        ItemSpec {
            key: "subBgOpacity",
            group: g_bg,
            icon: "opacity",
            title: tr("Background opacity", "Providnost pozadine").into(),
            value: sub_bg_opacity_label(st.bg_opacity),
            summary: tr("Set above 0% to show a shaded box behind subtitles", "Postavi iznad 0% za tamnu podlogu iza titlova").into(),
            chevron: false,
            muted_value: no_bg,
            swatch: None,
        },
        ItemSpec {
            key: "subReset",
            group: g_reset,
            icon: "restore",
            title: tr("Reset to defaults", "Vrati podrazumevano").into(),
            value: "".into(),
            summary: tr("Restore default font size, white text, uniform outline and no background", "Vrati srednju veličinu, bela slova, okvir i bez pozadine").into(),
            chevron: false,
            muted_value: true,
            swatch: None,
        },
    ]
}

/// Podmeni „Napredna podešavanja“.
fn advanced_rows(a: &App, cache: &str) -> Vec<ItemSpec> {
    let p = &a.core.prefs;
    let buffer = p.buffer_mb();
    let hw = p.hwdec();
    let hw_i = HWDEC_VALUES.iter().position(|v| *v == hw).unwrap_or(0);
    let hnames = hwdec_names();
    let priv_on = p.privacy_mode();
    let proxy = p.proxy_url();
    let proxy_shown = if proxy.trim().is_empty() {
        tr("Off", "Isključen").to_string()
    } else {
        lumo_core::privacy::display_proxy(&proxy)
    };
    let block_p2p = p.block_direct_p2p();
    let g_privacy = tr("PRIVACY & SECURITY", "PRIVATNOST I BEZBEDNOST");
    let g_stream = tr("STREAMING & ENGINE", "STRIMING I ENGINE");
    let g_video = tr("VIDEO & PERFORMANCE", "VIDEO I PERFORMANSE");
    let g_storage = tr("INTERFACE & STORAGE", "INTERFEJS I MEMORIJA");

    vec![
        ItemSpec {
            key: "privacyMode",
            group: g_privacy,
            icon: "shield",
            title: tr("Privacy mode", "Režim privatnosti").into(),
            value: yes_no(priv_on, tr("On", "Uključen"), tr("Off", "Isključen")),
            summary: tr(
                "Encrypted DNS (DoH), anonymous identity (hides OS/device/app), disables torrent seeding, UPnP, LAN discovery & DHT disk cache",
                "Enkriptovani DNS (DoH), anoniman identitet (sakriva OS/uređaj/aplikaciju), bez seedovanja torrenta, UPnP, LAN-a i DHT fajla",
            )
            .into(),
            chevron: false,
            muted_value: !priv_on,
            swatch: None,
        },
        ItemSpec {
            key: "proxyUrl",
            group: g_privacy,
            icon: "lock",
            title: tr("Proxy (SOCKS5 / HTTP)", "Proxy (SOCKS5 / HTTP)").into(),
            value: proxy_shown,
            summary: tr(
                "Hide real IP & location via SOCKS5/Tor/VPN proxy (e.g. socks5h://127.0.0.1:9050). Disables direct UDP/DHT leaks",
                "Sakrij stvarnu IP adresu i lokaciju preko SOCKS5/Tor/VPN proxija (npr. socks5h://127.0.0.1:9050). Blokira direktna UDP/DHT curenja",
            )
            .into(),
            chevron: false,
            muted_value: proxy.trim().is_empty() || !priv_on,
            swatch: None,
        },
        ItemSpec {
            key: "blockP2p",
            group: g_privacy,
            icon: "block",
            title: tr("Block direct P2P torrents", "Blokiraj direktne P2P torrente").into(),
            value: yes_no(block_p2p, tr("On", "Uključeno"), tr("Off", "Isključeno")),
            summary: tr(
                "Prevents accidental IP exposure in public torrent swarms when no SOCKS5 proxy is configured (allows HTTPS/Debrid)",
                "Sprečava slučajno izlaganje IP adrese u javnim torrentima kad nema SOCKS5 proxija (dozvoljava HTTPS/Debrid)",
            )
            .into(),
            chevron: false,
            muted_value: !block_p2p || !priv_on,
            swatch: None,
        },
        ItemSpec {
            key: "server",
            group: g_stream,
            icon: "cloud",
            title: tr("Torrent sources", "Torrent izvori").into(),
            value: {
                let u = p.server_url();
                if u.is_empty() {
                    tr("Built-in engine", "Ugrađeni engine").into()
                } else {
                    u
                }
            },
            summary: tr(
                "Built-in engine works standalone; a Stremio server (e.g. on another PC) is used if set",
                "Ugrađeni engine radi sam; Stremio server (npr. na drugom računaru) se koristi ako je zadat",
            )
            .into(),
            chevron: false,
            muted_value: false,
            swatch: None,
        },
        ItemSpec {
            key: "buffer",
            group: g_stream,
            icon: "storage",
            title: tr("Video buffer", "Bafer za video").into(),
            value: if buffer <= 0 {
                format!("{} ({} MB)", tr("Automatic", "Automatski"), auto_buffer_mb())
            } else {
                format!("{buffer} MB")
            },
            summary: tr(
                "How much video the player buffers ahead in RAM — more helps on slower connections",
                "Koliko videa plejer drži unapred u memoriji — više pomaže na sporijem internetu",
            )
            .into(),
            chevron: false,
            muted_value: false,
            swatch: None,
        },
        ItemSpec {
            key: "hwdec",
            group: g_video,
            icon: "memory",
            title: tr("Hardware decoding", "Hardversko dekodiranje").into(),
            value: hnames[hw_i].into(),
            summary: tr(
                "Decode video on your GPU (lower CPU usage). If video looks wrong, try compatibility mode",
                "Video dekodira grafička kartica (manje opterećenje procesora). Ako slika ne valja, probaj kompatibilni režim",
            )
            .into(),
            chevron: false,
            muted_value: hw == "no",
            swatch: None,
        },
        ItemSpec {
            key: "player",
            group: g_video,
            icon: "tv",
            title: tr("Player", "Plejer").into(),
            value: if p.external_player() { external_name().into() } else { tr("Built-in", "Ugrađeni").into() },
            summary: tr(
                "Choose between the built-in libmpv player or an external video player",
                "Izaberi ugrađeni libmpv plejer ili eksterni video plejer",
            )
            .into(),
            chevron: false,
            muted_value: false,
            swatch: None,
        },
        ItemSpec {
            key: "ultra",
            group: g_video,
            icon: "bolt",
            title: "Ultra performance mode".into(),
            value: yes_no(p.ultra_performance(), tr("On", "Uključen"), tr("Off", "Isključen")),
            summary: tr(
                "Disables all UI animations (focus, transitions, dialogs, scrolling) — for low-end devices",
                "Isključuje sve animacije (fokus, prelazi, dijalozi, skrolovanje) — za slabije uređaje",
            )
            .into(),
            chevron: false,
            muted_value: !p.ultra_performance(),
            swatch: None,
        },
        ItemSpec {
            key: "notifications",
            group: g_storage,
            icon: "notifications",
            title: tr("On-screen notifications", "Obaveštenja na ekranu").into(),
            value: yes_no(p.notifications(), tr("On", "Uključena"), tr("Off", "Isključena")),
            summary: tr(
                "Short status messages like \"Subtitle synced\", \"Resuming from…\", \"Next episode…\" (errors always show)",
                "Kratke poruke kao „Titl usklađen“, „Nastavljam od…“, „Sledeća epizoda…“ (greške se uvek prikazuju)",
            )
            .into(),
            chevron: false,
            muted_value: !p.notifications(),
            swatch: None,
        },
        ItemSpec {
            key: "cache",
            group: g_storage,
            icon: "delete",
            title: tr("Clear cache", "Obriši keš").into(),
            value: cache.to_string(),
            summary: tr("Cached poster images and addon responses", "Keširane slike postera i odgovori addona").into(),
            chevron: false,
            muted_value: true,
            swatch: None,
        },
    ]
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
    g.set_subpage(s.subpage.code());
    g.set_sub_style(crate::player::page::slint_sub_style(a.core.prefs.sub_style()));
    g.set_sub_preview_lines(crate::player::page::preview_sub_lines());
    g.set_version_label(format!("Lumo v{}", env!("CARGO_PKG_VERSION")).into());
    g.set_zone(s.zone);
    g.set_current(s.current);
    g.set_view_seq(s.view_seq);
}

/// Ponovo gradi redove (vrednosti); položaj i fokus ostaju.
fn build(a: &App) {
    let (subpage, cache) = {
        let s = a.settings.borrow();
        (s.subpage, s.cache.clone())
    };
    let r = match subpage {
        SubPage::Main => main_rows(a),
        SubPage::Advanced => advanced_rows(a, &cache),
        SubPage::Subtitles => subtitle_rows(a),
    };
    {
        let mut s = a.settings.borrow_mut();
        let mut last_group = "";
        let items: Vec<SettingRow> = r
            .iter()
            .map(|it| {
                let show_group = it.group != last_group;
                last_group = it.group;
                SettingRow {
                    key: it.key.into(),
                    group: it.group.into(),
                    show_group,
                    icon: it.icon.into(),
                    title: it.title.as_str().into(),
                    value: it.value.as_str().into(),
                    summary: it.summary.as_str().into(),
                    chevron: it.chevron,
                    muted_value: it.muted_value,
                    swatch: it.swatch.unwrap_or_default(),
                    has_swatch: it.swatch.is_some(),
                }
            })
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
        s.keys = r.iter().map(|x| x.key).collect();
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
        s.subpage = SubPage::Main;
        s.main_current = 0;
        s.zone = 1;
        s.current = 0;
        s.view_seq += 1;
    }
    a.push(Page::Settings);
    build(a);
    refresh_cache_size();
}

/// Povratak iz podmenija („Napredna podešavanja“ ili „Izgled titlova“) nazad u glavna podešavanja.
pub fn back(a: &App) -> bool {
    let was_sub = {
        let mut s = a.settings.borrow_mut();
        if s.subpage == SubPage::Main {
            return false;
        }
        s.subpage = SubPage::Main;
        s.zone = 1;
        s.current = s.main_current;
        s.view_seq += 1;
        true
    };
    if was_sub {
        build(a);
    }
    was_sub
}

fn open_subpage(a: &App, target: SubPage) {
    {
        let mut s = a.settings.borrow_mut();
        s.main_current = s.current;
        s.subpage = target;
        s.zone = 1;
        s.current = 0;
        s.view_seq += 1;
    }
    build(a);
    if target == SubPage::Advanced {
        refresh_cache_size();
    }
}

fn after_sub_style_set(a: &App) {
    crate::player::controller::with_player(|pl| pl.refresh_sub_style());
    after_set(a);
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
        "subStyle" => open_subpage(a, SubPage::Subtitles),
        "subFontColor" => {
            let names: Vec<String> = SUB_FONT_COLORS.iter().map(|c| c.label().to_string()).collect();
            let colors: Vec<Color> = SUB_FONT_COLORS.iter().map(|c| crate::player::page::color_of(*c, 100)).collect();
            dialogs::choose_colored(tr("Font color", "Boja teksta"), &names, &colors, p.sub_color_idx() as i32, move |i| {
                p.set_sub_color_idx(i);
                after_sub_style_set(&app());
            });
        }
        "subFontOpacity" => {
            let names: Vec<String> = SUB_OPACITIES.iter().map(|o| sub_opacity_label(*o)).collect();
            let sel = SUB_OPACITIES.iter().position(|x| *x == p.sub_opacity()).unwrap_or(0);
            dialogs::choose(tr("Font opacity", "Providnost teksta"), &names, sel as i32, move |i| {
                if let Some(&v) = SUB_OPACITIES.get(i) {
                    p.set_sub_opacity(v);
                    after_sub_style_set(&app());
                }
            });
        }
        "subSize" => {
            let names: Vec<String> = sub_size_names().iter().map(|s| s.to_string()).collect();
            dialogs::choose(tr("Font size", "Veličina teksta"), &names, p.sub_size() as i32, move |i| {
                p.set_sub_size(i);
                after_sub_style_set(&app());
            });
        }
        "subEdge" => {
            let names: Vec<String> = SUB_EDGES.iter().map(|e| e.label().to_string()).collect();
            dialogs::choose(tr("Character edge", "Ivica slova"), &names, p.sub_edge_idx() as i32, move |i| {
                p.set_sub_edge_idx(i);
                after_sub_style_set(&app());
            });
        }
        "subEdgeColor" => {
            let names: Vec<String> = SUB_EDGE_COLORS.iter().map(|c| c.label().to_string()).collect();
            let colors: Vec<Color> = SUB_EDGE_COLORS.iter().map(|c| crate::player::page::color_of(*c, 100)).collect();
            dialogs::choose_colored(tr("Edge color", "Boja ivice"), &names, &colors, p.sub_edge_color_idx() as i32, move |i| {
                p.set_sub_edge_color_idx(i);
                after_sub_style_set(&app());
            });
        }
        "subBgColor" => {
            let names: Vec<String> = SUB_BG_COLORS.iter().map(|c| c.label().to_string()).collect();
            let colors: Vec<Color> = SUB_BG_COLORS.iter().map(|c| crate::player::page::color_of(*c, 100)).collect();
            dialogs::choose_colored(tr("Background color", "Boja pozadine"), &names, &colors, p.sub_bg_color_idx() as i32, move |i| {
                p.set_sub_bg_color_idx(i);
                after_sub_style_set(&app());
            });
        }
        "subBgOpacity" => {
            let names: Vec<String> = SUB_BG_OPACITIES.iter().map(|o| sub_bg_opacity_label(*o)).collect();
            let sel = SUB_BG_OPACITIES.iter().position(|x| *x == p.sub_bg_opacity()).unwrap_or(0);
            dialogs::choose(tr("Background opacity", "Providnost pozadine"), &names, sel as i32, move |i| {
                if let Some(&v) = SUB_BG_OPACITIES.get(i) {
                    p.set_sub_bg_opacity(v);
                    after_sub_style_set(&app());
                }
            });
        }
        "subReset" => {
            p.reset_sub_style();
            after_sub_style_set(a);
            a.toast(tr("Subtitle style reset to defaults", "Izgled titlova vraćen na podrazumevano"));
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
        "autoNext" => {
            let p2 = p.clone();
            choose_bool(
                tr("Auto-play next episode", "Automatski sledeća epizoda"),
                [tr("Off", "Isključeno"), tr("On", "Uključeno")],
                p.auto_next_episode(),
                1,
                move |v| p2.set_auto_next_episode(v),
            );
        }
        "seekStep" => {
            let opts = lumo_core::prefs::SEEK_STEP_OPTIONS;
            let labels: Vec<String> = opts.iter().map(|s| format!("{s} s")).collect();
            let cur = opts.iter().position(|&s| s == p.seek_step_secs()).unwrap_or(1) as i32;
            dialogs::choose(tr("Quick seek step", "Korak brzog premotavanja"), &labels, cur, move |i| {
                if let Some(&secs) = opts.get(i as usize) {
                    p.set_seek_step_secs(secs);
                    after_set(&app());
                }
            });
        }
        "autoSoundEq" => {
            let p2 = p.clone();
            choose_bool(
                tr("Auto sound equalizer", "Automatski ekvilajzer zvuka"),
                [tr("Off", "Isključen"), tr("On", "Uključen")],
                p.auto_sound_eq(),
                1,
                move |v| {
                    p2.set_auto_sound_eq(v);
                    crate::player::controller::with_player(|pl| pl.apply_audio_eq());
                },
            );
        }
        "privacyMode" => {
            let p2 = p.clone();
            choose_bool(
                tr("Privacy mode", "Režim privatnosti"),
                [tr("Off", "Isključen"), tr("On", "Uključen")],
                p.privacy_mode(),
                1,
                move |v| {
                    p2.set_privacy_mode(v);
                    if v && p2.proxy_url().is_empty() {
                        app().toast(tr(
                            "Privacy mode ON (DoH + no seeding). For full IP hiding on P2P torrents, also use a VPN, SOCKS5 proxy, or Debrid.",
                            "Režim privatnosti UKLJUČEN (DoH + bez seedovanja). Za potpuno skrivanje IP-a na P2P torrentima koristi i VPN, SOCKS5 proxy ili Debrid.",
                        ));
                    }
                },
            );
        }
        "proxyUrl" => {
            let cur = p.proxy_url();
            let p2 = p.clone();
            dialogs::choose(
                tr("Proxy (SOCKS5 / HTTP)", "Proxy (SOCKS5 / HTTP)"),
                &[tr("Off (direct)", "Isključen (direktno)").to_string(), tr("Set proxy URL…", "Unesi proxy adresu…").to_string()],
                if cur.is_empty() { 0 } else { 1 },
                move |i| {
                    if i == 0 {
                        p2.set_proxy_url("");
                        after_set(&app());
                    } else {
                        let p3 = p2.clone();
                        dialogs::input(
                            tr("Proxy URL (SOCKS5 or HTTP)", "Proxy adresa (SOCKS5 ili HTTP)"),
                            "socks5h://127.0.0.1:9050",
                            &cur,
                            false,
                            move |v| match lumo_core::privacy::validate_proxy(&v) {
                                Ok(clean) => {
                                    if !clean.is_empty() && !p3.privacy_mode() {
                                        p3.set_privacy_mode(true);
                                    }
                                    p3.set_proxy_url(&clean);
                                    after_set(&app());
                                }
                                Err(err) => app().toast(&err),
                            },
                        );
                    }
                },
            );
        }
        "blockP2p" => {
            let p2 = p.clone();
            choose_bool(
                tr("Block direct P2P torrents", "Blokiraj direktne P2P torrente"),
                [tr("Off", "Isključeno"), tr("On", "Uključeno")],
                p.block_direct_p2p(),
                1,
                move |v| {
                    if v && !p2.privacy_mode() {
                        p2.set_privacy_mode(true);
                    }
                    p2.set_block_direct_p2p(v);
                },
            );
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
        "advanced" => open_subpage(a, SubPage::Advanced),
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
