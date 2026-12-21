//! What `glade` says while it works, in the manner of cargo:
//!
//! ```text
//!     Updating git repository `https://github.com/someone/idyll-json`
//!        Fetch [==============>          ]  58.00%, 1.2 MiB/s
//!    Compiling json v0.3.0 (https://github.com/someone/idyll-json#a1b2c3d4)
//!    Compiling app v0.1.0 (/home/me/app)
//!     Building [=================>       ] 2/3: app
//!     Finished `debug` profile [O1, glade jit] in 0.42s
//!      Running `main`
//! ```
//!
//! A verb, right-aligned to twelve columns and in bold green, then what it is
//! about. A bar, when there is one, is the last line and is redrawn in place;
//! a status line printed while it is up goes above it.
//!
//! Everything goes to stderr, so that what a program prints is all there is on
//! stdout. Nothing is said at all until [`enable`] is called: the build is also
//! run by the language server and by tests, and neither wants a narration.
//! Bars are drawn only on a terminal, and colour follows the same rule --
//! `NO_COLOR` turns it off, as `CARGO_TERM_COLOR` would for cargo.
//! On Windows it also needs a console that draws ANSI escapes, which it is
//! asked to do first (`cut_rt::console::ansi`).

use std::io::{IsTerminal, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

static ENABLED: AtomicBool = AtomicBool::new(false);

/// The bar currently on screen, if any: its text, and how many columns it
/// takes, so that a status line can clear it and draw it again below.
static BAR: Mutex<Option<(String, usize)>> = Mutex::new(None);

/// Start saying things. The command line calls this; nothing else should.
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

fn terminal() -> bool {
    std::io::stderr().is_terminal()
}

fn colour() -> bool {
    terminal() && std::env::var_os("NO_COLOR").is_none() && console_ansi()
}

/// `word` padded to twelve columns, then coloured -- in that order, since an
/// escape takes no columns but would count towards the padding.
fn verb(word: &str, code: &str) -> String {
    let padded = format!("{word:>12}");
    if colour() {
        format!("\x1b[1;{code}m{padded}\x1b[0m")
    } else {
        padded
    }
}

fn label(word: &str, code: &str) -> String {
    if colour() {
        format!("\x1b[1;{code}m{word}\x1b[0m")
    } else {
        word.to_string()
    }
}

/// Write `line` to stderr above whatever bar is showing.
fn above_bar(line: &str) {
    let bar = BAR.lock().unwrap_or_else(|e| e.into_inner());
    let mut err = std::io::stderr().lock();
    if let Some((_, width)) = bar.as_ref() {
        let _ = write!(err, "\r{}\r", " ".repeat(*width));
    }
    let _ = writeln!(err, "{line}");
    if let Some((text, _)) = bar.as_ref() {
        let _ = write!(err, "{text}");
    }
    let _ = err.flush();
}

/// `   Compiling app v0.1.0 (/home/me/app)`, in bold green.
pub fn status(word: &str, msg: impl AsRef<str>) {
    if enabled() {
        above_bar(&format!("{} {}", verb(word, "32"), msg.as_ref()));
    }
}

/// The same in bold cyan, for what is noted rather than done: `Fresh`,
/// `Unchanged`.
pub fn note(word: &str, msg: impl AsRef<str>) {
    if enabled() {
        above_bar(&format!("{} {}", verb(word, "36"), msg.as_ref()));
    }
}

/// `error: …`, in bold red. Said whether or not narration is on: an error is
/// never narration.
pub fn error(msg: impl AsRef<str>) {
    above_bar(&format!("{} {}", label("error:", "31"), msg.as_ref()));
}

/// How a program that `glade` ran ended, if it did not end by itself: on
/// Unix a signal, on Windows an exception, whose status is a code like any
/// other and is told from one by its top bits.
fn crash(status: std::process::ExitStatus) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal().map(|n| format!("signal {n}"))
    }
    #[cfg(windows)]
    {
        status
            .code()
            .map(|c| c as u32)
            .filter(|c| *c >= 0xC000_0000)
            .map(|c| format!("exception {c:#010x}"))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = status;
        None
    }
}

/// The code `glade` leaves with after running `program` to its end. A crash
/// is named, since the program said nothing and would otherwise look like one
/// that failed quietly. On Unix it has no code of its own, and leaves with the
/// shell's, 128 and the signal.
pub fn exit_code(program: &std::path::Path, status: std::process::ExitStatus) -> i32 {
    if let Some(how) = crash(status) {
        error(format!("{} was ended by {how}", program.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(n) = status.signal() {
            return 128 + n;
        }
    }
    status.code().unwrap_or(1)
}

/// Whether this console draws ANSI escapes: on Windows it is asked to, and
/// one that will not is drawn on without colour.
fn console_ansi() -> bool {
    #[cfg(windows)]
    {
        use std::sync::OnceLock;
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetStdHandle(which: u32) -> *mut core::ffi::c_void;
                fn GetConsoleMode(h: *mut core::ffi::c_void, mode: *mut u32) -> i32;
                fn SetConsoleMode(h: *mut core::ffi::c_void, mode: u32) -> i32;
            }
            const STD_ERROR_HANDLE: u32 = -12i32 as u32;
            const VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
            // SAFETY: a handle the process has, and a mode written into a u32.
            unsafe {
                let h = GetStdHandle(STD_ERROR_HANDLE);
                let mut mode = 0;
                GetConsoleMode(h, &mut mode) != 0
                    && (mode & VIRTUAL_TERMINAL_PROCESSING != 0
                        || SetConsoleMode(h, mode | VIRTUAL_TERMINAL_PROCESSING) != 0)
            }
        })
    }
    #[cfg(not(windows))]
    {
        true
    }
}
