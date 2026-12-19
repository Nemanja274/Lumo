#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() {
    // Linux (glibc): najviše 2 malloc arene umesto do 8 po jezgru. Program ima mnogo niti (mreža,
    // slike, torrent); sa podrazumevanim podešavanjem memorija se rasparča po arenama
    // (izmereno: ~5–7 % manje RAM-a, bez razlike u brzini). MALLOC_ARENA_MAX i dalje ima prednost.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
        unsafe {
            libc::mallopt(libc::M_ARENA_MAX, 2);
        }
    }
    let args: Vec<String> = std::env::args().collect();
    if let Some(code) = lumo_app::dev_command(&args) {
        std::process::exit(code);
    }
    lumo_app::run();
}
