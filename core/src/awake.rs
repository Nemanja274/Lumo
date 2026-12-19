//! Ekran ostaje upaljen dok video svira: zabrana čuvara ekrana, gašenja monitora i spavanja sistema
//! (isto kao awake.py). mpv to radi sam samo kad ima svoj prozor; ovde crta u prozor aplikacije
//! (render API), pa aplikacija sama traži od sistema da ne gasi ekran dok video svira:
//!
//! - Linux (D-Bus sesije, prvo što radi): org.freedesktop.ScreenSaver.Inhibit (+ PowerManagement),
//!   org.gnome.SessionManager.Inhibit, org.freedesktop.portal.Inhibit; bez ičega od toga (goli X11):
//!   XResetScreenSaver na svakih 30 s. Zabrana važi dok je veza sa D-Bus-om otvorena.
//! - Windows: SetThreadExecutionState na posebnoj niti koja traje koliko i aplikacija.
//! - Android: FLAG_KEEP_SCREEN_ON preko povratnog poziva aplikacije (set_android_hook).

use parking_lot::{Condvar, Mutex};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const RETRY_S: f64 = 60.0;
const X11_EVERY_S: f64 = 30.0;

trait Backend: Send {
    fn acquire(&mut self) -> bool;
    fn release(&mut self);
    fn tick(&mut self) {}
    fn periodic(&self) -> bool {
        false
    }
    fn name(&self) -> String;
    fn shutdown(&mut self) {
        self.release();
    }
}

// ================================================================================================
// mali D-Bus klijent (samo pozivi metoda)

#[cfg(all(unix, not(target_os = "android")))]
mod dbus {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    #[derive(Debug, Clone)]
    pub enum Arg {
        S(String),
        U(u32),
        /// a{sv} sa string vrednostima
        DictSV(Vec<(String, String)>),
    }

    #[derive(Debug)]
    pub enum Val {
        S(String),
        U(u32),
        B(bool),
        Other,
    }

    pub struct Conn {
        s: UnixStream,
        serial: u32,
        buf: Vec<u8>,
    }

    fn pad(b: &mut Vec<u8>, a: usize) {
        while b.len() % a != 0 {
            b.push(0);
        }
    }

    fn put_str(b: &mut Vec<u8>, s: &str) {
        pad(b, 4);
        b.extend((s.len() as u32).to_le_bytes());
        b.extend(s.as_bytes());
        b.push(0);
    }

    fn put_sig(b: &mut Vec<u8>, s: &str) {
        b.push(s.len() as u8);
        b.extend(s.as_bytes());
        b.push(0);
    }

    fn put_arg(b: &mut Vec<u8>, a: &Arg) {
        match a {
            Arg::S(s) => put_str(b, s),
            Arg::U(u) => {
                pad(b, 4);
                b.extend(u.to_le_bytes());
            }
            Arg::DictSV(items) => {
                pad(b, 4);
                let len_at = b.len();
                b.extend([0u8; 4]);
                pad(b, 8);
                let start = b.len();
                for (k, v) in items {
                    pad(b, 8);
                    put_str(b, k);
                    put_sig(b, "s");
                    put_str(b, v);
                }
                let n = (b.len() - start) as u32;
                b[len_at..len_at + 4].copy_from_slice(&n.to_le_bytes());
            }
        }
    }

    fn sig_of(a: &Arg) -> &'static str {
        match a {
            Arg::S(_) => "s",
            Arg::U(_) => "u",
            Arg::DictSV(_) => "a{sv}",
        }
    }

    fn header_field(b: &mut Vec<u8>, code: u8, sig: &str, v: &str) {
        pad(b, 8);
        b.push(code);
        put_sig(b, sig);
        if sig == "g" {
            put_sig(b, v);
        } else {
            put_str(b, v);
        }
    }

    impl Conn {
        pub fn session() -> std::io::Result<Conn> {
            let addr = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default();
            let mut path: Option<String> = None;
            let mut abs = false;
            for part in addr.split(';') {
                let Some(rest) = part.strip_prefix("unix:") else { continue };
                for kv in rest.split(',') {
                    if let Some(p) = kv.strip_prefix("path=") {
                        path = Some(unescape(p));
                    } else if let Some(p) = kv.strip_prefix("abstract=") {
                        path = Some(unescape(p));
                        abs = true;
                    }
                }
                if path.is_some() {
                    break;
                }
            }
            if path.is_none() {
                let uid = unsafe { libc::getuid() };
                let p = format!("/run/user/{uid}/bus");
                if std::path::Path::new(&p).exists() {
                    path = Some(p);
                }
            }
            let path = path.ok_or_else(|| std::io::Error::other("nema D-Bus sesije"))?;
            let s = if abs { connect_abstract(&path)? } else { UnixStream::connect(&path)? };
            s.set_read_timeout(Some(Duration::from_secs(5)))?;
            s.set_write_timeout(Some(Duration::from_secs(5)))?;
            let mut c = Conn { s, serial: 0, buf: vec![] };
            c.auth()?;
            c.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "Hello", &[], true)
                .map_err(|e| std::io::Error::other(e))?;
            Ok(c)
        }

        fn auth(&mut self) -> std::io::Result<()> {
            let uid = unsafe { libc::getuid() };
            let hex: String = uid.to_string().bytes().map(|b| format!("{b:02x}")).collect();
            self.s.write_all(format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes())?;
            let line = self.read_line()?;
            if !line.starts_with("OK") {
                return Err(std::io::Error::other("D-Bus autentifikacija nije uspela"));
            }
            self.s.write_all(b"BEGIN\r\n")
        }

        fn read_line(&mut self) -> std::io::Result<String> {
            let mut out = vec![];
            let mut b = [0u8; 1];
            loop {
                self.s.read_exact(&mut b)?;
                out.push(b[0]);
                if out.ends_with(b"\r\n") || out.len() > 4096 {
                    break;
                }
            }
            Ok(String::from_utf8_lossy(&out).into_owned())
        }

        fn fill(&mut self, n: usize) -> std::io::Result<()> {
            let mut tmp = [0u8; 4096];
            while self.buf.len() < n {
                let k = self.s.read(&mut tmp)?;
                if k == 0 {
                    return Err(std::io::Error::other("D-Bus veza je zatvorena"));
                }
                self.buf.extend_from_slice(&tmp[..k]);
            }
            Ok(())
        }

        /// Poziv metoda; vraća prvu vrednost odgovora (ili grešku).
        pub fn call(&mut self, dest: &str, path: &str, iface: &str, member: &str, args: &[Arg], auto_start: bool) -> Result<Vec<Val>, String> {
            self.serial += 1;
            let serial = self.serial;
            let sig: String = args.iter().map(sig_of).collect();
            let mut body = vec![];
            for a in args {
                put_arg(&mut body, a);
            }
            let mut h = vec![b'l', 1, if auto_start { 0 } else { 2 }, 1];
            h.extend((body.len() as u32).to_le_bytes());
            h.extend(serial.to_le_bytes());
            let len_at = h.len();
            h.extend([0u8; 4]);
            let start = h.len();
            header_field(&mut h, 1, "o", path);
            header_field(&mut h, 2, "s", iface);
            header_field(&mut h, 3, "s", member);
            header_field(&mut h, 6, "s", dest);
            if !sig.is_empty() {
                header_field(&mut h, 8, "g", &sig);
            }
            let n = (h.len() - start) as u32;
            h[len_at..len_at + 4].copy_from_slice(&n.to_le_bytes());
            pad(&mut h, 8);
            h.extend(body);
            self.s.write_all(&h).map_err(|e| e.to_string())?;
            // čeka odgovor na ovaj poziv (signali i ostalo se preskaču)
            let deadline = std::time::Instant::now() + Duration::from_secs(8);
            loop {
                if std::time::Instant::now() > deadline {
                    return Err("isteklo vreme".into());
                }
                self.fill(16).map_err(|e| e.to_string())?;
                let little = self.buf[0] == b'l';
                let u = |b: &[u8]| if little { u32::from_le_bytes(b.try_into().unwrap()) } else { u32::from_be_bytes(b.try_into().unwrap()) };
                let kind = self.buf[1];
                let body_len = u(&self.buf[4..8]) as usize;
                let fields_len = u(&self.buf[12..16]) as usize;
                let hdr = (16 + fields_len).div_ceil(8) * 8;
                self.fill(hdr + body_len).map_err(|e| e.to_string())?;
                let msg: Vec<u8> = self.buf.drain(..hdr + body_len).collect();
                // polja zaglavlja: reply serial (5), signatura (8), ime greške (4)
                let (mut reply_to, mut rsig, mut ename) = (0u32, String::new(), String::new());
                let mut p = 16;
                while p < 16 + fields_len {
                    p = p.div_ceil(8) * 8;
                    if p >= 16 + fields_len {
                        break;
                    }
                    let code = msg[p];
                    let sl = msg[p + 1] as usize;
                    let vsig = String::from_utf8_lossy(&msg[p + 2..p + 2 + sl]).into_owned();
                    p += 2 + sl + 1;
                    match vsig.as_str() {
                        "u" => {
                            p = p.div_ceil(4) * 4;
                            if code == 5 {
                                reply_to = u(&msg[p..p + 4]);
                            }
                            p += 4;
                        }
                        "s" | "o" => {
                            p = p.div_ceil(4) * 4;
                            let l = u(&msg[p..p + 4]) as usize;
                            let s = String::from_utf8_lossy(&msg[p + 4..p + 4 + l]).into_owned();
                            if code == 4 {
                                ename = s;
                            }
                            p += 4 + l + 1;
                        }
                        "g" => {
                            let l = msg[p] as usize;
                            let s = String::from_utf8_lossy(&msg[p + 1..p + 1 + l]).into_owned();
                            if code == 8 {
                                rsig = s;
                            }
                            p += 1 + l + 1;
                        }
                        _ => break,
                    }
                }
                if reply_to != serial || (kind != 2 && kind != 3) {
                    continue;
                }
                let body = &msg[hdr..];
                let mut out = vec![];
                let mut q = 0usize;
                for c in rsig.chars() {
                    match c {
                        'u' => {
                            q = q.div_ceil(4) * 4;
                            out.push(Val::U(u(&body[q..q + 4])));
                            q += 4;
                        }
                        'b' => {
                            q = q.div_ceil(4) * 4;
                            out.push(Val::B(u(&body[q..q + 4]) != 0));
                            q += 4;
                        }
                        's' | 'o' => {
                            q = q.div_ceil(4) * 4;
                            let l = u(&body[q..q + 4]) as usize;
                            out.push(Val::S(String::from_utf8_lossy(&body[q + 4..q + 4 + l]).into_owned()));
                            q += 4 + l + 1;
                        }
                        _ => {
                            out.push(Val::Other);
                            break;
                        }
                    }
                }
                if kind == 3 {
                    let m = out.first().map(|v| if let Val::S(s) = v { s.clone() } else { String::new() }).unwrap_or_default();
                    return Err(format!("{ename}: {m}"));
                }
                return Ok(out);
            }
        }

        pub fn has_owner(&mut self, name: &str) -> bool {
            matches!(
                self.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner", &[Arg::S(name.into())], true).as_deref(),
                Ok([Val::B(true), ..])
            )
        }
    }

    fn unescape(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = vec![];
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
            out.push(b[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    #[cfg(target_os = "linux")]
    fn connect_abstract(name: &str) -> std::io::Result<UnixStream> {
        use std::os::linux::net::SocketAddrExt;
        let a = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())?;
        UnixStream::connect_addr(&a)
    }

    #[cfg(not(target_os = "linux"))]
    fn connect_abstract(_name: &str) -> std::io::Result<UnixStream> {
        Err(std::io::Error::other("apstraktne utičnice nisu podržane"))
    }
}

#[cfg(all(unix, not(target_os = "android")))]
struct Linux {
    app: String,
    reason: String,
    bus: Option<dbus::Conn>,
    tokens: Vec<(String, String, u32)>,
    periodic: bool,
    name: String,
    x11: Option<(libloading::Library, *mut std::ffi::c_void)>,
}

#[cfg(all(unix, not(target_os = "android")))]
unsafe impl Send for Linux {}

#[cfg(all(unix, not(target_os = "android")))]
impl Linux {
    fn bus(&mut self) -> Result<&mut dbus::Conn, String> {
        if self.bus.is_none() {
            self.bus = Some(dbus::Conn::session().map_err(|e| e.to_string())?);
        }
        Ok(self.bus.as_mut().unwrap())
    }

    fn screensaver(&mut self) -> Result<Vec<(String, String, u32)>, String> {
        let (app, reason) = (self.app.clone(), self.reason.clone());
        let bus = self.bus()?;
        if !bus.has_owner("org.freedesktop.ScreenSaver") {
            return Ok(vec![]);
        }
        let mut last = String::new();
        let mut got: Option<(String, u32)> = None;
        for path in ["/org/freedesktop/ScreenSaver", "/ScreenSaver"] {
            match bus.call("org.freedesktop.ScreenSaver", path, "org.freedesktop.ScreenSaver", "Inhibit", &[dbus::Arg::S(app.clone()), dbus::Arg::S(reason.clone())], false) {
                Ok(v) => {
                    if let Some(dbus::Val::U(c)) = v.first() {
                        got = Some((path.to_string(), *c));
                        break;
                    }
                }
                Err(e) => last = e,
            }
        }
        let (path, cookie) = got.ok_or(last)?;
        let mut out = vec![("screensaver".to_string(), path, cookie)];
        // spavanje sistema (KDE PowerDevil, XFCE): zabrana ekrana ga ne pokriva
        if bus.has_owner("org.freedesktop.PowerManagement") {
            if let Ok(v) = bus.call(
                "org.freedesktop.PowerManagement",
                "/org/freedesktop/PowerManagement/Inhibit",
                "org.freedesktop.PowerManagement.Inhibit",
                "Inhibit",
                &[dbus::Arg::S(app), dbus::Arg::S(reason)],
                false,
            ) {
                if let Some(dbus::Val::U(c)) = v.first() {
                    out.push(("powermanagement".into(), String::new(), *c));
                }
            }
        }
        Ok(out)
    }

    fn gnome(&mut self) -> Result<Vec<(String, String, u32)>, String> {
        let (app, reason) = (self.app.clone(), self.reason.clone());
        let bus = self.bus()?;
        if !bus.has_owner("org.gnome.SessionManager") {
            return Ok(vec![]);
        }
        // 4 = spavanje sistema, 8 = sesija "neaktivna" (gašenje/zaključavanje ekrana)
        let v = bus.call(
            "org.gnome.SessionManager",
            "/org/gnome/SessionManager",
            "org.gnome.SessionManager",
            "Inhibit",
            &[dbus::Arg::S(app), dbus::Arg::U(0), dbus::Arg::S(reason), dbus::Arg::U(4 | 8)],
            false,
        )?;
        match v.first() {
            Some(dbus::Val::U(c)) => Ok(vec![("gnome".into(), String::new(), *c)]),
            _ => Err("neispravan odgovor".into()),
        }
    }

    fn portal(&mut self) -> Result<Vec<(String, String, u32)>, String> {
        let reason = self.reason.clone();
        let bus = self.bus()?;
        let v = bus.call(
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Inhibit",
            "Inhibit",
            &[dbus::Arg::S(String::new()), dbus::Arg::U(4 | 8), dbus::Arg::DictSV(vec![("reason".into(), reason)])],
            true,
        )?;
        match v.first() {
            Some(dbus::Val::S(h)) => Ok(vec![("portal".into(), h.clone(), 0)]),
            _ => Err("neispravan odgovor".into()),
        }
    }

    fn x11_open(&mut self) -> bool {
        if self.x11.is_some() {
            return true;
        }
        if std::env::var_os("DISPLAY").is_none() {
            return false;
        }
        unsafe {
            let Ok(lib) = libloading::Library::new("libX11.so.6") else { return false };
            let open: libloading::Symbol<unsafe extern "C" fn(*const i8) -> *mut std::ffi::c_void> = match lib.get(b"XOpenDisplay\0") {
                Ok(f) => f,
                Err(_) => return false,
            };
            let dpy = open(std::ptr::null());
            if dpy.is_null() {
                return false;
            }
            self.x11 = Some((lib, dpy));
        }
        true
    }
}

#[cfg(all(unix, not(target_os = "android")))]
impl Backend for Linux {
    fn acquire(&mut self) -> bool {
        self.tokens.clear();
        self.periodic = false;
        self.name.clear();
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_uppercase();
        let gnome_first = ["GNOME", "UNITY", "BUDGIE", "PANTHEON"].iter().any(|d| desktop.contains(d));
        let order: [u8; 3] = if gnome_first { [1, 0, 2] } else { [0, 1, 2] };
        if self.bus().is_ok() {
            for o in order {
                let r = match o {
                    0 => self.screensaver(),
                    1 => self.gnome(),
                    _ => self.portal(),
                };
                if let Ok(t) = r {
                    if !t.is_empty() {
                        self.name = t.iter().map(|x| x.0.clone()).collect::<Vec<_>>().join("+");
                        self.tokens = t;
                        return true;
                    }
                }
            }
        } else {
            self.bus = None;
        }
        if self.x11_open() {
            self.periodic = true;
            self.name = "x11".into();
            self.tick();
            return true;
        }
        false
    }

    fn release(&mut self) {
        let toks = std::mem::take(&mut self.tokens);
        self.periodic = false;
        self.name.clear();
        let Some(bus) = self.bus.as_mut() else { return };
        for (kind, path, c) in toks {
            let r = match kind.as_str() {
                "screensaver" => bus.call("org.freedesktop.ScreenSaver", &path, "org.freedesktop.ScreenSaver", "UnInhibit", &[dbus::Arg::U(c)], false),
                "powermanagement" => bus.call(
                    "org.freedesktop.PowerManagement",
                    "/org/freedesktop/PowerManagement/Inhibit",
                    "org.freedesktop.PowerManagement.Inhibit",
                    "UnInhibit",
                    &[dbus::Arg::U(c)],
                    false,
                ),
                "gnome" => bus.call("org.gnome.SessionManager", "/org/gnome/SessionManager", "org.gnome.SessionManager", "Uninhibit", &[dbus::Arg::U(c)], false),
                "portal" => bus.call("org.freedesktop.portal.Desktop", &path, "org.freedesktop.portal.Request", "Close", &[], false),
                _ => Ok(vec![]),
            };
            if let Err(e) = r {
                if e.contains("zatvorena") || e.contains("Broken pipe") {
                    // bez veze nema ni zabrane: sistem je ukida čim se veza zatvori
                    self.bus = None;
                    return;
                }
            }
        }
    }

    fn tick(&mut self) {
        if !self.periodic || !self.x11_open() {
            return;
        }
        if let Some((lib, dpy)) = &self.x11 {
            unsafe {
                if let Ok(reset) = lib.get::<unsafe extern "C" fn(*mut std::ffi::c_void) -> i32>(b"XResetScreenSaver\0") {
                    reset(*dpy);
                }
                if let Ok(flush) = lib.get::<unsafe extern "C" fn(*mut std::ffi::c_void) -> i32>(b"XFlush\0") {
                    flush(*dpy);
                }
            }
        }
    }

    fn periodic(&self) -> bool {
        self.periodic
    }

    fn name(&self) -> String {
        self.name.clone()
    }

    fn shutdown(&mut self) {
        self.release();
        self.bus = None;
    }
}

#[cfg(windows)]
struct Windows {
    name: String,
}

#[cfg(windows)]
impl Backend for Windows {
    fn acquire(&mut self) -> bool {
        use windows_sys::Win32::System::Power::*;
        let ok = unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED) } != 0;
        self.name = if ok { "windows".into() } else { String::new() };
        ok
    }
    fn release(&mut self) {
        use windows_sys::Win32::System::Power::*;
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
        self.name.clear();
    }
    fn name(&self) -> String {
        self.name.clone()
    }
}

/// Android: aplikacija postavlja povratni poziv (FLAG_KEEP_SCREEN_ON na prozoru).
type Hook = Box<dyn Fn(bool) + Send + Sync>;
fn android_hook() -> &'static Mutex<Option<Hook>> {
    static H: OnceLock<Mutex<Option<Hook>>> = OnceLock::new();
    H.get_or_init(|| Mutex::new(None))
}

pub fn set_android_hook(f: impl Fn(bool) + Send + Sync + 'static) {
    *android_hook().lock() = Some(Box::new(f));
}

struct Hooked {
    on: bool,
}

impl Backend for Hooked {
    fn acquire(&mut self) -> bool {
        match android_hook().lock().as_ref() {
            Some(h) => {
                h(true);
                self.on = true;
                true
            }
            None => false,
        }
    }
    fn release(&mut self) {
        if let Some(h) = android_hook().lock().as_ref() {
            h(false);
        }
        self.on = false;
    }
    fn name(&self) -> String {
        if self.on {
            "android".into()
        } else {
            String::new()
        }
    }
}

fn make_backend() -> Box<dyn Backend> {
    #[cfg(windows)]
    {
        return Box::new(Windows { name: String::new() });
    }
    #[cfg(all(unix, not(target_os = "android")))]
    {
        return Box::new(Linux { app: "Lumo".into(), reason: crate::i18n::tr("Watching video", "Gledanje videa").into(), bus: None, tokens: vec![], periodic: false, name: String::new(), x11: None });
    }
    #[allow(unreachable_code)]
    Box::new(Hooked { on: false })
}

// ================================================================================================

#[derive(Default)]
struct Shared {
    want: bool,
    stop: bool,
    pending: bool,
    active: String,
    error: String,
}

/// set(true) dok video svira, set(false) kad stane. Sav rad je na posebnoj niti.
pub struct ScreenAwake {
    sh: Arc<(Mutex<Shared>, Condvar)>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Default for ScreenAwake {
    fn default() -> Self {
        Self::new()
    }
}

impl ScreenAwake {
    pub fn new() -> ScreenAwake {
        let sh = Arc::new((Mutex::new(Shared { pending: true, ..Default::default() }), Condvar::new()));
        let s2 = sh.clone();
        let t = std::thread::Builder::new().name("lumo-awake".into()).stack_size(256 * 1024).spawn(move || run(s2)).ok();
        ScreenAwake { sh, thread: Mutex::new(t) }
    }

    pub fn set(&self, on: bool) {
        let (m, cv) = &*self.sh;
        let mut g = m.lock();
        if on != g.want {
            g.want = on;
            g.pending = true;
            cv.notify_all();
        }
    }

    pub fn wanted(&self) -> bool {
        self.sh.0.lock().want
    }

    /// Koji način trenutno drži ekran budnim ("" = nijedan).
    pub fn active(&self) -> String {
        self.sh.0.lock().active.clone()
    }

    pub fn error(&self) -> String {
        self.sh.0.lock().error.clone()
    }

    pub fn close(&self) {
        {
            let (m, cv) = &*self.sh;
            let mut g = m.lock();
            g.stop = true;
            g.want = false;
            g.pending = true;
            cv.notify_all();
        }
        if let Some(t) = self.thread.lock().take() {
            let (tx, rx) = crossbeam_channel::bounded::<()>(1);
            std::thread::spawn(move || {
                let _ = t.join();
                let _ = tx.send(());
            });
            let _ = rx.recv_timeout(Duration::from_secs(3));
        }
    }
}

#[derive(PartialEq, Clone, Copy)]
enum State {
    Off,
    On,
    Failed,
}

fn run(sh: Arc<(Mutex<Shared>, Condvar)>) {
    let mut backend = make_backend();
    let mut state = State::Off;
    let mut failed_at = Instant::now() - Duration::from_secs(3600);
    let (m, cv) = &*sh;
    loop {
        let (want, stop) = {
            let mut g = m.lock();
            loop {
                let want = g.want && !g.stop;
                let settled = (want && state == State::On) || (!want && state == State::Off) || (want && state == State::Failed && failed_at.elapsed().as_secs_f64() < RETRY_S);
                g.pending = !settled;
                if !settled || g.stop {
                    break;
                }
                if state == State::On && backend.periodic() {
                    if cv.wait_for(&mut g, Duration::from_secs_f64(X11_EVERY_S)).timed_out() {
                        break; // vreme za X11 "reset"
                    }
                } else if state == State::Failed {
                    let left = (RETRY_S - failed_at.elapsed().as_secs_f64()).max(0.1);
                    cv.wait_for(&mut g, Duration::from_secs_f64(left));
                } else {
                    cv.wait(&mut g);
                }
            }
            (g.want && !g.stop, g.stop)
        };
        let mut active = None;
        if want && state != State::On {
            if backend.acquire() {
                state = State::On;
                active = Some(backend.name());
            } else {
                state = State::Failed;
                failed_at = Instant::now();
                active = Some(String::new());
            }
        } else if !want && state != State::Off {
            if state == State::On {
                backend.release();
            }
            state = State::Off;
            active = Some(String::new());
        } else if state == State::On && backend.periodic() {
            backend.tick();
        }
        if let Some(a) = active {
            let mut g = m.lock();
            g.active = a;
            if state == State::On {
                g.error.clear();
            }
        }
        if stop {
            backend.shutdown();
            let mut g = m.lock();
            g.pending = false;
            cv.notify_all();
            return;
        }
    }
}
