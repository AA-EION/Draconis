//! The system's light/dark preference, checked every few seconds on a thread.

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

static SCHEME: AtomicU8 = AtomicU8::new(0);

/// `Some(true)` when the system prefers dark, `None` when it can't be read.
pub fn prefers_dark() -> Option<bool> {
    match SCHEME.load(Ordering::Relaxed) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// Start watching; `changed` runs when the preference changes.
pub fn watch(changed: impl Fn() + Send + 'static) {
    std::thread::spawn(move || loop {
        let now = match read() { Some(true) => 1, Some(false) => 2, None => 0 };
        if SCHEME.swap(now, Ordering::Relaxed) != now {
            changed();
        }
        std::thread::sleep(Duration::from_secs(3));
    });
}

#[cfg(target_os = "linux")]
fn read() -> Option<bool> {
    use std::process::Command;
    // org.freedesktop.appearance color-scheme: 1 dark, 2 light, 0 no preference (GNOME, KDE, Flatpak).
    let portal = Command::new("gdbus")
        .args(["call", "--session", "--dest", "org.freedesktop.portal.Desktop", "--object-path", "/org/freedesktop/portal/desktop",
               "--method", "org.freedesktop.portal.Settings.ReadOne", "org.freedesktop.appearance", "color-scheme"])
        .output().ok().filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    if let Some(out) = portal {
        if out.contains("uint32 1") { return Some(true) }
        // 2 is light; 0 ("default") is light on GNOME too.
        if out.contains("uint32 2") || out.contains("uint32 0") { return Some(false) }
    }
    let gsettings = Command::new("gsettings").args(["get", "org.gnome.desktop.interface", "color-scheme"]).output().ok()?;
    let value = String::from_utf8_lossy(&gsettings.stdout);
    if value.contains("dark") { Some(true) } else if value.contains("light") { Some(false) } else { None }
}

#[cfg(windows)]
fn read() -> Option<bool> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("reg")
        .args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "/v", "AppsUseLightTheme"])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let value = text.lines().find(|l| l.contains("AppsUseLightTheme"))?.split_whitespace().last()?;
    Some(value == "0x0")
}

#[cfg(not(any(target_os = "linux", windows)))]
fn read() -> Option<bool> { None }
