//! Terminal helpers for the CLI: TTY / colour / Unicode detection, terminal size, styling,
//! and the "Checking for updates |" spinner (port of the helpers in `clihandler.cpp`).

use std::io::{IsTerminal, Write};
use std::sync::LazyLock;
use std::time::Duration;

pub fn stdout_is_tty() -> bool {
    static TTY: LazyLock<bool> = LazyLock::new(|| std::io::stdout().is_terminal());
    *TTY
}

/// Colour only on a TTY, and honour <https://no-color.org>.
pub fn use_color() -> bool {
    static COLOR: LazyLock<bool> = LazyLock::new(|| {
        stdout_is_tty() && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
    });
    *COLOR
}

/// Unicode icons only on a TTY with a UTF-8 locale; ASCII otherwise.
pub fn use_unicode() -> bool {
    static UNICODE: LazyLock<bool> = LazyLock::new(|| {
        if !stdout_is_tty() {
            return false;
        }
        for var in ["LC_ALL", "LC_CTYPE", "LANG"] {
            if let Some(v) = std::env::var_os(var).filter(|v| !v.is_empty()) {
                return v.to_string_lossy().to_lowercase().contains("utf");
            }
        }
        false
    });
    *UNICODE
}

/// `\x1b[<code>m<text>\x1b[0m` when colour is on.
pub fn style(text: &str, code: &str) -> String {
    if use_color() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

/// (columns, rows), falling back to 80x24.
pub fn terminal_size() -> (usize, usize) {
    // SAFETY: TIOCGWINSZ fills a plain `winsize` struct for the given fd.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) } == 0;
    let cols = if ok && ws.ws_col > 0 {
        ws.ws_col as usize
    } else {
        80
    };
    let rows = if ok && ws.ws_row > 0 {
        ws.ws_row as usize
    } else {
        24
    };
    (cols, rows)
}

/// Shows `message` with a spinner (plus `suffix()`, redrawn every tick) until `done()` is true.
/// When stdout isn't a TTY, prints `message...` once instead.
pub fn spin_until(
    message: &str,
    mut done: impl FnMut() -> bool,
    suffix: Option<&dyn Fn() -> String>,
) {
    if !stdout_is_tty() {
        println!("{message}...");
        while !done() {
            std::thread::sleep(Duration::from_millis(50));
        }
        return;
    }
    const SPINNER: [char; 4] = ['|', '/', '-', '\\'];
    let mut out = std::io::stdout();
    let mut i = 0;
    loop {
        let mut line = format!("{message} {}", SPINNER[i % 4]);
        if let Some(suffix) = suffix {
            line.push_str("  ");
            line.push_str(&suffix());
        }
        let _ = write!(out, "\r{line}\x1b[K");
        let _ = out.flush();
        i += 1;
        // Check often, redraw every 100 ms.
        for _ in 0..4 {
            if done() {
                let _ = write!(out, "\r\x1b[K");
                let _ = out.flush();
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

/// `QString::leftJustified`: pads with spaces to `width` characters (never truncates).
pub fn pad(text: &str, width: usize) -> String {
    let len = text.chars().count();
    if len >= width {
        text.to_string()
    } else {
        format!("{text}{}", " ".repeat(width - len))
    }
}
