//! Whether the desktop is in dark mode: from the settings portal on Linux (the same inside a
//! Flatpak, an AppImage or out of a package), from the registry on Windows.

/// Whether the system asks apps to be dark; `None` when it doesn't say.
#[cfg(windows)]
pub fn prefers_dark() -> Option<bool> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows_sys::core::w;

    let mut light: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the names are static and nul-terminated, and `light` and `size` outlive the call,
    // which writes at most `size` bytes
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut light).cast(),
            &mut size,
        )
    };
    (result == ERROR_SUCCESS).then_some(light == 0)
}

/// Whether the system asks apps to be dark; `None` when it doesn't say, or not within a second.
#[cfg(unix)]
pub fn prefers_dark() -> Option<bool> {
    let (answer, answered) = std::sync::mpsc::channel();
    // on its own thread: a portal being started can hold the call for long
    std::thread::spawn(move || {
        let _ = answer.send(ask_portal());
    });
    answered.recv_timeout(std::time::Duration::from_secs(1)).ok().flatten()
}

/// What the portal's color scheme says. GNOME's light mode is "no preference", and so are dark
/// GTK themes on some desktops: the theme's name then tells.
#[cfg(unix)]
fn ask_portal() -> Option<bool> {
    let bus = zbus::blocking::Connection::session().ok()?;
    let scheme = read(&bus, "org.freedesktop.appearance", "color-scheme").and_then(|v| v.downcast_ref::<u32>().ok());
    match scheme {
        Some(1) => Some(true),
        Some(2) => Some(false),
        _ => {
            let theme = read(&bus, "org.gnome.desktop.interface", "gtk-theme").and_then(|v| v.downcast_ref::<String>().ok());
            let dark = theme.as_ref().is_some_and(|name| name.to_lowercase().contains("dark"));
            (scheme.is_some() || theme.is_some()).then_some(dark)
        }
    }
}

/// A setting as the portal gives it, out of the variants it comes wrapped in.
#[cfg(unix)]
fn read(bus: &zbus::blocking::Connection, namespace: &str, key: &str) -> Option<zbus::zvariant::OwnedValue> {
    use zbus::zvariant::{OwnedValue, Value};

    let portal = Some("org.freedesktop.portal.Desktop");
    let settings = Some("org.freedesktop.portal.Settings");
    let reply = bus.call_method(portal, "/org/freedesktop/portal/desktop", settings, "Read", &(namespace, key)).ok()?;
    let mut value = Value::from(reply.body().deserialize::<OwnedValue>().ok()?);
    while let Value::Value(inner) = value {
        value = *inner;
    }
    value.try_into().ok()
}
