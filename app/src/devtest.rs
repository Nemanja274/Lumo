//! Automatske provere interfejsa (razvoj): LUMO_TEST_SCRIPT="wait 2000; key Down; shot a.png; quit".
//! Komande: wait MS, key IME (Up, Down, Left, Right, Return, Escape, Menu, Back, Space, Tab ili
//! slovo/tekst), click X Y, rclick X Y, move X Y, wheel X Y DY, shot FAJL.png, resize W H, quit, close.

use crate::MainWindow;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, SharedString};
use std::collections::VecDeque;
use std::rc::Rc;
use std::cell::RefCell;
use std::time::Duration;

fn key_text(name: &str) -> SharedString {
    let k = match name {
        "Up" => Some(Key::UpArrow),
        "Down" => Some(Key::DownArrow),
        "Left" => Some(Key::LeftArrow),
        "Right" => Some(Key::RightArrow),
        "Return" | "Enter" => Some(Key::Return),
        "Escape" => Some(Key::Escape),
        "Menu" => Some(Key::Menu),
        "Back" => Some(Key::Back),
        "Space" => Some(Key::Space),
        "Tab" => Some(Key::Tab),
        "Backspace" => Some(Key::Backspace),
        "PageDown" => Some(Key::PageDown),
        "PageUp" => Some(Key::PageUp),
        "F11" => Some(Key::F11),
        _ => None,
    };
    match k {
        Some(k) => k.into(),
        None => name.into(),
    }
}

pub fn start(ui: &MainWindow) {
    let Ok(script) = std::env::var("LUMO_TEST_SCRIPT") else { return };
    let cmds: VecDeque<String> = script.split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    let state = Rc::new(RefCell::new(cmds));
    step(ui.as_weak(), state);
}

fn step(w: slint::Weak<MainWindow>, st: Rc<RefCell<VecDeque<String>>>) {
    let Some(ui) = w.upgrade() else { return };
    let cmd = st.borrow_mut().pop_front();
    let Some(cmd) = cmd else { return };
    let parts: Vec<&str> = cmd.split_whitespace().collect();
    let mut delay = 150u64;
    let win = ui.window();
    let num = |i: usize| parts.get(i).and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
    match parts.first().copied().unwrap_or("") {
        "wait" => delay = num(1) as u64,
        "key" => {
            let t = key_text(&parts[1..].join(" "));
            for c in t.chars() {
                let s: SharedString = c.to_string().into();
                win.dispatch_event(WindowEvent::KeyPressed { text: s.clone() });
                win.dispatch_event(WindowEvent::KeyReleased { text: s });
            }
        }
        "type" => {
            let t = parts[1..].join(" ");
            for c in t.chars() {
                let s: SharedString = c.to_string().into();
                win.dispatch_event(WindowEvent::KeyPressed { text: s.clone() });
                win.dispatch_event(WindowEvent::KeyReleased { text: s });
            }
        }
        "move" => {
            win.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(num(1), num(2)) });
        }
        "click" | "rclick" => {
            let b = if parts[0] == "click" { PointerEventButton::Left } else { PointerEventButton::Right };
            let p = LogicalPosition::new(num(1), num(2));
            win.dispatch_event(WindowEvent::PointerMoved { position: p });
            win.dispatch_event(WindowEvent::PointerPressed { position: p, button: b });
            win.dispatch_event(WindowEvent::PointerReleased { position: p, button: b });
        }
        "wheel" => {
            let p = LogicalPosition::new(num(1), num(2));
            win.dispatch_event(WindowEvent::PointerMoved { position: p });
            win.dispatch_event(WindowEvent::PointerScrolled { position: p, delta_x: 0.0, delta_y: num(3) });
        }
        "resize" => {
            win.set_size(slint::LogicalSize::new(num(1), num(2)));
            delay = 400;
        }
        "shot" => {
            let path = parts.get(1).copied().unwrap_or("shot.png").to_string();
            match win.take_snapshot() {
                Ok(buf) => {
                    let img = image::RgbaImage::from_raw(buf.width(), buf.height(), buf.as_bytes().to_vec());
                    if let Some(img) = img {
                        let _ = img.save(&path);
                        eprintln!("[test] snimak {path} {}x{}", buf.width(), buf.height());
                    }
                }
                Err(e) => eprintln!("[test] snimak nije uspeo: {e}"),
            }
        }
        "xshot" => {
            // snimak celog X ekrana (uključuje video ispod interfejsa)
            let path = parts.get(1).copied().unwrap_or("xshot.png").to_string();
            let disp = std::env::var("DISPLAY").unwrap_or_else(|_| ":99".into());
            let size = win.size();
            let r = std::process::Command::new("ffmpeg")
                .args(["-y", "-loglevel", "error", "-f", "x11grab", "-video_size", &format!("{}x{}", size.width, size.height), "-i", &format!("{disp}+0,0"), "-frames:v", "1", &path])
                .status();
            eprintln!("[test] x snimak {path}: {r:?}");
        }
        "quit" => {
            let _ = slint::quit_event_loop();
            return;
        }
        "close" => {
            // kao klik na X (čuva stanje prozora)
            win.dispatch_event(WindowEvent::CloseRequested);
            return;
        }
        other => eprintln!("[test] nepoznata komanda {other}"),
    }
    let w2 = w.clone();
    slint::Timer::single_shot(Duration::from_millis(delay), move || step(w2, st));
}
