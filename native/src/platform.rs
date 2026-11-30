//! Operating-system integration: native error dialogs, a crash report for
//! a program without a console, and the choice of renderer.
//!
//! The window is drawn with the GPU (OpenGL) when it can be. On machines
//! where that fails (Remote Desktop, some virtual machines, old or missing
//! graphics drivers) the app records the failure in `renderer.txt` in its
//! data folder and relaunches itself with Slint's software renderer, which
//! needs no GPU. Delete that file to try the GPU again; the `SLINT_BACKEND`
//! environment variable, when set, always takes precedence.

use std::path::PathBuf;

/// tell the user something went wrong: a message box on Windows (a GUI
/// program has no console), standard error elsewhere
pub fn error_box(title: &str, text: &str) {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        #[link(name = "user32")]
        extern "system" {
            fn MessageBoxW(hwnd: *mut c_void, text: *const u16, caption: *const u16, utype: u32) -> i32;
        }
        const MB_OK_ICONERROR: u32 = 0x10;
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let (t, c) = (wide(text), wide(title));
        // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call
        unsafe {
            MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), MB_OK_ICONERROR);
        }
    }
    #[cfg(not(windows))]
    eprintln!("{title}: {text}");
}

/// on Windows, report a crash in a message box instead of vanishing
pub fn install_panic_hook() {
    #[cfg(windows)]
    {
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            default(info);
            let msg = info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown error".into());
            let at = info.location().map(|l| format!("\n\n({}:{})", l.file(), l.line())).unwrap_or_default();
            error_box("PLO5 Equity Lab stopped", &format!("Something went wrong:\n\n{msg}{at}"));
        }));
    }
}

fn marker() -> PathBuf {
    dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("PLO5 Equity Lab").join("renderer.txt")
}

/// true if `SLINT_BACKEND` chooses the backend/renderer explicitly
fn env_override() -> bool {
    std::env::var_os("SLINT_BACKEND").is_some_and(|v| !v.is_empty())
}

/// Pick the renderer before the first window is created. Ok(true) when
/// running on the software renderer because the GPU failed before.
pub fn select_renderer() -> Result<bool, slint::PlatformError> {
    if env_override() {
        return Ok(false);
    }
    let software = std::fs::read_to_string(marker()).is_ok_and(|s| s.trim() == "software");
    if software {
        slint::BackendSelector::new().backend_name("winit".into()).renderer_name("software".into()).select()?;
    }
    Ok(software)
}

/// After the GPU renderer failed to open the window: remember to use the
/// software renderer and start a fresh copy of the app with it. Returns
/// false if that is not possible (already software, or overridden).
pub fn fall_back_to_software(already_software: bool) -> bool {
    if already_software || env_override() {
        return false;
    }
    let m = marker();
    if let Some(d) = m.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if std::fs::write(&m, "software\n").is_err() {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    std::process::Command::new(exe).args(std::env::args_os().skip(1)).spawn().is_ok()
}
