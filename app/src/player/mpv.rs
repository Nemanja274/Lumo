//! libmpv (učitava se dinamički: libmpv.so.2 / libmpv-2.dll / Android libmpv.so) — klijentski API i
//! render API (OpenGL). Samo ono što Lumo koristi.

#![allow(non_camel_case_types, dead_code)]

use serde_json::Value;
use std::ffi::{c_char, c_double, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

pub type mpv_handle = c_void;
pub type mpv_render_context = c_void;

pub const FMT_NONE: c_int = 0;
pub const FMT_STRING: c_int = 1;
pub const FMT_FLAG: c_int = 3;
pub const FMT_INT64: c_int = 4;
pub const FMT_DOUBLE: c_int = 5;
pub const FMT_NODE: c_int = 6;
pub const FMT_NODE_ARRAY: c_int = 7;
pub const FMT_NODE_MAP: c_int = 8;
pub const FMT_BYTE_ARRAY: c_int = 9;

pub const EV_NONE: c_int = 0;
pub const EV_SHUTDOWN: c_int = 1;
pub const EV_LOG_MESSAGE: c_int = 2;
pub const EV_COMMAND_REPLY: c_int = 5;
pub const EV_START_FILE: c_int = 6;
pub const EV_END_FILE: c_int = 7;
pub const EV_FILE_LOADED: c_int = 8;
pub const EV_VIDEO_RECONFIG: c_int = 17;
pub const EV_AUDIO_RECONFIG: c_int = 18;
pub const EV_SEEK: c_int = 20;
pub const EV_PLAYBACK_RESTART: c_int = 21;
pub const EV_PROPERTY_CHANGE: c_int = 22;

pub const END_EOF: c_int = 0;
pub const END_STOP: c_int = 2;
pub const END_QUIT: c_int = 3;
pub const END_ERROR: c_int = 4;
pub const END_REDIRECT: c_int = 5;

pub const RP_INVALID: c_int = 0;
pub const RP_API_TYPE: c_int = 1;
pub const RP_OPENGL_INIT_PARAMS: c_int = 2;
pub const RP_OPENGL_FBO: c_int = 3;
pub const RP_FLIP_Y: c_int = 4;
pub const RP_ADVANCED_CONTROL: c_int = 10;
pub const RP_BLOCK_FOR_TARGET_TIME: c_int = 12;
pub const UPDATE_FRAME: u64 = 1;

#[repr(C)]
pub struct mpv_event {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct mpv_event_property {
    pub name: *const c_char,
    pub format: c_int,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct mpv_event_end_file {
    pub reason: c_int,
    pub error: c_int,
    pub playlist_entry_id: i64,
    pub playlist_insert_id: i64,
    pub playlist_insert_num_entries: c_int,
}

#[repr(C)]
pub struct mpv_event_log_message {
    pub prefix: *const c_char,
    pub level: *const c_char,
    pub text: *const c_char,
    pub log_level: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union mpv_node_u {
    pub string: *mut c_char,
    pub flag: c_int,
    pub int64: i64,
    pub double_: c_double,
    pub list: *mut mpv_node_list,
    pub ba: *mut c_void,
}

#[repr(C)]
pub struct mpv_node {
    pub u: mpv_node_u,
    pub format: c_int,
}

#[repr(C)]
pub struct mpv_node_list {
    pub num: c_int,
    pub values: *mut mpv_node,
    pub keys: *mut *mut c_char,
}

#[repr(C)]
pub struct mpv_render_param {
    pub type_: c_int,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct mpv_opengl_init_params {
    pub get_proc_address: Option<unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char) -> *mut c_void>,
    pub get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
pub struct mpv_opengl_fbo {
    pub fbo: c_int,
    pub w: c_int,
    pub h: c_int,
    pub internal_format: c_int,
}

macro_rules! api {
    ($($name:ident : fn($($arg:ty),*) -> $ret:ty;)*) => {
        pub struct Api {
            _lib: libloading::Library,
            $(pub $name: unsafe extern "C" fn($($arg),*) -> $ret,)*
        }
        impl Api {
            unsafe fn load(lib: libloading::Library) -> Result<Api, String> {
                $(let $name = *lib.get::<unsafe extern "C" fn($($arg),*) -> $ret>(concat!(stringify!($name), "\0").as_bytes()).map_err(|e| format!("{}: {e}", stringify!($name)))?;)*
                Ok(Api { _lib: lib, $($name,)* })
            }
        }
    };
}

api! {
    mpv_client_api_version: fn() -> u64;
    mpv_error_string: fn(c_int) -> *const c_char;
    mpv_free: fn(*mut c_void) -> ();
    mpv_create: fn() -> *mut mpv_handle;
    mpv_initialize: fn(*mut mpv_handle) -> c_int;
    mpv_terminate_destroy: fn(*mut mpv_handle) -> ();
    mpv_set_option_string: fn(*mut mpv_handle, *const c_char, *const c_char) -> c_int;
    mpv_command: fn(*mut mpv_handle, *mut *const c_char) -> c_int;
    mpv_command_async: fn(*mut mpv_handle, u64, *mut *const c_char) -> c_int;
    mpv_set_property: fn(*mut mpv_handle, *const c_char, c_int, *mut c_void) -> c_int;
    mpv_set_property_string: fn(*mut mpv_handle, *const c_char, *const c_char) -> c_int;
    mpv_set_property_async: fn(*mut mpv_handle, u64, *const c_char, c_int, *mut c_void) -> c_int;
    mpv_get_property: fn(*mut mpv_handle, *const c_char, c_int, *mut c_void) -> c_int;
    mpv_get_property_string: fn(*mut mpv_handle, *const c_char) -> *mut c_char;
    mpv_observe_property: fn(*mut mpv_handle, u64, *const c_char, c_int) -> c_int;
    mpv_request_log_messages: fn(*mut mpv_handle, *const c_char) -> c_int;
    mpv_wait_event: fn(*mut mpv_handle, c_double) -> *mut mpv_event;
    mpv_wakeup: fn(*mut mpv_handle) -> ();
    mpv_free_node_contents: fn(*mut mpv_node) -> ();
    mpv_render_context_create: fn(*mut *mut mpv_render_context, *mut mpv_handle, *mut mpv_render_param) -> c_int;
    mpv_render_context_render: fn(*mut mpv_render_context, *mut mpv_render_param) -> c_int;
    mpv_render_context_set_update_callback: fn(*mut mpv_render_context, Option<unsafe extern "C" fn(*mut c_void)>, *mut c_void) -> ();
    mpv_render_context_update: fn(*mut mpv_render_context) -> u64;
    mpv_render_context_report_swap: fn(*mut mpv_render_context) -> ();
    mpv_render_context_free: fn(*mut mpv_render_context) -> ();
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();

fn lib_names() -> &'static [&'static str] {
    if cfg!(target_os = "android") {
        &["libmpv.so"]
    } else if cfg!(windows) {
        &["libmpv-2.dll", "mpv-2.dll", "mpv-1.dll"]
    } else if cfg!(target_os = "macos") {
        &["libmpv.2.dylib", "libmpv.dylib"]
    } else {
        &["libmpv.so.2", "libmpv.so", "libmpv.so.1"]
    }
}

/// Šta korisnik treba da uradi kad libmpv nije dostupan.
pub fn missing_help() -> &'static str {
    use lumo_core::i18n::tr;
    if cfg!(target_os = "android") {
        tr(
            "The app package is missing libmpv (rebuild the APK, see android/README.md).",
            "Paket aplikacije nema libmpv (napravi APK ponovo, vidi android/README.md).",
        )
    } else if cfg!(windows) {
        tr(
            "Run \"Download libmpv\" from the Start menu (Lumo) or run the installer again.",
            "Pokreni „Preuzmi libmpv“ iz Start menija (Lumo) ili ponovo pokreni instalaciju.",
        )
    } else {
        tr("Install mpv (on CachyOS: sudo pacman -S mpv).", "Instaliraj mpv (na CachyOS-u: sudo pacman -S mpv).")
    }
}

/// libmpv API ili poruka zašto nije dostupan.
pub fn api() -> Result<&'static Api, String> {
    API.get_or_init(|| {
        #[cfg(target_os = "android")]
        crate::android::ensure_ffmpeg_vm();
        let mut last = String::from(lumo_core::i18n::tr("libmpv not found", "libmpv nije pronađen"));
        let mut dirs: Vec<std::path::PathBuf> = vec![];
        if let Ok(exe) = std::env::current_exe() {
            if let Some(d) = exe.parent() {
                dirs.push(d.to_path_buf());
                dirs.push(d.join("mpv"));
            }
        }
        // greška fajla koji postoji (npr. pogrešna verzija) je korisnija od "nije pronađen"
        let mut found_err: Option<String> = None;
        for n in lib_names() {
            // prvo pored programa (Windows instalacija nosi svoj libmpv-2.dll), pa sistemske putanje
            for d in &dirs {
                let p = d.join(n);
                if p.exists() {
                    match unsafe { libloading::Library::new(&p) } {
                        Ok(l) => return unsafe { Api::load(l) },
                        Err(e) => found_err = Some(format!("{}: {e}", p.display())),
                    }
                }
            }
            match unsafe { libloading::Library::new(*n) } {
                Ok(l) => return unsafe { Api::load(l) },
                Err(e) => last = e.to_string(),
            }
        }
        Err(found_err.unwrap_or(last))
    })
    .as_ref()
    .map_err(|e| e.clone())
}

pub fn err_str(code: c_int) -> String {
    match api() {
        Ok(a) => unsafe { CStr::from_ptr((a.mpv_error_string)(code)).to_string_lossy().into_owned() },
        Err(e) => e,
    }
}

pub unsafe fn cstr(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

/// mpv_node -> JSON.
pub unsafe fn node_to_json(n: &mpv_node) -> Value {
    match n.format {
        FMT_STRING => Value::String(cstr(n.u.string)),
        FMT_FLAG => Value::Bool(n.u.flag != 0),
        FMT_INT64 => Value::from(n.u.int64),
        FMT_DOUBLE => serde_json::Number::from_f64(n.u.double_).map(Value::Number).unwrap_or(Value::Null),
        FMT_NODE_ARRAY => {
            let l = &*n.u.list;
            let mut out = Vec::with_capacity(l.num.max(0) as usize);
            for i in 0..l.num.max(0) as usize {
                out.push(node_to_json(&*l.values.add(i)));
            }
            Value::Array(out)
        }
        FMT_NODE_MAP => {
            let l = &*n.u.list;
            let mut m = serde_json::Map::new();
            for i in 0..l.num.max(0) as usize {
                m.insert(cstr(*l.keys.add(i)), node_to_json(&*l.values.add(i)));
            }
            Value::Object(m)
        }
        _ => Value::Null,
    }
}

/// Jedna mpv instanca (klijent). Bezbedno za pozive iz više niti (libmpv je thread-safe).
pub struct Mpv {
    pub h: *mut mpv_handle,
    api: &'static Api,
    closing: AtomicBool,
}

unsafe impl Send for Mpv {}
unsafe impl Sync for Mpv {}

impl Mpv {
    pub fn create() -> Result<Mpv, String> {
        let api = api()?;
        let h = unsafe { (api.mpv_create)() };
        if h.is_null() {
            return Err(lumo_core::i18n::tr("mpv_create failed", "mpv_create nije uspeo").into());
        }
        Ok(Mpv { h, api, closing: AtomicBool::new(false) })
    }

    pub fn api(&self) -> &'static Api {
        self.api
    }

    pub fn set_option(&self, name: &str, value: &str) -> Result<(), String> {
        let (n, v) = (CString::new(name).unwrap_or_default(), CString::new(value).unwrap_or_default());
        let r = unsafe { (self.api.mpv_set_option_string)(self.h, n.as_ptr(), v.as_ptr()) };
        if r < 0 {
            Err(format!("{name}={value}: {}", err_str(r)))
        } else {
            Ok(())
        }
    }

    pub fn initialize(&self) -> Result<(), String> {
        let r = unsafe { (self.api.mpv_initialize)(self.h) };
        if r < 0 {
            Err(err_str(r))
        } else {
            Ok(())
        }
    }

    fn argv(args: &[&str]) -> (Vec<CString>, Vec<*const c_char>) {
        let cs: Vec<CString> = args.iter().map(|a| CString::new(*a).unwrap_or_default()).collect();
        let mut ptrs: Vec<*const c_char> = cs.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        (cs, ptrs)
    }

    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        let (_cs, mut p) = Self::argv(args);
        let r = unsafe { (self.api.mpv_command)(self.h, p.as_mut_ptr()) };
        if r < 0 {
            Err(err_str(r))
        } else {
            Ok(())
        }
    }

    pub fn command_async(&self, id: u64, args: &[&str]) -> Result<(), String> {
        let (_cs, mut p) = Self::argv(args);
        let r = unsafe { (self.api.mpv_command_async)(self.h, id, p.as_mut_ptr()) };
        if r < 0 {
            Err(err_str(r))
        } else {
            Ok(())
        }
    }

    pub fn set_str(&self, name: &str, value: &str) -> Result<(), String> {
        let (n, v) = (CString::new(name).unwrap_or_default(), CString::new(value).unwrap_or_default());
        let r = unsafe { (self.api.mpv_set_property_string)(self.h, n.as_ptr(), v.as_ptr()) };
        if r < 0 {
            Err(format!("{name}: {}", err_str(r)))
        } else {
            Ok(())
        }
    }

    pub fn set_flag(&self, name: &str, v: bool) -> Result<(), String> {
        let n = CString::new(name).unwrap_or_default();
        let mut x: c_int = v as c_int;
        let r = unsafe { (self.api.mpv_set_property)(self.h, n.as_ptr(), FMT_FLAG, &mut x as *mut c_int as *mut c_void) };
        if r < 0 {
            Err(err_str(r))
        } else {
            Ok(())
        }
    }

    pub fn set_double(&self, name: &str, v: f64) -> Result<(), String> {
        let n = CString::new(name).unwrap_or_default();
        let mut x: f64 = v;
        let r = unsafe { (self.api.mpv_set_property)(self.h, n.as_ptr(), FMT_DOUBLE, &mut x as *mut f64 as *mut c_void) };
        if r < 0 {
            Err(err_str(r))
        } else {
            Ok(())
        }
    }

    pub fn set_int(&self, name: &str, v: i64) -> Result<(), String> {
        let n = CString::new(name).unwrap_or_default();
        let mut x: i64 = v;
        let r = unsafe { (self.api.mpv_set_property)(self.h, n.as_ptr(), FMT_INT64, &mut x as *mut i64 as *mut c_void) };
        if r < 0 {
            Err(err_str(r))
        } else {
            Ok(())
        }
    }

    pub fn get_str(&self, name: &str) -> Option<String> {
        let n = CString::new(name).ok()?;
        unsafe {
            let p = (self.api.mpv_get_property_string)(self.h, n.as_ptr());
            if p.is_null() {
                return None;
            }
            let s = cstr(p);
            (self.api.mpv_free)(p as *mut c_void);
            Some(s)
        }
    }

    pub fn get_double(&self, name: &str) -> Option<f64> {
        let n = CString::new(name).ok()?;
        let mut x: f64 = 0.0;
        let r = unsafe { (self.api.mpv_get_property)(self.h, n.as_ptr(), FMT_DOUBLE, &mut x as *mut f64 as *mut c_void) };
        (r >= 0).then_some(x)
    }

    pub fn get_int(&self, name: &str) -> Option<i64> {
        let n = CString::new(name).ok()?;
        let mut x: i64 = 0;
        let r = unsafe { (self.api.mpv_get_property)(self.h, n.as_ptr(), FMT_INT64, &mut x as *mut i64 as *mut c_void) };
        (r >= 0).then_some(x)
    }

    pub fn get_flag(&self, name: &str) -> Option<bool> {
        let n = CString::new(name).ok()?;
        let mut x: c_int = 0;
        let r = unsafe { (self.api.mpv_get_property)(self.h, n.as_ptr(), FMT_FLAG, &mut x as *mut c_int as *mut c_void) };
        (r >= 0).then_some(x != 0)
    }

    pub fn get_node(&self, name: &str) -> Option<Value> {
        let n = CString::new(name).ok()?;
        unsafe {
            let mut node: mpv_node = std::mem::zeroed();
            let r = (self.api.mpv_get_property)(self.h, n.as_ptr(), FMT_NODE, &mut node as *mut mpv_node as *mut c_void);
            if r < 0 {
                return None;
            }
            let v = node_to_json(&node);
            (self.api.mpv_free_node_contents)(&mut node);
            Some(v)
        }
    }

    pub fn observe(&self, id: u64, name: &str, format: c_int) {
        if let Ok(n) = CString::new(name) {
            unsafe {
                (self.api.mpv_observe_property)(self.h, id, n.as_ptr(), format);
            }
        }
    }

    pub fn request_log(&self, level: &str) {
        if let Ok(l) = CString::new(level) {
            unsafe {
                (self.api.mpv_request_log_messages)(self.h, l.as_ptr());
            }
        }
    }

    pub fn wait_event(&self, timeout: f64) -> *mut mpv_event {
        unsafe { (self.api.mpv_wait_event)(self.h, timeout) }
    }

    pub fn wakeup(&self) {
        unsafe { (self.api.mpv_wakeup)(self.h) }
    }

    /// Označava instancu za gašenje i budi nit događaja (`mpv_wait_event`) pre uništavanja.
    pub fn shutdown(&self) {
        self.closing.store(true, Ordering::SeqCst);
        if !self.h.is_null() {
            self.wakeup();
        }
    }

    pub fn is_closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    pub fn destroy(&mut self) {
        self.closing.store(true, Ordering::SeqCst);
        if !self.h.is_null() {
            unsafe { (self.api.mpv_terminate_destroy)(self.h) };
            self.h = std::ptr::null_mut();
        }
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        if self.h.is_null() {
            return;
        }
        let h = self.h as usize;
        self.h = std::ptr::null_mut();
        let api = self.api;
        // mpv_terminate_destroy može kratko da sačeka dekoder/mrežu — u pozadinskoj niti da UI ne zastane
        if std::thread::Builder::new()
            .name("lumo-mpv-free".into())
            .stack_size(256 * 1024)
            .spawn(move || unsafe { (api.mpv_terminate_destroy)(h as *mut mpv_handle) })
            .is_err()
        {
            unsafe { (api.mpv_terminate_destroy)(h as *mut mpv_handle) };
        }
    }
}

/// Događaj iz mpv-a, prepisan u Rust vrednosti (može da pređe u drugu nit).
#[derive(Debug, Clone)]
pub enum Event {
    Property(u64, String, Value),
    StartFile,
    FileLoaded,
    EndFile { reason: c_int, error: c_int },
    PlaybackRestart,
    Seek,
    VideoReconfig,
    AudioReconfig,
    CommandReply(u64, c_int),
    Log(String, String, String),
    Shutdown,
}

/// Prepisuje mpv_event (pre sledećeg mpv_wait_event poziva).
pub unsafe fn convert(e: *mut mpv_event) -> Option<Event> {
    if e.is_null() {
        return None;
    }
    let e = &*e;
    Some(match e.event_id {
        EV_NONE => return None,
        EV_SHUTDOWN => Event::Shutdown,
        EV_START_FILE => Event::StartFile,
        EV_FILE_LOADED => Event::FileLoaded,
        EV_PLAYBACK_RESTART => Event::PlaybackRestart,
        EV_SEEK => Event::Seek,
        EV_VIDEO_RECONFIG => Event::VideoReconfig,
        EV_AUDIO_RECONFIG => Event::AudioReconfig,
        EV_COMMAND_REPLY => Event::CommandReply(e.reply_userdata, e.error),
        EV_END_FILE => {
            let d = &*(e.data as *const mpv_event_end_file);
            Event::EndFile { reason: d.reason, error: d.error }
        }
        EV_LOG_MESSAGE => {
            let d = &*(e.data as *const mpv_event_log_message);
            Event::Log(cstr(d.prefix), cstr(d.level), cstr(d.text))
        }
        EV_PROPERTY_CHANGE => {
            let p = &*(e.data as *const mpv_event_property);
            let v = if p.data.is_null() {
                Value::Null
            } else {
                match p.format {
                    FMT_FLAG => Value::Bool(*(p.data as *const c_int) != 0),
                    FMT_INT64 => Value::from(*(p.data as *const i64)),
                    FMT_DOUBLE => serde_json::Number::from_f64(*(p.data as *const f64)).map(Value::Number).unwrap_or(Value::Null),
                    FMT_STRING => Value::String(cstr(*(p.data as *const *const c_char))),
                    FMT_NODE => node_to_json(&*(p.data as *const mpv_node)),
                    _ => Value::Null,
                }
            };
            Event::Property(e.reply_userdata, cstr(p.name), v)
        }
        _ => return None,
    })
}
