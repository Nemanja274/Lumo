//! Lumo aplikacija: Slint interfejs, plejer (libmpv), veza sa jezgrom (lumo-core).

#[cfg(target_os = "android")]
pub mod android;
pub mod app;
pub mod devtest;
pub mod platform;
pub mod player;
pub mod ui;

slint::include_modules!();

/// Android: ulaz iz NativeActivity (android-activity), posle toga isto kao na računaru.
#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(app: slint::android::AndroidApp) {
    android::main(app);
}

/// Pokretanje (Windows, Linux; Android posle android::main).
pub fn run() {
    // LUMO_DEBUG=1: dnevnik torrent engine-a (librqbit) u lumo.log u kešu (Windows: GUI program nema
    // konzolu); nivo menja LUMO_LOG (npr. "librqbit=debug")
    #[cfg(not(target_os = "android"))]
    if std::env::var_os("LUMO_DEBUG").is_some() {
        let filter = tracing_subscriber::EnvFilter::try_from_env("LUMO_LOG")
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("librqbit=info,librqbit_dht=warn,librqbit_tracker_comms=info"));
        let log = lumo_core::paths::cache_dir().join("lumo.log");
        let _ = std::fs::create_dir_all(lumo_core::paths::cache_dir());
        match std::fs::File::create(&log) {
            Ok(f) => {
                eprintln!("Lumo: dnevnik u {}", log.display());
                let _ = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::sync::Mutex::new(f)).with_ansi(false).try_init();
            }
            Err(_) => {
                let _ = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).with_ansi(false).try_init();
            }
        }
    }
    let core = app::Core::open();
    // Windows: nativni Desktop OpenGL (umesto WGL OpenGL ES 3.2 koji kod AMD drajvera
    // pravi GL_INVALID_ENUM u libmpv/libplacebo gpu-next rendereru i daje roze sliku)
    #[cfg(windows)]
    {
        let _ = slint::BackendSelector::new().require_opengl().select();
    }
    // Linux: ime prozora "lumo" (Wayland app_id / X11 WM_CLASS) -> ikona iz lumo.desktop u traci
    #[cfg(all(unix, not(target_os = "android"), not(target_os = "macos")))]
    {
        use slint::winit_030::winit::platform::{wayland::WindowAttributesExtWayland, x11::WindowAttributesExtX11};
        let _ = slint::BackendSelector::new()
            .with_winit_window_attributes_hook(|a| {
                let a = WindowAttributesExtWayland::with_name(a, "lumo", "lumo");
                WindowAttributesExtX11::with_name(a, "lumo", "lumo")
            })
            .select();
    }
    let ui = MainWindow::new().expect("prozor");
    let _app = app::start(&ui, core.clone());
    devtest::start(&ui);
    ui.run().expect("petlja događaja");
    if let Some(a) = app::try_app() {
        if let Ok(mut p) = a.player.try_borrow_mut() {
            p.shutdown();
        }
    }
    core.stremio.flush(4.0);
    core.downloads.shutdown();
    lumo_core::torrent::engine().shutdown();
    core.library.flush(3.0);
    core.watchlist.flush(3.0);
}

/// Razvojne provere bez prozora (npr. `lumo --test-analysis fajl`).
pub fn dev_command(args: &[String]) -> Option<i32> {
    match args.get(1).map(|s| s.as_str()) {
        Some("--test-analysis") => {
            let file = args.get(2)?.clone();
            let tap = std::sync::Arc::new(player::analysis::SpeechTap::default());
            tap.enabled.store(true, std::sync::atomic::Ordering::SeqCst);
            let start: i64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
            let a = player::analysis::AudioAnalyzer::start(
                file,
                vec![],
                "Lumo/test".into(),
                Box::new(|| 0),
                tap.clone(),
                None,
                start,
                Box::new(|_| true),
                None,
            );
            let t0 = std::time::Instant::now();
            while t0.elapsed().as_secs() < 20 && a.alive() {
                std::thread::sleep(std::time::Duration::from_millis(500));
                if a.position_ms() > start + 60_000 {
                    break;
                }
            }
            println!(
                "position_ms={} filled={} last_media_ms={} err={:?} failed={}",
                a.position_ms(),
                tap.timeline.filled(),
                tap.last_media_ms.load(std::sync::atomic::Ordering::SeqCst),
                a.error(),
                a.failed()
            );
            let f0 = start / 20;
            let v = tap.timeline.copy(f0, f0 + 3000);
            let s: Vec<String> = v.iter().step_by(25).take(40).map(|x| if x.is_nan() { "·".into() } else { format!("{:.0}", x) }).collect();
            println!("{}", s.join(" "));
            a.stop();
            Some(0)
        }
        _ => None,
    }
}
