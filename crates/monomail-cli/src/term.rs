//! The terminal, by hand: whether streams are terminals, how wide it is,
//! Ctrl-C, prompts, hidden password input and a spinner.

use std::io::{BufRead, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub fn stdout_is_tty() -> bool {
    std::io::stdout().is_terminal()
}

pub fn stderr_is_tty() -> bool {
    std::io::stderr().is_terminal()
}

pub fn stdin_is_tty() -> bool {
    std::io::stdin().is_terminal()
}

/// Columns in the terminal on stdout, else `$COLUMNS`, else 100.
pub fn width() -> usize {
    // SAFETY: TIOCGWINSZ fills a winsize and touches nothing else.
    unsafe {
        let mut size: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) == 0 && size.ws_col > 0 {
            return size.ws_col as usize;
        }
    }
    std::env::var("COLUMNS")
        .ok()
        .and_then(|c| c.parse().ok())
        .filter(|&c: &usize| c > 0)
        .unwrap_or(100)
}

/// Rows in the terminal on stdout, if it is one.
pub fn height() -> Option<usize> {
    // SAFETY: as in `width`.
    unsafe {
        let mut size: libc::winsize = std::mem::zeroed();
        (libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) == 0 && size.ws_row > 0)
            .then_some(size.ws_row as usize)
    }
}

/// A broken pipe ends `mm` quietly, as `head` expects of any Unix tool,
/// instead of panicking in `println!`.
pub fn restore_sigpipe() {
    // SAFETY: resetting a signal to its default action is always sound.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

/// Catches Ctrl-C while it lives, for a countdown that Ctrl-C cancels;
/// after, Ctrl-C ends `mm` at once again.
pub struct CatchInterrupt {
    previous: libc::sighandler_t,
}

impl CatchInterrupt {
    pub fn start() -> CatchInterrupt {
        INTERRUPTED.store(false, Ordering::SeqCst);
        let handler = on_interrupt as extern "C" fn(libc::c_int);
        // SAFETY: the handler only stores to an atomic.
        let previous = unsafe { libc::signal(libc::SIGINT, handler as libc::sighandler_t) };
        CatchInterrupt { previous }
    }

    pub fn interrupted(&self) -> bool {
        INTERRUPTED.load(Ordering::SeqCst)
    }
}

impl Drop for CatchInterrupt {
    fn drop(&mut self) {
        // SAFETY: puts back the handler that was there before.
        unsafe {
            libc::signal(libc::SIGINT, self.previous);
        }
    }
}

/// Asks a yes-or-no question on stderr; no unless the answer starts with y.
pub fn confirm(question: &str) -> bool {
    eprint!("{question} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    if std::io::stdin().lock().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Asks for a line of text on stderr.
pub fn ask(question: &str) -> Option<String> {
    eprint!("{question}: ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer).ok()?;
    let answer = answer.trim().to_string();
    (!answer.is_empty()).then_some(answer)
}

/// Asks for a password without showing what's typed.
pub fn ask_secret(question: &str) -> Option<String> {
    eprint!("{question}: ");
    let _ = std::io::stderr().flush();
    let fd = libc::STDIN_FILENO;
    // SAFETY: reads and restores the terminal's own settings.
    let saved = unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut t) != 0 {
            None
        } else {
            let mut quiet = t;
            quiet.c_lflag &= !libc::ECHO;
            quiet.c_lflag |= libc::ECHONL;
            libc::tcsetattr(fd, libc::TCSANOW, &quiet);
            Some(t)
        }
    };
    let mut answer = String::new();
    let read = std::io::stdin().lock().read_line(&mut answer);
    if let Some(t) = saved {
        // SAFETY: puts back what tcgetattr read.
        unsafe {
            libc::tcsetattr(fd, libc::TCSANOW, &t);
        }
    }
    read.ok()?;
    let answer = answer.trim_end_matches(['\r', '\n']).to_string();
    (!answer.is_empty()).then_some(answer)
}

/// A one-line status on stderr that redraws in place, only in a terminal.
pub struct Spinner {
    on: bool,
    started: Instant,
    drawn: bool,
}

const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

impl Spinner {
    pub fn new(on: bool) -> Spinner {
        Spinner {
            on,
            started: Instant::now(),
            drawn: false,
        }
    }

    /// Redraws with `text`; call it often, it picks the frame by time.
    pub fn tick(&mut self, text: &str) {
        if !self.on {
            return;
        }
        let frame = (self.started.elapsed().as_millis() / 80) as usize % FRAMES.len();
        eprint!("\r\x1b[2K{} {text}", FRAMES[frame]);
        let _ = std::io::stderr().flush();
        self.drawn = true;
    }

    /// Writes `text` as-is, for a countdown.
    pub fn show(&mut self, text: &str) {
        if !self.on {
            return;
        }
        eprint!("\r\x1b[2K{text}");
        let _ = std::io::stderr().flush();
        self.drawn = true;
    }

    pub fn clear(&mut self) {
        if self.drawn {
            eprint!("\r\x1b[2K");
            let _ = std::io::stderr().flush();
            self.drawn = false;
        }
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.clear();
    }
}
