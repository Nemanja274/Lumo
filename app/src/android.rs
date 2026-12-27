//! Android: pokretanje (android_main) i veza sa Java delom (rs.lumo.tv.LumoActivity) preko JNI-ja.
//!
//! Interfejs i plejer su isti kao na računaru (Slint + libmpv iz paketa dev.jdtech.mpv:libmpv).
//! Java deo radi samo ono što Android traži od aktivnosti: namere (linkovi, eksterni plejer),
//! položaj ekrana i sakrivanje traka u plejeru, ekran uključen, servisi sa obaveštenjem
//! (preuzimanja, torrent za eksterni plejer) i tasteri za medije sa daljinskog.

use jni::objects::{JClass, JObject, JObjectArray, JString, JValue};
use jni::sys::{jboolean, jint, jlong, JNI_FALSE, JNI_TRUE};
use jni::{JNIEnv, JavaVM};
use slint::android::android_activity::{AndroidApp, MainEvent, PollEvent};
use std::ffi::{c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Stranica koju treba otvoriti po pokretanju (dodir na obaveštenje o preuzimanju).
static PENDING_OPEN: Mutex<Option<String>> = Mutex::new(None);

/// Aktivna AndroidApp referenca: u android-activity 0.6+ `ndk_context::android_context().context()`
/// vraća `Application`, dok metode `LumoActivity` traže pravu `Activity` instancu (`app.activity_as_ptr()`).
static ANDROID_APP: Mutex<Option<AndroidApp>> = Mutex::new(None);

fn current_app() -> Option<AndroidApp> {
    ANDROID_APP.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn vm() -> Option<JavaVM> {
    let ptr = current_app()
        .map(|a| a.vm_as_ptr())
        .filter(|p| !p.is_null())
        .unwrap_or_else(|| ndk_context::android_context().vm());
    if ptr.is_null() {
        return None;
    }
    unsafe { JavaVM::from_raw(ptr.cast()) }.ok()
}

/// Poziv statičke metode klase LumoActivity; prvi argument je sama aktivnost.
fn call<R>(f: impl FnOnce(&mut JNIEnv, &JClass, &JObject) -> jni::errors::Result<R>) -> Option<R> {
    let app = current_app()?;
    let act_ptr = app.activity_as_ptr();
    let vm_ptr = app.vm_as_ptr();
    if act_ptr.is_null() || vm_ptr.is_null() {
        return None;
    }
    let vm = unsafe { JavaVM::from_raw(vm_ptr.cast()) }.ok()?;
    let mut env = vm.attach_current_thread().ok()?;
    // globalna referenca na LumoActivity koju drži `app` (ne briše se ovde; `app` živi tokom celog poziva)
    let act = unsafe { JObject::from_raw(act_ptr.cast()) };
    let r = env.get_object_class(&act).and_then(|cls| f(&mut env, &cls, &act));
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
    }
    r.ok()
}

fn jstr<'a>(env: &mut JNIEnv<'a>, s: &str) -> jni::errors::Result<JString<'a>> {
    env.new_string(s)
}

// --- pozivi iz Rust-a ------------------------------------------------------------------------------

/// Link u pregledaču / odgovarajućoj aplikaciji (YouTube, magnet…).
pub fn open_url(url: &str) -> bool {
    call(|env, cls, act| {
        let u = jstr(env, url)?;
        env.call_static_method(cls, "openUrl", "(Landroid/app/Activity;Ljava/lang/String;)Z", &[JValue::Object(act), (&u).into()])?.z()
    })
    .unwrap_or(false)
}

/// Eksterni plejer (VLC, Just Player…): ACTION_VIEW sa naslovom i zaglavljima.
pub fn open_video(url: &str, title: &str, headers: &[(String, String)]) -> bool {
    call(|env, cls, act| {
        let u = jstr(env, url)?;
        let t = jstr(env, title)?;
        let string_cls = env.find_class("java/lang/String")?;
        let arr: JObjectArray = env.new_object_array((headers.len() * 2) as i32, &string_cls, JObject::null())?;
        for (i, (k, v)) in headers.iter().enumerate() {
            let ks = jstr(env, k)?;
            let vs = jstr(env, v)?;
            env.set_object_array_element(&arr, (i * 2) as i32, &ks)?;
            env.set_object_array_element(&arr, (i * 2 + 1) as i32, &vs)?;
        }
        env.call_static_method(
            cls,
            "openVideo",
            "(Landroid/app/Activity;Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;)Z",
            &[JValue::Object(act), (&u).into(), (&t).into(), (&arr).into()],
        )?
        .z()
    })
    .unwrap_or(false)
}

/// Plejer otvoren/zatvoren: položeno + bez sistemskih traka dok se gleda.
pub fn player_mode(on: bool) {
    let _ = call(|env, cls, act| env.call_static_method(cls, "playerMode", "(Landroid/app/Activity;Z)V", &[JValue::Object(act), JValue::from(on)]).map(|_| ()));
}

/// Automatski ekvilajzer zvuka (Android DynamicsProcessing / LoudnessEnhancer) dok je plejer otvoren.
pub fn audio_equalizer(on: bool) {
    let _ = call(|env, cls, act| env.call_static_method(cls, "setAudioEqualizer", "(Landroid/app/Activity;Z)V", &[JValue::Object(act), JValue::from(on)]).map(|_| ()));
}

/// Ekran ne gasi dok video ide (FLAG_KEEP_SCREEN_ON).
pub fn keep_screen_on(on: bool) {
    let _ = call(|env, cls, act| env.call_static_method(cls, "keepScreenOn", "(Landroid/app/Activity;Z)V", &[JValue::Object(act), JValue::from(on)]).map(|_| ()));
}

/// Preuzimanja u toku: servis sa obaveštenjem drži proces živim (0 = gasi servis).
pub fn downloads_notification(active: usize, title: &str, text: &str, pct: i32) {
    let _ = call(|env, cls, act| {
        let t = jstr(env, title)?;
        let x = jstr(env, text)?;
        env.call_static_method(
            cls,
            "downloads",
            "(Landroid/app/Activity;ILjava/lang/String;Ljava/lang/String;I)V",
            &[JValue::Object(act), JValue::Int(active as jint), (&t).into(), (&x).into(), JValue::Int(pct)],
        )
        .map(|_| ())
    });
}

/// Android 13+: dozvola za obaveštenje o preuzimanju (pita se kad korisnik pokrene preuzimanje).
pub fn ask_notifications() {
    let _ = call(|env, cls, act| env.call_static_method(cls, "askNotifications", "(Landroid/app/Activity;)V", &[JValue::Object(act)]).map(|_| ()));
}

/// Eksterni plejer pušta torrent sa lokalnog servera: proces mora da ostane živ (servis).
pub fn torrent_service(on: bool) {
    let _ = call(|env, cls, act| env.call_static_method(cls, "torrentService", "(Landroid/app/Activity;Z)V", &[JValue::Object(act), JValue::from(on)]).map(|_| ()));
}

/// Pokreće sistemski instalater za preuzeti APK (1 = pokrenut, 2 = zatražena dozvola za nepoznate izvore, 0 = greška).
pub fn install_apk(path: &str) -> i32 {
    call(|env, cls, act| {
        let p = jstr(env, path)?;
        env.call_static_method(cls, "installApk", "(Landroid/app/Activity;Ljava/lang/String;)I", &[JValue::Object(act), (&p).into()])?.i()
    })
    .unwrap_or(0)
}

/// [files, cache, preuzimanja] iz aktivnosti.
fn dirs() -> Option<(PathBuf, PathBuf, PathBuf)> {
    call(|env, cls, act| {
        let arr: JObjectArray = env.call_static_method(cls, "dirs", "(Landroid/app/Activity;)[Ljava/lang/String;", &[JValue::Object(act)])?.l()?.into();
        let mut out = vec![];
        for i in 0..3 {
            let o: JString = env.get_object_array_element(&arr, i)?.into();
            let s: String = env.get_string(&o)?.into();
            out.push(PathBuf::from(s));
        }
        Ok((out[0].clone(), out[1].clone(), out[2].clone()))
    })
}

// --- pozivi iz Jave ---------------------------------------------------------------------------------

/// Tasteri za medije sa daljinskog (Slint ih ne prepoznaje): stižu iz LumoActivity.dispatchKeyEvent.
#[no_mangle]
pub extern "system" fn Java_rs_lumo_tv_LumoActivity_nativeKey(_env: JNIEnv, _cls: JClass, code: jint) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(a) = crate::app::try_app() {
            crate::player::page::media_key(&a, code);
        }
    });
}

/// Dodir na obaveštenje (npr. "downloads"): otvara tu stranicu.
#[no_mangle]
pub extern "system" fn Java_rs_lumo_tv_LumoActivity_nativeOpen(mut env: JNIEnv, _cls: JClass, page: JString) {
    let Ok(p) = env.get_string(&page).map(String::from) else { return };
    *PENDING_OPEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
    let _ = slint::invoke_from_event_loop(open_pending);
}

/// Android traži oslobađanje memorije (`onTrimMemory` / `onLowMemory`).
#[no_mangle]
pub extern "system" fn Java_rs_lumo_tv_LumoActivity_nativeTrimMemory(_env: JNIEnv, _cls: JClass, level: jint) {
    let _ = slint::invoke_from_event_loop(move || crate::app::trim_memory(level));
}

/// Servis za torrent pita da li eksterni plejer još čita sa lokalnog servera.
#[no_mangle]
pub extern "system" fn Java_rs_lumo_tv_TorrentService_nativeIdleFor(_env: JNIEnv, _cls: JClass, ms: jlong) -> jboolean {
    if lumo_core::torrent::server::server().is_idle_for(ms.max(0) as u64) {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

pub fn open_pending() {
    let Some(a) = crate::app::try_app() else { return };
    let p = PENDING_OPEN.lock().unwrap_or_else(|e| e.into_inner()).take();
    if p.as_deref() == Some("downloads") {
        crate::ui::downloads::open(&a);
    }
}

// --- pokretanje -------------------------------------------------------------------------------------

/// FFmpeg (libavcodec iz libmpv paketa) mora da zna JavaVM: MediaCodec dekodiranje i AudioTrack zvuk.
/// Poziva se lenjo tek pre prvog učitavanja libmpv.so, da FFmpeg biblioteke ne zauzimaju RAM dok plejer ne zatreba.
pub fn ensure_ffmpeg_vm() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| unsafe {
        let Ok(lib) = libloading::Library::new("libavcodec.so") else { return };
        if let Ok(f) = lib.get::<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>(b"av_jni_set_java_vm\0") {
            let vm_ptr = current_app()
                .map(|a| a.vm_as_ptr())
                .filter(|p| !p.is_null())
                .unwrap_or_else(|| ndk_context::android_context().vm());
            if !vm_ptr.is_null() {
                f(vm_ptr, std::ptr::null_mut());
            }
        }
        // ostaje učitana do kraja (libmpv koristi istu)
        std::mem::forget(lib);
    });
}

/// Font za titlove koje crta mpv (libass nema sistemske fontove na Androidu): kopija Roboto-a.
fn sub_font_dir(files: &Path) -> Option<(PathBuf, &'static str)> {
    let dir = files.join("fonts");
    let candidates: [(&str, &'static str); 4] = [
        ("/system/fonts/Roboto-Regular.ttf", "Roboto"),
        ("/system/fonts/RobotoStatic-Regular.ttf", "Roboto Static"),
        ("/system/fonts/NotoSans-Regular.ttf", "Noto Sans"),
        ("/system/fonts/DroidSans.ttf", "Droid Sans"),
    ];
    let marker = dir.join("family.txt");
    if let Ok(f) = std::fs::read_to_string(&marker) {
        if let Some((_, fam)) = candidates.iter().find(|(_, fam)| *fam == f.trim()) {
            return Some((dir, fam));
        }
    }
    let _ = std::fs::create_dir_all(&dir);
    for (src, fam) in candidates {
        if std::fs::copy(src, dir.join("subfont.ttf")).is_ok() {
            let _ = std::fs::write(&marker, fam);
            return Some((dir, fam));
        }
    }
    None
}

static MPV_OPTS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Dodatne mpv opcije za Android (fontovi za titlove).
pub fn mpv_options() -> Vec<(String, String)> {
    MPV_OPTS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Prvo pokretanje posle stare (Kotlin) verzije: podešavanja iz shared_prefs/lumo.xml u prefs.json.
/// Ostali fajlovi (biblioteka, Moja lista, addoni, Stremio nalog, preuzimanja) su isti.
fn migrate_prefs(files: &Path) {
    let target = files.join("prefs.json");
    if target.exists() {
        return;
    }
    let Some(base) = files.parent() else { return };
    let Ok(xml) = std::fs::read_to_string(base.join("shared_prefs").join("lumo.xml")) else { return };
    let mut m = serde_json::Map::new();
    for line in xml.lines() {
        let l = line.trim();
        let attr = |name: &str| -> Option<String> {
            let k = format!("{name}=\"");
            let i = l.find(&k)? + k.len();
            let j = l[i..].find('"')? + i;
            Some(unescape(&l[i..j]))
        };
        let Some(key) = attr("name") else { continue };
        if l.starts_with("<string") {
            let start = l.find('>').map(|i| i + 1);
            let end = l.rfind("</string>");
            if let (Some(s), Some(e)) = (start, end) {
                if s <= e {
                    m.insert(key, serde_json::Value::from(unescape(&l[s..e])));
                }
            }
        } else if l.starts_with("<boolean") {
            if let Some(v) = attr("value") {
                m.insert(key, serde_json::Value::from(v == "true"));
            }
        } else if l.starts_with("<int") || l.starts_with("<long") {
            if let Some(v) = attr("value").and_then(|v| v.parse::<i64>().ok()) {
                m.insert(key, serde_json::Value::from(v));
            }
        } else if l.starts_with("<float") {
            if let Some(v) = attr("value").and_then(|v| v.parse::<f64>().ok()) {
                m.insert(key, serde_json::Value::from(v));
            }
        }
    }
    // stara veličina titlova (0–2) pre "sub_size2"
    if !m.contains_key("sub_size2") {
        if let Some(old) = m.get("sub_size").and_then(|v| v.as_i64()) {
            m.insert("sub_size2".into(), serde_json::Value::from((old.clamp(0, 2) + 1) as i64));
        }
    }
    if !m.is_empty() {
        lumo_core::durable::write_atomic(&target, &serde_json::to_string_pretty(&serde_json::Value::Object(m)).unwrap_or_default(), false);
    }
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&#10;", "\n").replace("&amp;", "&")
}

struct AppGuard;
impl Drop for AppGuard {
    fn drop(&mut self) {
        *ANDROID_APP.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Traži od Android Bionic alokatora (Scudo/jemalloc) da odmah vrati slobodne memorijske stranice kernelu.
pub fn purge_allocator() {
    const M_PURGE: libc::c_int = -101;
    unsafe {
        extern "C" {
            fn mallopt(param: libc::c_int, value: libc::c_int) -> libc::c_int;
        }
        let _ = mallopt(M_PURGE, 0);
    }
}

/// Ulaz iz `android_main` (lib.rs).
pub fn main(app: AndroidApp) {
    *ANDROID_APP.lock().unwrap_or_else(|e| e.into_inner()) = Some(app.clone());
    let _app_guard = AppGuard;
    if lumo_core::prefs::is_low_ram_android() {
        // Scudo/jemalloc na Androidu sa malo RAM-a: brže vraćanje oslobođenih stranica (1 s umesto podrazumevanog zadržavanja).
        const M_DECAY_TIME: libc::c_int = -100;
        unsafe {
            extern "C" {
                fn mallopt(param: libc::c_int, value: libc::c_int) -> libc::c_int;
            }
            let _ = mallopt(M_DECAY_TIME, 1);
        }
    }
    // nit interfejsa ostaje vezana za JVM (pozivi aktivnosti bez stalnog kačenja/otkačivanja)
    if let Some(vm) = vm() {
        let _ = vm.attach_current_thread_permanently();
    }
    let (files, cache, downloads) = dirs().unwrap_or_else(|| {
        let files = app.internal_data_path().unwrap_or_else(|| PathBuf::from("/data/data/rs.lumo.tv/files"));
        let base = files.parent().map(Path::to_path_buf).unwrap_or_else(|| files.clone());
        (files.clone(), base.join("cache"), files.join("Movies").join("Lumo"))
    });
    lumo_core::paths::init(files.clone(), cache);
    lumo_core::paths::set_default_downloads_dir(downloads);
    migrate_prefs(&files);
    if let Some((dir, family)) = sub_font_dir(&files) {
        // isti proces može ponovo da pokrene aktivnost (nova nit android_main)
        let mut o = MPV_OPTS.lock().unwrap_or_else(|e| e.into_inner());
        o.clear();
        o.push(("sub-fonts-dir".into(), dir.to_string_lossy().to_string()));
        o.push(("sub-font".into(), family.into()));
    }
    lumo_core::awake::set_android_hook(keep_screen_on);
    let r = slint::android::init_with_event_listener(app, |ev| {
        if let PollEvent::Main(m) = ev {
            match m {
                MainEvent::Start => {
                    let _ = slint::invoke_from_event_loop(|| crate::app::app_visible(true));
                }
                MainEvent::Resume { .. } => {
                    let _ = slint::invoke_from_event_loop(crate::app::app_resumed);
                }
                MainEvent::Stop => {
                    let _ = slint::invoke_from_event_loop(|| crate::app::app_visible(false));
                }
                MainEvent::LowMemory => {
                    let _ = slint::invoke_from_event_loop(crate::app::low_memory);
                }
                _ => {}
            }
        }
    });
    if r.is_err() {
        return;
    }
    crate::run();
}
