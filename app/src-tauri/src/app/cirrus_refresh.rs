//! After a run, tell the Cirrus app to refresh its broker accounts by opening
//! `cirrus://accounts/refresh`. Only when the user allows it (Settings, on by
//! default) and only when a `cirrus://` handler is registered, so a computer
//! without Cirrus never sees an "no application to open this link" dialog.
//! The link carries nothing: Cirrus re-reads the state from its own server.

use tauri::{AppHandle, Manager};

use super::settings;
use super::state::AppState;

pub const CIRRUS_SCHEME: &str = "cirrus";
pub const REFRESH_URL: &str = "cirrus://accounts/refresh";

/// Whether the OS has an app registered for a URL scheme. Injectable so the
/// decision can be tested without the OS.
pub trait SchemeHandlers {
    fn has_handler(&self, scheme: &str) -> bool;
}

/// The real OS lookup (macOS Launch Services, Windows registry). Other
/// platforms report no handler, so nothing is opened there.
pub struct OsSchemeHandlers;

impl SchemeHandlers for OsSchemeHandlers {
    fn has_handler(&self, scheme: &str) -> bool {
        os::has_handler(scheme)
    }
}

/// Open the refresh link only when enabled and Cirrus can receive it.
pub fn should_tell_cirrus(enabled: bool, handlers: &dyn SchemeHandlers) -> bool {
    enabled && handlers.has_handler(CIRRUS_SCHEME)
}

/// Called when any run (scheduled, manual, retry or link) finishes.
pub fn after_run(app: &AppHandle) {
    let enabled = {
        let state = app.state::<AppState>();
        let Ok(conn) = state.conn.lock() else { return };
        settings::load(&conn).tell_cirrus
    };
    if !should_tell_cirrus(enabled, &OsSchemeHandlers) {
        return;
    }
    use tauri_plugin_opener::OpenerExt;
    match app.opener().open_url(REFRESH_URL, None::<&str>) {
        Ok(()) => tracing::info!("asked Cirrus to refresh accounts"),
        Err(error) => tracing::debug!(%error, "could not open the Cirrus refresh link"),
    }
}

#[cfg(target_os = "macos")]
mod os {
    use std::ffi::{c_char, c_void, CString};

    type CFStringRef = *const c_void;
    const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(alloc: *const c_void, text: *const c_char, encoding: u32) -> CFStringRef;
        fn CFRelease(object: *const c_void);
    }

    #[link(name = "CoreServices", kind = "framework")]
    extern "C" {
        fn LSCopyDefaultHandlerForURLScheme(scheme: CFStringRef) -> CFStringRef;
    }

    pub fn has_handler(scheme: &str) -> bool {
        let Ok(text) = CString::new(scheme) else { return false };
        // SAFETY: `text` outlives the call; every CF object created or
        // copied here is released exactly once.
        unsafe {
            let cf_scheme = CFStringCreateWithCString(std::ptr::null(), text.as_ptr(), UTF8);
            if cf_scheme.is_null() {
                return false;
            }
            let handler = LSCopyDefaultHandlerForURLScheme(cf_scheme);
            CFRelease(cf_scheme);
            if handler.is_null() {
                return false;
            }
            CFRelease(handler);
            true
        }
    }
}

#[cfg(windows)]
mod os {
    use winreg::enums::{HKEY_CLASSES_ROOT, HKEY_CURRENT_USER};
    use winreg::RegKey;

    /// A URL scheme is registered when its class key has a `URL Protocol` value.
    pub fn has_handler(scheme: &str) -> bool {
        let user = format!("Software\\Classes\\{scheme}");
        for (root, path) in [(HKEY_CURRENT_USER, user.as_str()), (HKEY_CLASSES_ROOT, scheme)] {
            let registered = RegKey::predef(root)
                .open_subkey(path)
                .and_then(|key| key.get_raw_value("URL Protocol"))
                .is_ok();
            if registered {
                return true;
            }
        }
        false
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod os {
    /// Linux and Android: not supported; never open the link.
    pub fn has_handler(_scheme: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(bool);

    impl SchemeHandlers for Fake {
        fn has_handler(&self, scheme: &str) -> bool {
            assert_eq!(scheme, CIRRUS_SCHEME);
            self.0
        }
    }

    #[test]
    fn tells_cirrus_only_when_enabled_and_installed() {
        assert!(should_tell_cirrus(true, &Fake(true)));
        assert!(!should_tell_cirrus(true, &Fake(false)));
        assert!(!should_tell_cirrus(false, &Fake(true)));
    }

    #[test]
    fn unknown_scheme_has_no_handler() {
        assert!(!OsSchemeHandlers.has_handler("autologin-test-no-such-scheme-7f3a"));
    }
}
