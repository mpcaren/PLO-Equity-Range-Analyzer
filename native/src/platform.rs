//! Operating-system integration: native error dialogs, a crash report for
//! a program without a console, and the choice of renderer.
//!
//! The window is drawn with the GPU (OpenGL) when it can be, and otherwise
//! with Slint's software renderer, which needs no GPU. There are two ways
//! to get there:
//!
//! - On Windows, Slint looks for OpenGL 2 at every start and draws in
//!   software if there is none (Remote Desktop, many virtual machines).
//! - Where OpenGL is there but fails while the window opens, the app starts
//!   itself again with the software renderer. One failure may be a passing
//!   problem, so the next start tries the GPU again; after two in a row it
//!   stays on software for a week or until the app is updated.
//!
//! Settings can force either renderer, and the `SLINT_BACKEND` environment
//! variable overrides everything.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

/// true while the GPU renderer is starting: a panic then is not reported,
/// because the software renderer takes over
static TRYING_GPU: AtomicBool = AtomicBool::new(false);

/// on Windows, report a crash in a message box instead of vanishing
pub fn install_panic_hook() {
    #[cfg(windows)]
    {
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            default(info);
            if TRYING_GPU.load(Ordering::SeqCst) {
                return;
            }
            let at = info.location().map(|l| format!("\n\n({}:{})", l.file(), l.line())).unwrap_or_default();
            error_box("PLO5 Equity Lab stopped", &format!("Something went wrong:\n\n{}{at}", panic_text(info.payload())));
        }));
    }
}

/// what a panic said
pub fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown error".into())
}

/// the renderer setting
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Auto,
    Gpu,
    Software,
}

impl Mode {
    pub fn from_index(i: usize) -> Mode {
        [Mode::Auto, Mode::Gpu, Mode::Software][i.min(2)]
    }
}

/// what is drawing the window, and why
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Renderer {
    Gpu,
    /// Slint found no usable OpenGL and draws in software
    NoGpu,
    /// chosen in Settings
    Software,
    /// the GPU failed; `retry_next` = it is tried again at the next start
    Fallback { retry_next: bool },
    /// left to `SLINT_BACKEND`
    Env,
}

impl Renderer {
    pub fn describe(&self) -> &'static str {
        match self {
            Renderer::Gpu => "Now drawing with the GPU.",
            Renderer::NoGpu => "Now drawing without the GPU: its driver offers no OpenGL 2. Every start checks again.",
            Renderer::Software => "Now drawing without the GPU.",
            Renderer::Fallback { retry_next: true } => "The GPU could not open the window, so it is drawn without it. The next start tries the GPU again.",
            Renderer::Fallback { retry_next: false } => {
                "The GPU keeps failing to open the window, so it is drawn without it. Automatic tries the GPU again after a week or an update."
            }
            Renderer::Env => "Set by the SLINT_BACKEND environment variable.",
        }
    }
}

/// how GPU starts went lately
#[derive(Clone, Debug, Default, PartialEq)]
struct History {
    /// failures in a row, and when and in which version the last one was
    failures: u32,
    last: u64,
    version: String,
    /// a GPU start began and has not succeeded, failed or closed yet
    trying: bool,
}

const WEEK: u64 = 7 * 24 * 3600;

impl History {
    fn parse(text: &str) -> History {
        let mut h = History::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "failures" => h.failures = v.parse().unwrap_or(0),
                "last" => h.last = v.parse().unwrap_or(0),
                "version" => h.version = v.to_string(),
                "trying" => h.trying = v == "1",
                _ => {}
            }
        }
        h
    }

    fn text(&self) -> String {
        format!("failures={}\nlast={}\nversion={}\ntrying={}\n", self.failures, self.last, self.version, u8::from(self.trying))
    }

    fn failed(&mut self, now: u64, version: &str) {
        self.failures += 1;
        self.last = now;
        self.version = version.to_string();
        self.trying = false;
    }

    /// The renderer for this start. `after_failure`: this process was
    /// started because the GPU just failed in another one.
    fn choose(&mut self, mode: Mode, after_failure: bool, now: u64, version: &str) -> Renderer {
        if mode == Mode::Software {
            return Renderer::Software;
        }
        // the last GPU start took the whole process down
        let crashed = std::mem::take(&mut self.trying);
        if crashed {
            self.failed(now, version);
        }
        let retry_next = mode == Mode::Gpu || self.failures < 2;
        if after_failure || crashed {
            return Renderer::Fallback { retry_next };
        }
        let waited = now.saturating_sub(self.last) >= WEEK || self.version != version;
        if retry_next || waited {
            self.trying = true;
            Renderer::Gpu
        } else {
            Renderer::Fallback { retry_next }
        }
    }
}

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// set for the copy of the app started after a GPU failure
const AFTER_FAILURE: &str = "PLO5_GPU_FAILED";
/// a GPU start has succeeded once the window has been up this long
pub const SETTLED: Duration = Duration::from_secs(3);

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn file(dir: &Path) -> PathBuf {
    dir.join("renderer.txt")
}

fn load(dir: &Path) -> History {
    std::fs::read_to_string(file(dir)).map(|t| History::parse(&t)).unwrap_or_default()
}

fn store(dir: &Path, h: &History) {
    if *h == History::default() {
        let _ = std::fs::remove_file(file(dir));
    } else {
        let _ = std::fs::write(file(dir), h.text());
    }
}

/// Pick the renderer; call before the first window is created. `dir` is
/// the app's data folder.
pub fn select_renderer(mode: Mode, dir: &Path) -> Result<Renderer, slint::PlatformError> {
    if std::env::var_os("SLINT_BACKEND").is_some_and(|v| !v.is_empty()) {
        return Ok(Renderer::Env);
    }
    let mut h = load(dir);
    let before = h.clone();
    let r = h.choose(mode, std::env::var_os(AFTER_FAILURE).is_some(), now(), VERSION);
    if h != before {
        store(dir, &h);
    }
    if r == Renderer::Gpu {
        TRYING_GPU.store(true, Ordering::SeqCst);
    } else {
        slint::BackendSelector::new().backend_name("winit".into()).renderer_name("software".into()).select()?;
    }
    Ok(r)
}

/// The GPU works (the window is up, or was closed normally).
pub fn gpu_worked(dir: &Path) {
    if TRYING_GPU.swap(false, Ordering::SeqCst) {
        store(dir, &History::default());
    }
}

/// is the GPU renderer still starting?
pub fn trying_gpu() -> bool {
    TRYING_GPU.load(Ordering::SeqCst)
}

/// The GPU renderer failed to open the window: note it and start a fresh
/// copy of the app without it. Returns false if that is not possible.
pub fn fall_back(dir: &Path) -> bool {
    TRYING_GPU.store(false, Ordering::SeqCst);
    let mut h = load(dir);
    h.failed(now(), VERSION);
    store(dir, &h);
    spawn_self(true)
}

/// start another copy of the app
pub fn spawn_self(after_failure: bool) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut c = std::process::Command::new(exe);
    c.args(std::env::args_os().skip(1));
    if after_failure {
        c.env(AFTER_FAILURE, "1");
    } else {
        c.env_remove(AFTER_FAILURE);
    }
    c.spawn().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// one start of the app; returns what it used
    fn start(h: &mut History, mode: Mode, now: u64, version: &str, gpu_ok: bool) -> Renderer {
        let r = h.choose(mode, false, now, version);
        if r == Renderer::Gpu {
            if gpu_ok {
                *h = History::default();
            } else {
                h.failed(now, version);
                return h.choose(mode, true, now, version);
            }
        }
        r
    }

    #[test]
    fn one_failure_is_forgiven() {
        let mut h = History::default();
        assert_eq!(start(&mut h, Mode::Auto, 100, "1", false), Renderer::Fallback { retry_next: true });
        assert_eq!(start(&mut h, Mode::Auto, 200, "1", true), Renderer::Gpu);
        assert_eq!(h, History::default());
    }

    #[test]
    fn repeated_failures_wait() {
        let mut h = History::default();
        start(&mut h, Mode::Auto, 100, "1", false);
        let waiting = Renderer::Fallback { retry_next: false };
        assert_eq!(start(&mut h, Mode::Auto, 200, "1", false), waiting);
        // no more attempts for a week..
        assert_eq!(start(&mut h, Mode::Auto, 300, "1", true), waiting);
        assert_eq!(start(&mut h.clone(), Mode::Auto, 200 + WEEK, "1", true), Renderer::Gpu);
        // ..or until an update, or unless the GPU is asked for
        assert_eq!(start(&mut h.clone(), Mode::Auto, 300, "2", true), Renderer::Gpu);
        assert_eq!(start(&mut h.clone(), Mode::Gpu, 300, "1", true), Renderer::Gpu);
        // asked for but still failing: the window opens anyway
        assert_eq!(start(&mut h, Mode::Gpu, 300, "1", false), Renderer::Fallback { retry_next: true });
    }

    /// a driver crash leaves no chance to note the failure
    #[test]
    fn crashes_count() {
        let mut h = History::default();
        assert_eq!(h.choose(Mode::Auto, false, 100, "1"), Renderer::Gpu);
        let mut h = History::parse(&h.text());
        assert!(h.trying);
        assert_eq!(h.choose(Mode::Auto, false, 200, "1"), Renderer::Fallback { retry_next: true });
        assert_eq!(h.choose(Mode::Auto, false, 300, "1"), Renderer::Gpu);
        assert_eq!(h.choose(Mode::Auto, false, 400, "1"), Renderer::Fallback { retry_next: false });
    }

    #[test]
    fn software_by_choice_never_touches_the_gpu() {
        let mut h = History::default();
        assert_eq!(start(&mut h, Mode::Software, 100, "1", true), Renderer::Software);
        assert_eq!(h, History::default());
        // files from before this format are ignored
        assert_eq!(History::parse("software\n"), History::default());
    }
}
