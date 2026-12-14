//! Launching AppImages, terminals and text editors (port of `TerminalUtil`, `TextEditorUtil`
//! and `QProcess::startDetached`).

use std::env;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::appimage::{clean_child_env, is_executable};
use super::desktop::{DesktopEntry, read_text};
use super::error::{Error, Result};

/// Starts `program` with `args` in its own process group, without waiting for it, and with
/// the AppImage runtime's variables removed from its environment. A thread reaps it on exit.
pub fn spawn_detached(program: &str, args: &[String]) -> std::io::Result<()> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    clean_child_env(&mut cmd);
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// `QStandardPaths::findExecutable`: an absolute path if it's executable, otherwise the first
/// match on `$PATH`.
pub fn find_executable(name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let candidate = Path::new(name);
    if candidate.is_absolute() {
        return (candidate.is_file() && is_executable(candidate)).then(|| candidate.to_path_buf());
    }
    env::split_paths(&env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file() && is_executable(p))
}

/// `QStandardPaths::ApplicationsLocation`: `$XDG_DATA_HOME/applications`, then each
/// `$XDG_DATA_DIRS` entry's `applications`.
pub fn applications_dirs() -> Vec<PathBuf> {
    let data_home = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|h| h.join(".local/share")));
    let data_dirs = env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    data_home
        .into_iter()
        .chain(
            data_dirs
                .split(':')
                .filter(|d| !d.is_empty())
                .map(PathBuf::from),
        )
        .map(|d| d.join("applications"))
        .collect()
}

// ----------------- Terminal -----------------

/// `TerminalUtil::detectTerminal`: the desktop's own terminal first, then other known ones.
pub fn detect_terminal() -> Option<String> {
    let desktop = env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_lowercase();
    let preferred: &[&str] = if desktop.contains("gnome") {
        &["gnome-terminal", "tilix"]
    } else if desktop.contains("kde") {
        &["konsole", "yakuake"]
    } else if desktop.contains("xfce") {
        &["xfce4-terminal"]
    } else if desktop.contains("lxqt") || desktop.contains("lxde") {
        &["lxterminal", "qterminal"]
    } else if desktop.contains("mate") {
        &["mate-terminal"]
    } else if desktop.contains("deepin") {
        &["deepin-terminal"]
    } else {
        &[]
    };
    const KNOWN: &[&str] = &[
        "alacritty",
        "kitty",
        "foot",
        "wezterm",
        "gnome-terminal",
        "konsole",
        "xfce4-terminal",
        "lxterminal",
        "tilix",
        "terminator",
        "mate-terminal",
        "xterm",
        "urxvt",
        "eterm",
        "st",
        "sakura",
        "deepin-terminal",
        "qterminal",
        "yakuake",
    ];
    preferred
        .iter()
        .chain(KNOWN)
        .find_map(|t| find_executable(t))
        .map(|p| p.to_string_lossy().into_owned())
}

/// Quotes `text` for a POSIX shell.
fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Arguments that make `terminal` run `path` and then stay open on the user's shell, or
/// `None` for a terminal we don't know how to drive.
pub fn terminal_args(terminal: &str, shell: &str, path: &str) -> Option<Vec<String>> {
    let command = format!("{}; exec {shell}", shell_quote(path));
    let has = |names: &[&str]| names.iter().any(|n| terminal.contains(n));
    let flag = if has(&[
        "gnome-terminal",
        "tilix",
        "xfce4-terminal",
        "mate-terminal",
        "deepin-terminal",
    ]) {
        "--"
    } else if has(&[
        "konsole",
        "yakuake",
        "xterm",
        "lxterminal",
        "qterminal",
        "urxvt",
        "alacritty",
        "kitty",
        "foot",
        "wezterm",
    ]) {
        "-e"
    } else {
        return None;
    };
    Some(vec![flag.into(), shell.into(), "-c".into(), command])
}

/// Runs `path` in a terminal: `terminal` from the settings, or the detected one.
pub fn launch_in_terminal(terminal: Option<&str>, path: &Path) -> Result<()> {
    let terminal = terminal
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .or_else(detect_terminal)
        .ok_or_else(|| Error::new("No terminal emulator found."))?;
    let shell = env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/bash".into());
    let args = terminal_args(&terminal, &shell, &path.to_string_lossy())
        .ok_or_else(|| Error::new(format!("Unsupported terminal: {terminal}")))?;
    spawn_detached(&terminal, &args).map_err(|_| Error::new("Failed to launch appimage."))
}

// ----------------- Text editor -----------------

/// The `Exec` line of an installed desktop file (e.g. `org.kde.kate.desktop`), with field
/// codes removed, as `TextEditorUtil::getExecFromDesktopFile` did.
pub fn exec_from_desktop_file(name: &str) -> Option<String> {
    exec_from_desktop_file_in(name, &applications_dirs())
}

fn exec_from_desktop_file_in(name: &str, dirs: &[PathBuf]) -> Option<String> {
    let path = dirs.iter().map(|d| d.join(name)).find(|p| p.exists())?;
    let exec = DesktopEntry::parse(&read_text(&path).ok()?)
        .get("Exec")
        .to_string();
    let exec = ["%f", "%F", "%u", "%U", "%i", "%c", "%k"]
        .iter()
        .fold(exec, |e, code| e.replace(code, ""))
        .replace("%%", "%");
    Some(exec.trim().to_string()).filter(|e| !e.is_empty())
}

/// `TextEditorUtil::detectTextEditor`: `$EDITOR`/`$VISUAL`, the default `text/plain`
/// application, a known editor on `$PATH`, or `nano`.
pub fn detect_text_editor() -> String {
    let from_env = ["EDITOR", "VISUAL"]
        .iter()
        .find_map(|v| env::var(v).ok().filter(|e| !e.is_empty()))
        .and_then(|e| {
            if e.ends_with(".desktop") {
                exec_from_desktop_file(&e)
            } else {
                Some(e)
            }
        });
    from_env
        .or_else(|| {
            let out = Command::new("xdg-mime")
                .args(["query", "default", "text/plain"])
                .output()
                .ok()?;
            let desktop = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (!desktop.is_empty())
                .then(|| exec_from_desktop_file(&desktop))
                .flatten()
        })
        .or_else(|| {
            [
                "gedit", "kate", "xed", "mousepad", "code", "subl", "nano", "vim",
            ]
            .iter()
            .find(|e| find_executable(e).is_some())
            .map(|e| e.to_string())
        })
        .unwrap_or_else(|| "nano".into())
}

/// Opens `path` in `editor` (a command line, or a `.desktop` file name) from the settings,
/// or the detected editor.
pub fn launch_in_text_editor(editor: Option<&str>, path: &Path) -> Result<()> {
    let mut command = editor
        .filter(|e| !e.is_empty())
        .map(str::to_string)
        .unwrap_or_else(detect_text_editor);
    if command.ends_with(".desktop") {
        command = exec_from_desktop_file(&command).unwrap_or_default();
    }
    let mut parts = command.split_whitespace().map(str::to_string);
    let program = parts
        .next()
        .ok_or_else(|| Error::new("Failed to open desktop file."))?;
    let mut args: Vec<String> = parts.collect();
    args.push(path.to_string_lossy().into_owned());
    spawn_detached(&program, &args).map_err(|_| {
        Error::new(format!(
            "Failed to launch editor: {program} {}",
            args.join(" ")
        ))
    })
}

/// Opens `path`'s folder in the file manager (`Qt.openUrlExternally`).
pub fn open_containing_folder(path: &Path) -> Result<()> {
    let folder = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("/"));
    spawn_detached("xdg-open", &[folder.to_string_lossy().into_owned()])
        .map_err(|e| Error::new(format!("Failed to open {}: {e}", folder.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_arguments() {
        assert_eq!(
            terminal_args("/usr/bin/konsole", "/bin/zsh", "/a/b.appimage").unwrap(),
            ["-e", "/bin/zsh", "-c", "'/a/b.appimage'; exec /bin/zsh"]
        );
        assert_eq!(
            terminal_args("gnome-terminal", "/bin/bash", "/a/b.appimage").unwrap()[0],
            "--"
        );
        assert!(terminal_args("/usr/bin/cool-term", "/bin/sh", "/x").is_none());
        // Quotes in the path don't break out of the shell string.
        assert_eq!(
            terminal_args("kitty", "/bin/sh", "/a/it's.appimage").unwrap()[3],
            r"'/a/it'\''s.appimage'; exec /bin/sh"
        );
    }

    #[test]
    fn desktop_file_exec() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("org.kde.kate.desktop"),
            "[Desktop Entry]\nName=Kate\nExec=kate -b %U\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("pct.desktop"),
            "[Desktop Entry]\nExec=ed --x=100%% %f\n",
        )
        .unwrap();
        let dirs = [PathBuf::from("/nonexistent"), dir.path().to_path_buf()];
        assert_eq!(
            exec_from_desktop_file_in("org.kde.kate.desktop", &dirs).as_deref(),
            Some("kate -b")
        );
        assert_eq!(
            exec_from_desktop_file_in("pct.desktop", &dirs).as_deref(),
            Some("ed --x=100%")
        );
        assert_eq!(exec_from_desktop_file_in("missing.desktop", &dirs), None);
    }

    #[test]
    fn spawns_detached() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("ran");
        let script = format!("echo \"pgid=$(ps -o pgid= $$)\" > '{}'", out.display());
        spawn_detached("sh", &["-c".into(), script]).unwrap();
        for _ in 0..100 {
            if out.exists() && !std::fs::read_to_string(&out).unwrap().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let text = std::fs::read_to_string(&out).unwrap();
        // Its own process group, not ours.
        let own = unsafe { libc::getpgrp() };
        assert!(
            !text.trim().ends_with(&format!(" {own}")) && text.starts_with("pgid="),
            "{text}"
        );
        assert!(spawn_detached("/nonexistent/program", &[]).is_err());
    }

    #[test]
    fn executables() {
        assert!(find_executable("sh").is_some());
        assert!(find_executable("/bin/sh").is_some());
        assert!(find_executable("/etc/hostname").is_none());
        assert!(find_executable("definitely-not-a-program-xyz").is_none());
        assert!(find_executable("").is_none());
    }
}
