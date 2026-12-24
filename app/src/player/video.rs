//! Video ispod interfejsa (mpvitem.py): libmpv render API (OpenGL) u Slint-ovom kontekstu.
//!
//! Slint (femtovg) pre crtanja elemenata obriše prozor i pozove BeforeRendering — tu mpv crta
//! sledeći frejm u teksturu (samo kad je stigao novi), a tekstura se kopira u prozor. Zatim Slint
//! crta kontrole, titlove sa addona i dugme "Preskoči uvod" preko videa. Kad interfejs crta bez
//! novog frejma (animacija kontrola), samo se ponovo kopira postojeća slika.
//! OpenGL ES 2 (bez glBlitFramebuffer): mpv crta direktno u prozor.

use super::mpv::{self, mpv_opengl_fbo, mpv_opengl_init_params, mpv_render_context, mpv_render_param, Mpv};
use crate::MainWindow;
use glow::HasContext;
use slint::{ComponentHandle, GraphicsAPI, RenderingState};
use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

static REDRAW_PENDING: AtomicBool = AtomicBool::new(false);
static NEW_FRAME: AtomicBool = AtomicBool::new(true);

thread_local! {
    /// mpv instanca za koju se pravi render kontekst (postavlja plejer)
    static MPV: RefCell<Option<Arc<Mpv>>> = const { RefCell::new(None) };
    /// video se crta (stranica plejera je otvorena)
    static VISIBLE: Cell<bool> = const { Cell::new(false) };
    static GL: RefCell<Option<GlVideo>> = const { RefCell::new(None) };
    static FAILED: Cell<bool> = const { Cell::new(false) };
    /// poziva se kad je render kontekst napravljen / nije moguć (plejer čeka na to pre loadfile)
    static ON_EVENT: RefCell<Option<Box<dyn Fn(VideoEvent)>>> = const { RefCell::new(None) };
    /// video traka pre gašenja konteksta (Android: aplikacija u pozadini) — vraća se posle
    static SAVED_VID: RefCell<Option<String>> = const { RefCell::new(None) };
    /// OpenGL za čuvanje/vraćanje stanja oko mpv-a (Skia na Androidu)
    static GUARD_GL: RefCell<Option<glow::Context>> = const { RefCell::new(None) };
    /// Render konteksti koji čekaju aktivni OpenGL kontekst da bi se bezbedno oslobodili pre mpv-a
    static CLOSING_GL: RefCell<Vec<GlVideo>> = const { RefCell::new(Vec::new()) };
}

pub enum VideoEvent {
    Ready,
    SoftwareGl,
    Error(String),
}

struct GlVideo {
    gl: glow::Context,
    rctx: *mut mpv_render_context,
    mpv: Arc<Mpv>,
    tex: Option<glow::Texture>,
    fbo: Option<glow::Framebuffer>,
    w: i32,
    h: i32,
    have_frame: bool,
    rendered: bool,
    blit: bool,
    es3: bool,
}

/// mpv za koji se pravi video izlaz (None = plejer ugašen).
pub fn set_mpv(m: Option<Arc<Mpv>>) {
    MPV.with(|x| *x.borrow_mut() = m);
    request_redraw();
}

/// Bezbedno odvaja i gasi mpv instancu: ako postoji OpenGL render kontekst, prvo se on oslobađa
/// u sledećem GL koraku pa se tek onda budi i gasi mpv; inače se mpv gasi odmah.
pub fn release_mpv(m: Arc<Mpv>) {
    MPV.with(|x| {
        let mut cur = x.borrow_mut();
        if cur.as_ref().is_some_and(|c| Arc::ptr_eq(c, &m)) {
            *cur = None;
        }
    });
    SAVED_VID.with(|s| *s.borrow_mut() = None);
    FAILED.with(|f| f.set(false));
    let queued = GL.with(|g| {
        let matches = g.borrow().as_ref().is_some_and(|v| Arc::ptr_eq(&v.mpv, &m));
        if matches {
            if let Some(v) = g.borrow_mut().take() {
                CLOSING_GL.with(|c| c.borrow_mut().push(v));
                return true;
            }
        }
        false
    });
    if queued {
        request_redraw();
    } else {
        m.shutdown();
    }
}

fn drain_closing() {
    let list: Vec<GlVideo> = CLOSING_GL.with(|c| std::mem::take(&mut *c.borrow_mut()));
    #[cfg(target_os = "android")]
    let had = !list.is_empty();
    for mut v in list {
        unsafe { v.free() };
        v.mpv.shutdown();
    }
    #[cfg(target_os = "android")]
    if had {
        crate::android::purge_allocator();
        let _ = std::thread::Builder::new().name("lumo-purge".into()).stack_size(128 * 1024).spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(500));
            crate::android::purge_allocator();
        });
    }
}

pub fn set_visible(v: bool) {
    VISIBLE.with(|x| x.set(v));
    NEW_FRAME.store(true, Ordering::SeqCst);
    request_redraw();
}

pub fn set_on_event(f: impl Fn(VideoEvent) + 'static) {
    ON_EVENT.with(|x| *x.borrow_mut() = Some(Box::new(f)));
}

fn emit(e: VideoEvent) {
    ON_EVENT.with(|x| {
        if let Some(f) = x.borrow().as_ref() {
            f(e);
        }
    });
}

/// Render kontekst postoji (mpv može da otvori video izlaz).
pub fn has_context() -> bool {
    GL.with(|g| g.borrow().is_some())
}

pub fn failed() -> bool {
    FAILED.with(|f| f.get())
}

/// Zahtev za novo iscrtavanje prozora (iz bilo koje niti).
pub fn request_redraw() {
    if REDRAW_PENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = slint::invoke_from_event_loop(|| {
        REDRAW_PENDING.store(false, Ordering::SeqCst);
        if let Some(a) = crate::app::try_app() {
            if let Some(ui) = a.ui.upgrade() {
                ui.window().request_redraw();
            }
        }
    });
}

unsafe extern "C" fn on_update(_ctx: *mut c_void) {
    NEW_FRAME.store(true, Ordering::SeqCst);
    request_redraw();
}

type ProcFn<'a> = &'a dyn Fn(&CStr) -> *const c_void;

unsafe extern "C" fn get_proc(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    let f = &*(ctx as *const ProcFn);
    f(CStr::from_ptr(name)) as *mut c_void
}

/// Oznaka "pravljenje konteksta sa hardverskim dekodiranjem je u toku" (ako se aplikacija sruši
/// pri tome, sledeći put se ne koristi display za VA-API).
fn interop_marker() -> std::path::PathBuf {
    lumo_core::paths::config_dir().join("video-interop.pending")
}

/// Posle promene hardverskog dekodiranja u podešavanjima: ponovo se pokušava bez kopiranja.
pub fn reset_interop_marker() {
    let _ = std::fs::remove_file(interop_marker());
}

/// X11/Wayland display za hardversko dekodiranje bez kopiranja (samo "auto-safe", ne Windows).
#[cfg(all(unix, not(target_os = "android")))]
fn native_display(ui: &MainWindow) -> Option<(c_int, *mut c_void)> {
    use slint::winit_030::winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
    use slint::winit_030::WinitWindowAccessor;
    let a = crate::app::try_app()?;
    if a.core.prefs.hwdec() != "auto-safe" || interop_marker().exists() {
        return None;
    }
    ui.window()
        .with_winit_window(|w| {
            let h = w.display_handle().ok()?;
            match h.as_raw() {
                RawDisplayHandle::Xlib(d) => d.display.map(|p| (6 as c_int, p.as_ptr())),
                RawDisplayHandle::Wayland(d) => Some((7 as c_int, d.display.as_ptr())),
                _ => None,
            }
        })
        .flatten()
}

#[cfg(not(all(unix, not(target_os = "android"))))]
fn native_display(_ui: &MainWindow) -> Option<(c_int, *mut c_void)> {
    None
}

fn is_software(gl: &glow::Context) -> bool {
    let r = unsafe { gl.get_parameter_string(glow::RENDERER) }.to_lowercase();
    ["llvmpipe", "softpipe", "software", "swrast", "basic render", "gdi generic"].iter().any(|x| r.contains(x))
}

fn init(ui: &MainWindow, get_proc_address: &dyn Fn(&CStr) -> *const c_void) {
    if FAILED.with(|f| f.get()) || GL.with(|g| g.borrow().is_some()) {
        return;
    }
    let Some(m) = MPV.with(|x| x.borrow().clone()) else { return };
    let gl = unsafe { glow::Context::from_loader_function_cstr(|s| get_proc_address(s)) };
    if is_software(&gl) {
        // softverski OpenGL (virtuelna mašina, bez drajvera): mpv-ov napredni put ume da da crnu sliku
        let _ = m.set_str("gpu-dumb-mode", "yes");
        emit(VideoEvent::SoftwareGl);
    }
    let v = gl.version();
    // Na 32-bitnom Androidu (projektori / Mali GPU sa malo VRAM/RAM-a) mpv crta direktno u prozor:
    // bez dodatne FBO teksture pune rezolucije (8–33 MB) i bez glBlitFramebuffer problema.
    let es3 = v.major >= 3;
    let blit = if cfg!(all(target_os = "android", target_pointer_width = "32")) {
        false
    } else {
        es3
    };
    let api_type = CString::new("opengl").unwrap();
    let f: ProcFn = get_proc_address;
    let mut init = mpv_opengl_init_params { get_proc_address: Some(get_proc), get_proc_address_ctx: &f as *const ProcFn as *mut c_void };
    let native = native_display(ui);
    let mut params = vec![
        mpv_render_param { type_: mpv::RP_API_TYPE, data: api_type.as_ptr() as *mut c_void },
        mpv_render_param { type_: mpv::RP_OPENGL_INIT_PARAMS, data: &mut init as *mut _ as *mut c_void },
    ];
    if let Some((t, d)) = native {
        params.push(mpv_render_param { type_: t, data: d });
        let _ = std::fs::write(interop_marker(), "1");
    }
    params.push(mpv_render_param { type_: mpv::RP_INVALID, data: std::ptr::null_mut() });
    let api = m.api();
    let mut rctx: *mut mpv_render_context = std::ptr::null_mut();
    let r = unsafe { (api.mpv_render_context_create)(&mut rctx, m.h, params.as_mut_ptr()) };
    if native.is_some() {
        let _ = std::fs::remove_file(interop_marker());
    }
    if r < 0 || rctx.is_null() {
        FAILED.with(|x| x.set(true));
        emit(VideoEvent::Error(format!("{}: {}", lumo_core::i18n::tr("OpenGL for video is unavailable", "OpenGL za video nije dostupan"), mpv::err_str(r))));
        return;
    }
    unsafe { (api.mpv_render_context_set_update_callback)(rctx, Some(on_update), std::ptr::null_mut()) };
    // kontekst je bio ugašen dok je video išao (mpv tada isključi video): traka se vraća
    if let Some(v) = SAVED_VID.with(|x| x.borrow_mut().take()) {
        let _ = m.set_str("vid", &v);
    }
    GL.with(|g| {
        *g.borrow_mut() = Some(GlVideo { gl, rctx, mpv: m, tex: None, fbo: None, w: 0, h: 0, have_frame: false, rendered: false, blit, es3 })
    });
    emit(VideoEvent::Ready);
}

impl GlVideo {
    /// Tekstura veličine prozora + FBO; true = nova.
    unsafe fn ensure_target(&mut self, w: i32, h: i32) -> bool {
        if self.tex.is_some() && self.w == w && self.h == h {
            return false;
        }
        let gl = &self.gl;
        if let Some(f) = self.fbo.take() {
            gl.delete_framebuffer(f);
        }
        if let Some(t) = self.tex.take() {
            gl.delete_texture(t);
        }
        let Ok(tex) = gl.create_texture() else { return false };
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w, h, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        gl.bind_texture(glow::TEXTURE_2D, None);
        let Ok(fbo) = gl.create_framebuffer() else {
            gl.delete_texture(tex);
            self.blit = false;
            return false;
        };
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        if status != glow::FRAMEBUFFER_COMPLETE {
            log::warn!("video: FBO nije kompletan (0x{status:x}), prelazak na direktan prikaz");
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(fbo);
            gl.delete_texture(tex);
            self.blit = false;
            return false;
        }
        self.tex = Some(tex);
        self.fbo = Some(fbo);
        self.w = w;
        self.h = h;
        self.have_frame = false;
        true
    }

    unsafe fn render_mpv(&mut self, fbo: i32, w: i32, h: i32, flip: bool) {
        let api = self.mpv.api();
        let internal_format = if fbo != 0 { glow::RGBA8 as c_int } else { 0 };
        let mut f = mpv_opengl_fbo { fbo, w, h, internal_format };
        let mut flip_y: c_int = flip as c_int;
        let mut block: c_int = 0;
        let mut params = [
            mpv_render_param { type_: mpv::RP_OPENGL_FBO, data: &mut f as *mut _ as *mut c_void },
            mpv_render_param { type_: mpv::RP_FLIP_Y, data: &mut flip_y as *mut _ as *mut c_void },
            mpv_render_param { type_: mpv::RP_BLOCK_FOR_TARGET_TIME, data: &mut block as *mut _ as *mut c_void },
            mpv_render_param { type_: mpv::RP_INVALID, data: std::ptr::null_mut() },
        ];
        (api.mpv_render_context_render)(self.rctx, params.as_mut_ptr());
        self.rendered = true;
    }

    /// Frejm u prozor (pre Slint elemenata).
    unsafe fn draw(&mut self, w: i32, h: i32) {
        let api = self.mpv.api();
        let target = self.gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING);
        let target_fb = std::num::NonZeroU32::new(target as u32).map(glow::NativeFramebuffer);
        // Čisto stanje OpenGL-a pre libmpv/libplacebo (gpu-next) poziva:
        // femtovg ume da ostavi GL_BLEND uključen i TEXTURE1 aktivnu.
        let gl = &self.gl;
        gl.disable(glow::BLEND);
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::STENCIL_TEST);
        gl.disable(glow::DEPTH_TEST);
        gl.disable(glow::CULL_FACE);
        gl.color_mask(true, true, true, true);
        gl.active_texture(glow::TEXTURE0);
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
        if self.es3 {
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            gl.pixel_store_i32(glow::UNPACK_SKIP_ROWS, 0);
            gl.pixel_store_i32(glow::UNPACK_SKIP_PIXELS, 0);
        }
        // Očisti eventualne zaostale GL greške domaćina da ne obore libplacebo shader check
        while gl.get_error() != glow::NO_ERROR {}
        // red poruka mpv-a (promena formata/veličine) se obrađuje sa ove niti
        let new = NEW_FRAME.swap(false, Ordering::SeqCst);
        let flags = if new { (api.mpv_render_context_update)(self.rctx) } else { 0 };
        if self.blit {
            let resized = self.ensure_target(w, h);
            if self.blit {
                if (flags & mpv::UPDATE_FRAME) != 0 || resized || !self.have_frame {
                    let id = self.fbo.map(|f| f.0.get() as i32).unwrap_or(0);
                    self.render_mpv(id, w, h, false);
                    self.have_frame = true;
                }
                let gl = &self.gl;
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, self.fbo);
                gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, target_fb);
                gl.disable(glow::SCISSOR_TEST);
                // mpv u teksturi: prvi red = vrh slike; prozor: prvi red = dno -> okretanje.
                // NEAREST je bit-tačan za 1:1 kopiranje i izbegava GL_LINEAR greške na GLES 3 drajverima.
                gl.blit_framebuffer(0, 0, w, h, 0, h, w, 0, glow::COLOR_BUFFER_BIT, glow::NEAREST);
            } else {
                self.render_mpv(target, w, h, true);
                self.have_frame = true;
            }
        } else {
            // Direktan prikaz u prozor (OpenGL ES 2 / 32-bit Android / FBO fallback)
            self.render_mpv(target, w, h, true);
            self.have_frame = true;
        }
        // stanje za Slint (femtovg sam postavlja program, VAO, blend, teksture)
        let gl = &self.gl;
        gl.bind_framebuffer(glow::FRAMEBUFFER, target_fb);
        gl.viewport(0, 0, w, h);
        gl.disable(glow::SCISSOR_TEST);
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, None);
        gl.use_program(None);
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
        gl.color_mask(true, true, true, true);
    }

    unsafe fn free_target(&mut self) {
        if let Some(f) = self.fbo.take() {
            self.gl.delete_framebuffer(f);
        }
        if let Some(t) = self.tex.take() {
            self.gl.delete_texture(t);
        }
        self.w = 0;
        self.h = 0;
        self.have_frame = false;
    }

    unsafe fn free(&mut self) {
        if !self.rctx.is_null() {
            let api = self.mpv.api();
            (api.mpv_render_context_set_update_callback)(self.rctx, None, std::ptr::null_mut());
            (api.mpv_render_context_free)(self.rctx);
            self.rctx = std::ptr::null_mut();
        }
        self.free_target();
    }
}

/// Stanje OpenGL-a koje Skia (Android) pamti kod sebe: mpv i kopiranje frejma ga menjaju, pa se
/// posle vraća tačno kako je bilo (inače Skia crta sa pogrešnim programom/teksturama).
struct SavedGl {
    es3: bool,
    samplers_ok: bool,
    oes: bool,
    tex_units: usize,
    draw_fb: i32,
    read_fb: i32,
    renderbuffer: i32,
    viewport: [i32; 4],
    scissor: [i32; 4],
    scissor_on: bool,
    blend_on: bool,
    blend: [i32; 6],
    blend_color: [f32; 4],
    color_mask: [bool; 4],
    depth_on: bool,
    depth_mask: bool,
    stencil_on: bool,
    cull_on: bool,
    front_face: i32,
    dither_on: bool,
    program: i32,
    vao: i32,
    array_buf: i32,
    element_buf: i32,
    unpack_buf: i32,
    pack_buf: i32,
    active_tex: i32,
    tex2d: [i32; 16],
    tex_oes: [i32; 16],
    samplers: [i32; 16],
    unpack_align: i32,
    unpack_row: i32,
    unpack_skip_rows: i32,
    unpack_skip_pixels: i32,
    pack_align: i32,
    pack_row: i32,
}

impl SavedGl {
    const TEXTURE_BINDING_EXTERNAL_OES: u32 = 0x8D67;
    const TEXTURE_EXTERNAL_OES: u32 = 0x8D65;

    unsafe fn capture(gl: &glow::Context) -> SavedGl {
        let v = gl.version();
        let es3 = v.major >= 3;
        let samplers_ok = if v.is_embedded { v.major >= 3 } else { v.major > 3 || (v.major == 3 && v.minor >= 3) };
        let oes = v.is_embedded && gl.supported_extensions().contains("GL_OES_EGL_image_external");
        let i = |p: u32| gl.get_parameter_i32(p);
        let tex_units = i(glow::MAX_COMBINED_TEXTURE_IMAGE_UNITS).clamp(1, 16) as usize;
        let mut viewport = [0; 4];
        gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
        let mut scissor = [0; 4];
        gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut scissor);
        let mut blend_color = [0f32; 4];
        gl.get_parameter_f32_slice(glow::BLEND_COLOR, &mut blend_color);
        let active_tex = i(glow::ACTIVE_TEXTURE);
        let (mut tex2d, mut tex_oes, mut samplers) = ([0; 16], [0; 16], [0; 16]);
        for u in 0..tex_units {
            gl.active_texture(glow::TEXTURE0 + u as u32);
            tex2d[u] = i(glow::TEXTURE_BINDING_2D);
            if oes {
                tex_oes[u] = i(Self::TEXTURE_BINDING_EXTERNAL_OES);
            }
            if samplers_ok {
                samplers[u] = i(glow::SAMPLER_BINDING);
            }
        }
        gl.active_texture(active_tex as u32);
        SavedGl {
            es3,
            samplers_ok,
            oes,
            tex_units,
            draw_fb: i(glow::DRAW_FRAMEBUFFER_BINDING),
            read_fb: if es3 { i(glow::READ_FRAMEBUFFER_BINDING) } else { 0 },
            renderbuffer: i(glow::RENDERBUFFER_BINDING),
            viewport,
            scissor,
            scissor_on: gl.is_enabled(glow::SCISSOR_TEST),
            blend_on: gl.is_enabled(glow::BLEND),
            blend: [
                i(glow::BLEND_SRC_RGB),
                i(glow::BLEND_DST_RGB),
                i(glow::BLEND_SRC_ALPHA),
                i(glow::BLEND_DST_ALPHA),
                i(glow::BLEND_EQUATION_RGB),
                i(glow::BLEND_EQUATION_ALPHA),
            ],
            blend_color,
            color_mask: gl.get_parameter_bool_array::<4>(glow::COLOR_WRITEMASK),
            depth_on: gl.is_enabled(glow::DEPTH_TEST),
            depth_mask: gl.get_parameter_bool(glow::DEPTH_WRITEMASK),
            stencil_on: gl.is_enabled(glow::STENCIL_TEST),
            cull_on: gl.is_enabled(glow::CULL_FACE),
            front_face: i(glow::FRONT_FACE),
            dither_on: gl.is_enabled(glow::DITHER),
            program: i(glow::CURRENT_PROGRAM),
            vao: if es3 { i(glow::VERTEX_ARRAY_BINDING) } else { 0 },
            array_buf: i(glow::ARRAY_BUFFER_BINDING),
            element_buf: i(glow::ELEMENT_ARRAY_BUFFER_BINDING),
            unpack_buf: if es3 { i(glow::PIXEL_UNPACK_BUFFER_BINDING) } else { 0 },
            pack_buf: if es3 { i(glow::PIXEL_PACK_BUFFER_BINDING) } else { 0 },
            active_tex,
            tex2d,
            tex_oes,
            samplers,
            unpack_align: i(glow::UNPACK_ALIGNMENT),
            unpack_row: if es3 { i(glow::UNPACK_ROW_LENGTH) } else { 0 },
            unpack_skip_rows: if es3 { i(glow::UNPACK_SKIP_ROWS) } else { 0 },
            unpack_skip_pixels: if es3 { i(glow::UNPACK_SKIP_PIXELS) } else { 0 },
            pack_align: i(glow::PACK_ALIGNMENT),
            pack_row: if es3 { i(glow::PACK_ROW_LENGTH) } else { 0 },
        }
    }

    unsafe fn restore(&self, gl: &glow::Context) {
        fn nz(v: i32) -> Option<std::num::NonZeroU32> {
            std::num::NonZeroU32::new(v as u32)
        }
        let set = |cap: u32, on: bool| if on { gl.enable(cap) } else { gl.disable(cap) };
        if self.es3 {
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, nz(self.draw_fb).map(glow::NativeFramebuffer));
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, nz(self.read_fb).map(glow::NativeFramebuffer));
        } else {
            gl.bind_framebuffer(glow::FRAMEBUFFER, nz(self.draw_fb).map(glow::NativeFramebuffer));
        }
        gl.bind_renderbuffer(glow::RENDERBUFFER, nz(self.renderbuffer).map(glow::NativeRenderbuffer));
        let [x, y, w, h] = self.viewport;
        gl.viewport(x, y, w, h);
        let [x, y, w, h] = self.scissor;
        gl.scissor(x, y, w, h);
        set(glow::SCISSOR_TEST, self.scissor_on);
        set(glow::BLEND, self.blend_on);
        let b = self.blend;
        gl.blend_func_separate(b[0] as u32, b[1] as u32, b[2] as u32, b[3] as u32);
        gl.blend_equation_separate(b[4] as u32, b[5] as u32);
        let c = self.blend_color;
        gl.blend_color(c[0], c[1], c[2], c[3]);
        let m = self.color_mask;
        gl.color_mask(m[0], m[1], m[2], m[3]);
        set(glow::DEPTH_TEST, self.depth_on);
        gl.depth_mask(self.depth_mask);
        set(glow::STENCIL_TEST, self.stencil_on);
        set(glow::CULL_FACE, self.cull_on);
        if self.front_face != 0 {
            gl.front_face(self.front_face as u32);
        }
        set(glow::DITHER, self.dither_on);
        gl.use_program(nz(self.program).map(glow::NativeProgram));
        if self.es3 {
            gl.bind_vertex_array(nz(self.vao).map(glow::NativeVertexArray));
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, nz(self.unpack_buf).map(glow::NativeBuffer));
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, nz(self.pack_buf).map(glow::NativeBuffer));
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, self.unpack_row);
            gl.pixel_store_i32(glow::UNPACK_SKIP_ROWS, self.unpack_skip_rows);
            gl.pixel_store_i32(glow::UNPACK_SKIP_PIXELS, self.unpack_skip_pixels);
            gl.pixel_store_i32(glow::PACK_ROW_LENGTH, self.pack_row);
        }
        gl.bind_buffer(glow::ARRAY_BUFFER, nz(self.array_buf).map(glow::NativeBuffer));
        gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, nz(self.element_buf).map(glow::NativeBuffer));
        for u in 0..self.tex_units {
            gl.active_texture(glow::TEXTURE0 + u as u32);
            gl.bind_texture(glow::TEXTURE_2D, nz(self.tex2d[u]).map(glow::NativeTexture));
            if self.oes {
                gl.bind_texture(Self::TEXTURE_EXTERNAL_OES, nz(self.tex_oes[u]).map(glow::NativeTexture));
            }
            if self.samplers_ok {
                gl.bind_sampler(u as u32, nz(self.samplers[u]).map(glow::NativeSampler));
            }
        }
        gl.active_texture(self.active_tex as u32);
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, self.unpack_align);
        gl.pixel_store_i32(glow::PACK_ALIGNMENT, self.pack_align);
        // Očisti eventualne GL greške iz mpv-a da ne poremete Skia/femtovg
        while gl.get_error() != glow::NO_ERROR {}
    }
}

/// Oslobađa render kontekst (pre gašenja mpv-a). Mora sa UI niti dok je GL kontekst aktivan —
/// zato se radi u sledećem iscrtavanju (RenderingTeardown ili zahtev za gašenje).
static FREE_REQUESTED: AtomicBool = AtomicBool::new(false);

pub fn request_free() {
    FREE_REQUESTED.store(true, Ordering::SeqCst);
    request_redraw();
}

/// Čuvanje stanja OpenGL-a: Android (Skia) i Windows/Linux (femtovg vs libplacebo gpu-next
/// koji koristi samplere i PBO bafere). Izvršava se samo kada mpv zaista radi sa OpenGL-om.
fn guard_enabled() -> bool {
    true
}

/// Vraća sačuvano stanje OpenGL-a na kraju obrade (i kad se iz nje izađe ranije).
struct RestoreOnDrop(Option<SavedGl>);

impl Drop for RestoreOnDrop {
    fn drop(&mut self) {
        if let Some(s) = self.0.take() {
            GUARD_GL.with(|g| {
                if let Some(gl) = g.borrow().as_ref() {
                    unsafe { s.restore(gl) };
                }
            });
        }
    }
}

pub fn install(ui: &MainWindow) {
    let w = ui.as_weak();
    let r = ui.window().set_rendering_notifier(move |state, api| {
        let Some(ui) = w.upgrade() else { return };
        match state {
            RenderingState::BeforeRendering => {
                let GraphicsAPI::NativeOpenGL { get_proc_address } = api else { return };
                let visible = VISIBLE.with(|v| v.get());
                let need_work = visible
                    || CLOSING_GL.with(|c| !c.borrow().is_empty())
                    || FREE_REQUESTED.load(Ordering::SeqCst)
                    || (!FAILED.with(|f| f.get()) && GL.with(|g| g.borrow().is_none()) && MPV.with(|m| m.borrow().is_some()))
                    || GL.with(|g| g.borrow().as_ref().is_some_and(|v| v.tex.is_some() || v.fbo.is_some()));
                if !need_work {
                    return;
                }
                // Stanje OpenGL-a domaćina (Skia/femtovg) se čuva pre mpv-a i vraća posle
                let _restore = RestoreOnDrop(guard_enabled().then(|| {
                    GUARD_GL.with(|g| {
                        let mut g = g.borrow_mut();
                        let gl = g.get_or_insert_with(|| unsafe { glow::Context::from_loader_function_cstr(|s| get_proc_address(s)) });
                        unsafe { SavedGl::capture(gl) }
                    })
                }));
                drain_closing();
                if FREE_REQUESTED.swap(false, Ordering::SeqCst) {
                    GL.with(|g| {
                        if let Some(mut v) = g.borrow_mut().take() {
                            unsafe { v.free() };
                        }
                    });
                    FAILED.with(|f| f.set(false));
                }
                // Render kontekst se pravi čim postoji mpv (i pre nego što se otvori plejer):
                // mpv ne može da otvori video izlaz dok kontekst ne postoji.
                init(&ui, get_proc_address);
                if !visible {
                    // Dok plejer nije vidljiv, tekstura veličine celog ekrana (8–33 MB) se ne drži u VRAM/RAM-u.
                    GL.with(|g| {
                        if let Some(v) = g.borrow_mut().as_mut() {
                            unsafe { v.free_target() };
                        }
                    });
                    return;
                }
                let size = ui.window().size();
                let (pw, ph) = (size.width.max(16) as i32, size.height.max(16) as i32);
                GL.with(|g| {
                    if let Some(v) = g.borrow_mut().as_mut() {
                        unsafe { v.draw(pw, ph) };
                    }
                });
            }
            RenderingState::AfterRendering => {
                GL.with(|g| {
                    if let Some(v) = g.borrow_mut().as_mut() {
                        if v.rendered {
                            v.rendered = false;
                            unsafe { (v.mpv.api().mpv_render_context_report_swap)(v.rctx) };
                        }
                    }
                });
            }
            RenderingState::RenderingTeardown => {
                drain_closing();
                GL.with(|g| {
                    if let Some(mut v) = g.borrow_mut().take() {
                        // Android: prozor nestaje (aplikacija u pozadini) dok je video učitan —
                        // mpv tada isključi video; traka se vraća kad se kontekst ponovo napravi
                        if let Some(vid) = v.mpv.get_str("vid").filter(|x| !x.is_empty() && x != "no") {
                            SAVED_VID.with(|s| *s.borrow_mut() = Some(vid));
                        }
                        unsafe { v.free() };
                    }
                });
                GUARD_GL.with(|g| *g.borrow_mut() = None);
            }
            _ => {}
        }
    });
    if let Err(e) = r {
        log::warn!("video: rendering notifier nije dostupan: {e:?}");
        FAILED.with(|f| f.set(true));
    }
}
