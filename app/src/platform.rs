//! Razlike između platformi (Android preko JNI-ja, računar).

use std::path::{Path, PathBuf};

/// Plejer otvoren/zatvoren: na telefonu se ekran okreće položeno (kao PlayerActivity), na
/// Androidu se sakrivaju sistemske trake.
pub fn player_mode(on: bool) {
    #[cfg(target_os = "android")]
    crate::android::player_mode(on);
    #[cfg(not(target_os = "android"))]
    let _ = on;
}

/// Android: sistemski DSP ekvilajzer/kompresor (DynamicsProcessing / LoudnessEnhancer) dok je plejer aktivan.
pub fn audio_equalizer(on: bool) {
    #[cfg(target_os = "android")]
    crate::android::audio_equalizer(on);
    #[cfg(not(target_os = "android"))]
    let _ = on;
}

/// Android: servis koji drži proces živim dok eksterni plejer pušta torrent sa lokalnog servera.
pub fn torrent_service(on: bool) {
    #[cfg(target_os = "android")]
    crate::android::torrent_service(on);
    #[cfg(not(target_os = "android"))]
    let _ = on;
}

/// Android: traži od Bionic alokatora da odmah vrati oslobođene memorijske stranice sistemu.
pub fn purge_allocator() {
    #[cfg(target_os = "android")]
    crate::android::purge_allocator();
}

/// Otvara folder u menadžeru fajlova; `select` = fajl koji treba označiti (Windows Explorer).
pub fn open_folder(dir: &Path, select: Option<&Path>) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut c = std::process::Command::new("explorer");
        match select {
            Some(f) if f.exists() => {
                c.raw_arg(format!("/select,\"{}\"", f.display()));
            }
            _ => {
                c.arg(dir);
            }
        }
        return c.spawn().is_ok();
    }
    #[cfg(target_os = "android")]
    {
        let _ = (dir, select);
        return false;
    }
    #[cfg(all(unix, not(target_os = "android")))]
    {
        let _ = select;
        crate::ui::playback::open_url(&dir.to_string_lossy())
    }
}

/// Sistemski dijalog za izbor foldera, u posebnoj niti (prozor ne staje). `done` stiže na UI nit:
/// Ok(Some(folder)), Ok(None) = otkazano, Err(()) = nema dijaloga na ovom sistemu (ručni unos).
pub fn pick_folder(title: &str, start: &Path, done: impl FnOnce(Result<Option<PathBuf>, ()>) + Send + 'static) {
    let title = title.to_string();
    let start = start.to_path_buf();
    let _ = std::thread::Builder::new().name("lumo-folder".into()).spawn(move || {
        let r = pick_folder_blocking(&title, &start);
        let _ = slint::invoke_from_event_loop(move || done(r));
    });
}

#[cfg(windows)]
fn pick_folder_blocking(title: &str, start: &Path) -> Result<Option<PathBuf>, ()> {
    let mut d = rfd::FileDialog::new().set_title(title);
    if start.is_dir() {
        d = d.set_directory(start);
    }
    Ok(d.pick_folder())
}

#[cfg(target_os = "android")]
fn pick_folder_blocking(_title: &str, _start: &Path) -> Result<Option<PathBuf>, ()> {
    Err(())
}

/// Linux: dijalog radnog okruženja (KDE: kdialog, GNOME i ostali: zenity), bez dodatnih biblioteka.
#[cfg(all(unix, not(target_os = "android")))]
fn pick_folder_blocking(title: &str, start: &Path) -> Result<Option<PathBuf>, ()> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_uppercase();
    let tools: [&str; 4] = if desktop.contains("KDE") || desktop.contains("LXQT") {
        ["kdialog", "zenity", "qarma", "yad"]
    } else {
        ["zenity", "qarma", "kdialog", "yad"]
    };
    let start_s = start.to_string_lossy().to_string();
    for tool in tools {
        let mut c = std::process::Command::new(tool);
        match tool {
            "kdialog" => {
                c.args(["--title", title, "--getexistingdirectory", &start_s]);
            }
            "yad" => {
                c.args(["--file", "--directory", "--title", title, &format!("--filename={start_s}/")]);
            }
            _ => {
                c.args(["--file-selection", "--directory", "--title", title, &format!("--filename={start_s}/")]);
            }
        }
        c.stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        let Ok(out) = c.output() else { continue };
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return Ok(if s.is_empty() { None } else { Some(PathBuf::from(s)) });
        }
        // 1 = korisnik je otkazao; ostalo = dijalog ne radi (npr. nema ekrana), probaj sledeći
        if out.status.code() == Some(1) {
            return Ok(None);
        }
    }
    Err(())
}

// ------------------------------------------------------------------------------------------------
// Instalacija preuzetog ažuriranja (Windows, CachyOS / Linux, Android)

/// Ishod pokretanja instalacije preuzetog ažuriranja.
pub enum InstallOutcome {
    /// Instalater ili nova verzija su pokrenuti; aplikacija treba odmah čisto da se zatvori.
    LaunchedAndExit,
    /// Sistemski instalater je otvoren (npr. Android PackageInstaller).
    Launched,
    /// Android 8+: otvorena su podešavanja za dozvolu "Instaliraj nepoznate aplikacije".
    NeedPermission,
    /// Instalacija nije uspela.
    Failed(String),
}

/// Pokreće instalaciju preuzetog fajla za trenutnu platformu (blokirajuće; pozivati u pozadinskoj niti).
pub fn install_update(path: &Path) -> InstallOutcome {
    if !path.is_file() {
        return InstallOutcome::Failed(lumo_core::i18n::tr("Downloaded update file was not found.", "Preuzeti fajl za ažuriranje nije pronađen.").into());
    }
    #[cfg(windows)]
    {
        install_update_windows(path)
    }
    #[cfg(target_os = "android")]
    {
        install_update_android(path)
    }
    #[cfg(all(unix, not(target_os = "android")))]
    {
        install_update_linux(path)
    }
}

#[cfg(windows)]
fn install_update_windows(path: &Path) -> InstallOutcome {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let pid = std::process::id();
    let is_msi = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("msi"));
    // NSIS instalater (windows/lumo.nsi) proverava da li je Lumo još otvoren; pomoćni proces čeka
    // zatvaranje ovog PID-a (najviše 20 s), pa pokreće preuzeti instalater. Putanja ide preko
    // promenljive okruženja da razmaci, navodnici i specijalni znakovi nikad ne prave problem.
    let ps_cmd = if is_msi {
        format!("Wait-Process -Id {pid} -Timeout 20 -ErrorAction SilentlyContinue; Start-Process -FilePath 'msiexec.exe' -ArgumentList '/i', $env:LUMO_UPDATE_FILE")
    } else {
        format!("Wait-Process -Id {pid} -Timeout 20 -ErrorAction SilentlyContinue; Start-Process -FilePath $env:LUMO_UPDATE_FILE")
    };
    let ps_ok = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_cmd])
        .env("LUMO_UPDATE_FILE", path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .is_ok();
    if ps_ok {
        return InstallOutcome::LaunchedAndExit;
    }
    // Rezerva ako PowerShell nije dostupan
    let cmd_line = if is_msi {
        "timeout /t 2 /nobreak >nul & start \"\" msiexec /i \"%LUMO_UPDATE_FILE%\""
    } else {
        "timeout /t 2 /nobreak >nul & start \"\" \"%LUMO_UPDATE_FILE%\""
    };
    let cmd_ok = std::process::Command::new("cmd.exe")
        .args(["/C", cmd_line])
        .env("LUMO_UPDATE_FILE", path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .is_ok();
    if cmd_ok {
        InstallOutcome::LaunchedAndExit
    } else {
        InstallOutcome::Failed(lumo_core::i18n::tr("Could not launch installer file.", "Nije moguće pokrenuti instalacioni fajl.").into())
    }
}

#[cfg(target_os = "android")]
fn install_update_android(path: &Path) -> InstallOutcome {
    match crate::android::install_apk(&path.to_string_lossy()) {
        1 => InstallOutcome::Launched,
        2 => InstallOutcome::NeedPermission,
        _ => InstallOutcome::Failed(lumo_core::i18n::tr("Could not launch APK installer.", "Nije moguće pokrenuti instalaciju APK fajla.").into()),
    }
}

#[cfg(all(unix, not(target_os = "android")))]
fn install_update_linux(path: &Path) -> InstallOutcome {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;

    let spawn_detached = |exe: &Path| {
        let mut c = std::process::Command::new(exe);
        c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        c.process_group(0);
        let _ = c.spawn();
    };

    let current_exe = std::env::current_exe().and_then(|p| std::fs::canonicalize(&p).or(Ok(p)));
    let name_lower = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();

    // 1. CachyOS / Arch pacman paket (.pkg.tar.zst / .pkg.tar.xz / .pkg.tar.gz)
    if name_lower.ends_with(".pkg.tar.zst") || name_lower.ends_with(".pkg.tar.xz") || name_lower.ends_with(".pkg.tar.gz") {
        let out = std::process::Command::new("pkexec")
            .args(["pacman", "-U", "--noconfirm"])
            .arg(path)
            .stdin(std::process::Stdio::null())
            .output();
        return match out {
            Ok(o) if o.status.success() => {
                if let Ok(exe) = &current_exe {
                    spawn_detached(exe);
                }
                InstallOutcome::LaunchedAndExit
            }
            Ok(o) => {
                let code = o.status.code().unwrap_or(-1);
                if code == 126 || code == 127 {
                    InstallOutcome::Failed(lumo_core::i18n::tr("Package installation cancelled.", "Instalacija paketa je otkazana.").into())
                } else {
                    let msg = String::from_utf8_lossy(&o.stderr).trim().to_string();
                    InstallOutcome::Failed(if msg.is_empty() { lumo_core::i18n::tr("pacman installation failed.", "pacman instalacija nije uspela.").into() } else { msg })
                }
            }
            Err(_) => InstallOutcome::Failed(
                lumo_core::i18n::tr(
                    "pkexec not found for package installation (run manually: sudo pacman -U).",
                    "Nije pronađen pkexec za instalaciju paketa (pokreni ručno: sudo pacman -U).",
                )
                .into(),
            ),
        };
    }

    // 2. Standardni Lumo Linux tarball (.tar.gz / .tgz) — sadrži install.sh, lumo-x86-64-v3, lumo-x86-64
    if name_lower.ends_with(".tar.gz") || name_lower.ends_with(".tgz") {
        let stage = path.parent().unwrap_or_else(|| Path::new("/tmp")).join("stage");
        let _ = std::fs::remove_dir_all(&stage);
        if let Err(e) = std::fs::create_dir_all(&stage) {
            return InstallOutcome::Failed(format!("{}: {e}", lumo_core::i18n::tr("Could not unpack update", "Nije moguće raspakovati ažuriranje")));
        }
        let tar = std::process::Command::new("tar")
            .args(["-xzf"])
            .arg(path)
            .arg("-C")
            .arg(&stage)
            .stdin(std::process::Stdio::null())
            .output();
        match tar {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                let _ = std::fs::remove_dir_all(&stage);
                let msg = String::from_utf8_lossy(&o.stderr).trim().to_string();
                return InstallOutcome::Failed(if msg.is_empty() { lumo_core::i18n::tr("Failed to extract .tar.gz.", "Raspakivanje .tar.gz nije uspelo.").into() } else { msg });
            }
            Err(e) => {
                let _ = std::fs::remove_dir_all(&stage);
                return InstallOutcome::Failed(format!("{}: {e}", lumo_core::i18n::tr("tar not found", "Nije pronađen tar")));
            }
        }

        let src_dir = find_linux_bundle_dir(&stage);
        let Ok(exe) = current_exe else {
            let _ = std::fs::remove_dir_all(&stage);
            return InstallOutcome::Failed(lumo_core::i18n::tr("Could not determine current app path.", "Nije moguće odrediti putanju trenutne aplikacije.").into());
        };
        let exe_dir = exe.parent().unwrap_or_else(|| Path::new("/usr/bin"));
        let writable = dir_is_writable(exe_dir);

        // Korisnička instalacija (npr. ~/.local/bin/lumo): pokreni install.sh (ažurira binarni, ikonu i .desktop)
        let install_sh = src_dir.join("install.sh");
        if writable && install_sh.is_file() {
            let out = std::process::Command::new("bash")
                .arg(&install_sh)
                .env("LUMO_BIN_DIR", exe_dir)
                .stdin(std::process::Stdio::null())
                .output();
            let _ = std::fs::remove_dir_all(&stage);
            return match out {
                Ok(o) if o.status.success() => {
                    let target = exe_dir.join("lumo");
                    spawn_detached(if target.is_file() { &target } else { &exe });
                    InstallOutcome::LaunchedAndExit
                }
                Ok(o) => {
                    let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
                    InstallOutcome::Failed(if err.is_empty() { lumo_core::i18n::tr("install.sh script failed.", "Skripta install.sh nije uspela.").into() } else { err })
                }
                Err(e) => InstallOutcome::Failed(format!("{}: {e}", lumo_core::i18n::tr("Could not run install.sh", "Nije moguće pokrenuti install.sh"))),
            };
        }

        // Direktna zamena izvršnog fajla (za /usr/bin/lumo preko pkexec ili ako nema install.sh)
        let Some(new_bin) = pick_linux_binary(&src_dir) else {
            let _ = std::fs::remove_dir_all(&stage);
            return InstallOutcome::Failed(lumo_core::i18n::tr("Lumo binary not found in downloaded archive.", "U preuzetoj arhivi nije pronađen Lumo izvršni fajl.").into());
        };
        let res = replace_linux_binary(&new_bin, &exe, writable);
        let _ = std::fs::remove_dir_all(&stage);
        return match res {
            Ok(()) => {
                spawn_detached(&exe);
                InstallOutcome::LaunchedAndExit
            }
            Err(e) => InstallOutcome::Failed(e),
        };
    }

    // 3. AppImage ili samostalni binarni fajl
    let target = std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| current_exe.ok());
    let Some(target) = target else {
        return InstallOutcome::Failed(lumo_core::i18n::tr("Could not determine app path to replace.", "Nije moguće odrediti putanju aplikacije za zamenu.").into());
    };
    let writable = target.parent().map(dir_is_writable).unwrap_or(false);
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
    match replace_linux_binary(path, &target, writable) {
        Ok(()) => {
            spawn_detached(&target);
            InstallOutcome::LaunchedAndExit
        }
        Err(e) => InstallOutcome::Failed(e),
    }
}

#[cfg(all(unix, not(target_os = "android")))]
fn dir_is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".lumo-upd-{}", std::process::id()));
    if std::fs::write(&probe, b"1").is_ok() {
        let _ = std::fs::remove_file(&probe);
        true
    } else {
        false
    }
}

#[cfg(all(unix, not(target_os = "android")))]
fn find_linux_bundle_dir(stage: &Path) -> PathBuf {
    let has_marker = |d: &Path| {
        d.join("install.sh").is_file() || d.join("lumo-x86-64-v3").is_file() || d.join("lumo-x86-64").is_file() || d.join("lumo").is_file()
    };
    if has_marker(stage) {
        return stage.to_path_buf();
    }
    if let Ok(rd) = std::fs::read_dir(stage) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() && has_marker(&p) {
                return p;
            }
        }
    }
    stage.to_path_buf()
}

#[cfg(all(unix, not(target_os = "android")))]
fn linux_supports_x86_64_v3() -> bool {
    let Ok(info) = std::fs::read_to_string("/proc/cpuinfo") else {
        return false;
    };
    let Some(line) = info.lines().find(|l| l.starts_with("flags")) else {
        return false;
    };
    let flags: Vec<&str> = line.split_whitespace().collect();
    let has = |f: &str| flags.iter().any(|x| *x == f);
    ["avx", "avx2", "bmi1", "bmi2", "fma", "movbe", "f16c", "xsave"].iter().all(|f| has(f)) && (has("abm") || has("lzcnt"))
}

#[cfg(all(unix, not(target_os = "android")))]
fn pick_linux_binary(dir: &Path) -> Option<PathBuf> {
    if linux_supports_x86_64_v3() && dir.join("lumo-x86-64-v3").is_file() {
        return Some(dir.join("lumo-x86-64-v3"));
    }
    if dir.join("lumo-x86-64").is_file() {
        return Some(dir.join("lumo-x86-64"));
    }
    if dir.join("lumo").is_file() {
        return Some(dir.join("lumo"));
    }
    None
}

#[cfg(all(unix, not(target_os = "android")))]
fn replace_linux_binary(src: &Path, dst: &Path, writable: bool) -> Result<(), String> {
    use lumo_core::i18n::tr;
    use std::os::unix::fs::PermissionsExt;
    if writable {
        let dir = dst.parent().ok_or_else(|| tr("Invalid path.", "Neispravna putanja.").to_string())?;
        let tmp = dir.join(format!(".lumo.new.{}", std::process::id()));
        std::fs::copy(src, &tmp).map_err(|e| format!("{}: {e}", tr("Copy failed", "Kopiranje nije uspelo")))?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).map_err(|e| format!("{}: {e}", tr("File permissions", "Dozvole fajla")))?;
        std::fs::rename(&tmp, dst).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("{}: {e}", tr("Failed to replace binary", "Zamena fajla nije uspela"))
        })?;
        return Ok(());
    }
    let out = std::process::Command::new("pkexec")
        .args(["install", "-m755"])
        .arg(src)
        .arg(dst)
        .stdin(std::process::Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => {
            let code = o.status.code().unwrap_or(-1);
            if code == 126 || code == 127 {
                Err(tr("Update cancelled.", "Ažuriranje je otkazano.").into())
            } else {
                let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
                Err(if err.is_empty() { tr("System installation failed.", "Sistemska instalacija nije uspela.").into() } else { err })
            }
        }
        Err(_) => Err(tr("Administrator permissions required (pkexec not found).", "Potrebne su administratorske dozvole (pkexec nije pronađen).").into()),
    }
}
