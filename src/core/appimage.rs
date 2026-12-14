//! Looking at a single AppImage file: type check, checksums, executable bit, and mounting it
//! (or extracting it when it can't be mounted) to read its desktop file and icon.
//!
//! Port of the corresponding parts of `AppImageUtil`. Qt drove the mount through an event
//! loop and signals; here [`Mount::open`] blocks (run it on a worker thread in the GUI) and
//! returns a guard whose `Drop` unmounts or deletes the extracted files, on every path.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::desktop::DesktopEntry;
use super::error::{Error, Result};

/// How long to wait for `--appimage-mount` to print its mount point before extracting instead.
pub const MOUNT_TIMEOUT: Duration = Duration::from_secs(15);

// ----------------- File checks -----------------

/// A type 2 AppImage is an ELF binary with `AI\x02` at offset 8. Checking the ELF magic too
/// rejects HTML error pages, zips, etc.
pub fn is_type2(path: &Path) -> Result<bool> {
    let mut file = File::open(path)
        .map_err(|_| Error::new(format!("Failed to open file: {}", path.display())))?;
    let mut header = [0u8; 11];
    Ok(file.read_exact(&mut header).is_ok()
        && header.starts_with(b"\x7fELF")
        && &header[8..11] == b"AI\x02")
}

/// Lowercase hex SHA-256 of the file.
pub fn sha256_hex(path: &Path) -> Result<String> {
    hash_file::<Sha256>(path)
}

fn hash_file<D: Digest>(path: &Path) -> Result<String> {
    let mut file = File::open(path)
        .map_err(|_| Error::new(format!("Failed to open file: {}", path.display())))?;
    let mut hasher = D::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => {
                return Err(Error::new(format!(
                    "Failed to read file for hashing: {}",
                    path.display()
                )));
            }
        }
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Whether the current user may execute the file (`QFileInfo::isExecutable`).
pub fn is_executable(path: &Path) -> bool {
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated string that outlives the call.
    unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
}

/// Adds execute permission for user, group and others.
pub fn make_executable(path: &Path) -> Result<()> {
    let meta = fs::metadata(path)
        .map_err(|_| Error::new(format!("File does not exist: {}", path.display())))?;
    let mut perms = meta.permissions();
    perms.set_mode(perms.mode() | 0o111);
    fs::set_permissions(path, perms).map_err(|_| {
        Error::new(format!(
            "Failed to set executable permissions for: {}",
            path.display()
        ))
    })
}

/// Strips variables that would leak this launcher's own AppImage environment into a child
/// AppImage (and change how its runtime behaves).
pub fn clean_child_env(cmd: &mut Command) -> &mut Command {
    for key in [
        "APPIMAGE",
        "APPDIR",
        "ARGV0",
        "OWD",
        "LD_LIBRARY_PATH",
        "LD_PRELOAD",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

/// `QFileInfo::completeBaseName`: the file name up to its last `.`.
pub fn complete_base_name(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match name.rfind('.') {
        Some(i) => name[..i].to_string(),
        None => name,
    }
}

// ----------------- Mounting -----------------

/// A mounted (FUSE) or extracted AppImage. Dropping it unmounts / deletes the files.
#[derive(Debug)]
pub struct Mount {
    root: PathBuf,
    kind: MountKind,
}

#[derive(Debug)]
enum MountKind {
    /// `--appimage-mount` keeps running while mounted; stopping it unmounts.
    Fuse(Child),
    /// `--appimage-extract` into a temporary directory (deleted on drop).
    Extracted(#[allow(dead_code)] tempfile::TempDir),
    /// A plain directory, for tests.
    #[cfg(test)]
    Dir,
}

impl Mount {
    /// Mounts the AppImage with `--appimage-mount`. If that fails (commonly: no FUSE) or prints
    /// no mount point within `timeout`, extracts it with `--appimage-extract` instead.
    pub fn open(appimage: &Path, timeout: Duration) -> Result<Mount> {
        if !is_executable(appimage) {
            return Err(Error::new(format!(
                "File is not executable: {}",
                appimage.display()
            )));
        }
        match try_fuse_mount(appimage, timeout) {
            Some(mount) => Ok(mount),
            None => extract(appimage),
        }
    }

    /// Treat a plain directory as a mounted image (tests only).
    #[cfg(test)]
    pub(crate) fn from_dir(root: &Path) -> Self {
        Mount {
            root: root.to_path_buf(),
            kind: MountKind::Dir,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The AppImage's own `.desktop` file (in its root folder). A FUSE mount can take a moment
    /// to show its contents, so this polls for up to ~5 s.
    pub fn desktop_path(&self) -> Option<PathBuf> {
        let attempts = if matches!(self.kind, MountKind::Fuse(_)) {
            100
        } else {
            1
        };
        for i in 0..attempts {
            let found = sorted_entries(&self.root)
                .into_iter()
                .find(|p| !is_hidden(p) && has_extension(p, &["desktop"]) && p.is_file());
            if found.is_some() {
                return found;
            }
            if i + 1 < attempts {
                thread::sleep(Duration::from_millis(50));
            }
        }
        None
    }

    /// The best icon for the AppImage: the desktop file's `Icon=` looked up in the hicolor
    /// folders (largest first) and pixmaps, then as a path in the image, then `.DirIcon`.
    pub fn icon_path(&self) -> Option<PathBuf> {
        let icon_name = self
            .desktop_path()
            .and_then(|d| DesktopEntry::read(&d).ok())
            .map(|e| e.get("Icon").to_string())
            .unwrap_or_default();

        if !icon_name.is_empty() {
            const EXTS: [&str; 4] = ["png", "svg", "xpm", "ico"];
            let share = self.root.join("usr/share");
            let dirs = [
                "scalable", "512x512", "256x256", "192x192", "128x128", "96x96", "64x64",
            ]
            .iter()
            .map(|size| share.join("icons/hicolor").join(size))
            .chain([share.join("pixmaps")]);

            for dir in dirs {
                if let Some(found) = find_icon(&dir, &icon_name, &EXTS) {
                    return Some(found);
                }
            }
            // A path relative to the image root, with an extension added.
            let root = self.root.to_string_lossy();
            for ext in EXTS {
                let candidate = PathBuf::from(format!("{root}/{icon_name}.{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }

        let dir_icon = self.root.join(".DirIcon");
        if !dir_icon.exists() {
            return None;
        }
        match fs::read_link(&dir_icon) {
            Err(_) => Some(dir_icon), // not a symlink
            Ok(target) => {
                let target = self.root.join(target); // absolute targets replace the root
                target.exists().then_some(target)
            }
        }
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        let MountKind::Fuse(child) = &mut self.kind else {
            return; // TempDir deletes itself
        };
        terminate(child);

        // Stopping the runtime normally unmounts; only shell out if it didn't.
        for (program, args) in [
            ("fusermount", &["-u"][..]),
            ("fusermount3", &["-u"]),
            ("umount", &[]),
        ] {
            if dir_is_empty(&self.root) {
                break;
            }
            if let Ok(mut p) = Command::new(program)
                .args(args)
                .arg(&self.root)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                && !wait_timeout(&mut p, Duration::from_secs(3))
            {
                let _ = p.kill();
                let _ = p.wait();
            }
        }
        // Only removes an empty directory, so a still-mounted image is never touched.
        let _ = fs::remove_dir(&self.root);
    }
}

/// Starts `--appimage-mount` and waits for it to print its mount point (the last complete
/// output line that is an absolute path to a directory, or named like the runtime's
/// `.mount_*` folders). `None` if the process ends first or `timeout` passes.
fn try_fuse_mount(appimage: &Path, timeout: Duration) -> Option<Mount> {
    let (reader, writer) = io::pipe().ok()?;
    let mut cmd = Command::new(appimage);
    cmd.arg("--appimage-mount")
        .stdin(Stdio::null())
        .stdout(writer.try_clone().ok()?)
        .stderr(writer);
    clean_child_env(&mut cmd);
    let child = cmd.spawn();
    drop(cmd); // closes our copies of the pipe's write end, so EOF arrives when the child exits
    let mut child = child.ok()?;

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        let mut reader = reader;
        let mut buf = [0u8; 4096];
        // Keep draining after the receiver is gone so the runtime never blocks on a full pipe.
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            let _ = tx.send(buf[..n].to_vec());
        }
    });

    let deadline = Instant::now() + timeout;
    let mut output = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(chunk) => {
                output.extend_from_slice(&chunk);
                if let Some(root) = find_mount_point(&output) {
                    return Some(Mount {
                        root,
                        kind: MountKind::Fuse(child),
                    });
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                // Ended without mounting.
                let _ = child.wait();
                return None;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Clean up as for an unmount (the runtime may have mounted silently).
                drop(Mount {
                    root: PathBuf::new(),
                    kind: MountKind::Fuse(child),
                });
                return None;
            }
        }
    }
}

fn find_mount_point(output: &[u8]) -> Option<PathBuf> {
    // Only complete lines, so a half-received path is never accepted.
    let complete = &output[..output.iter().rposition(|&b| b == b'\n')?];
    String::from_utf8_lossy(complete)
        .split('\n')
        .rev()
        .map(str::trim)
        .filter(|l| l.starts_with('/'))
        .map(PathBuf::from)
        .find(|p| {
            p.is_dir()
                || p.file_name()
                    .is_some_and(|n| n.as_bytes().starts_with(b".mount_"))
        })
}

/// `--appimage-extract` into a new temporary directory; the image root is the folder it
/// creates there (`squashfs-root`).
fn extract(appimage: &Path) -> Result<Mount> {
    let temp = tempfile::Builder::new()
        .prefix("appimage-")
        .tempdir()
        .map_err(|e| Error::io("Failed to create temp directory", e))?;

    let mut cmd = Command::new(appimage);
    cmd.arg("--appimage-extract")
        .current_dir(temp.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    clean_child_env(&mut cmd);
    match cmd.status() {
        Ok(status) if status.success() => {}
        _ => return Err(Error::new("AppImage does not support mount or extract.")),
    }

    let root = sorted_entries(temp.path())
        .into_iter()
        .find(|p| p.is_dir() && !is_hidden(p))
        .unwrap_or_else(|| temp.path().to_path_buf());
    Ok(Mount {
        root,
        kind: MountKind::Extracted(temp),
    })
}

/// SIGTERM, up to 2 s to exit, then SIGKILL.
fn terminate(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    if let Ok(pid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: plain syscall on our own, not yet reaped, child process.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    if !wait_timeout(child, Duration::from_secs(2)) {
        let _ = child.kill();
        wait_timeout(child, Duration::from_secs(1));
    }
}

/// Polls until the child exits; false if it's still running after `timeout`.
fn wait_timeout(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return true,
            Ok(None) if Instant::now() >= deadline => return false,
            Ok(None) => thread::sleep(Duration::from_millis(20)),
        }
    }
}

// ----------------- Directory helpers -----------------

/// Directory entries sorted by name, ignoring case (QDir's default order).
fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    entries.sort_by_cached_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    entries
}

fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n.as_bytes().starts_with(b"."))
}

/// Name filters like `*.png` match case-insensitively in Qt.
fn has_extension(path: &Path, exts: &[&str]) -> bool {
    path.extension()
        .is_some_and(|e| exts.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

fn dir_is_empty(dir: &Path) -> bool {
    fs::read_dir(dir).map_or(true, |mut rd| rd.next().is_none())
}

/// Depth-first search of `dir` for a regular file (not a symlink) with an icon extension whose
/// name is `icon_name`, either with or without the extension. Reverse-DNS names such as
/// `org.foo.App` are why both are checked.
fn find_icon(dir: &Path, icon_name: &str, exts: &[&str]) -> Option<PathBuf> {
    for path in sorted_entries(dir) {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_hidden(&path) || meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if let Some(found) = find_icon(&path, icon_name, exts) {
                return Some(found);
            }
        } else if meta.is_file()
            && has_extension(&path, exts)
            && (complete_base_name(&path) == icon_name
                || path.file_name().is_some_and(|n| n == icon_name))
        {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn write(path: &Path, contents: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn type2_detection() {
        let dir = tempfile::tempdir().unwrap();
        let ok = dir.path().join("ok");
        write(&ok, b"\x7fELF\x02\x01\x01\x00AI\x02rest-of-file");
        let type1 = dir.path().join("type1");
        write(&type1, b"\x7fELF\x02\x01\x01\x00AI\x01rest");
        let html = dir.path().join("html");
        write(&html, b"<!DOCTYPE html><html>");
        let short = dir.path().join("short");
        write(&short, b"\x7fELF");

        assert_eq!(is_type2(&ok), Ok(true));
        assert_eq!(is_type2(&type1), Ok(false));
        assert_eq!(is_type2(&html), Ok(false));
        assert_eq!(is_type2(&short), Ok(false));
        assert!(is_type2(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn checksums() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("f");
        write(&f, b"hello\n");
        assert_eq!(
            sha256_hex(&f).unwrap(),
            "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03"
        );
    }

    #[test]
    fn executable_bit() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("app.AppImage");
        write(&f, b"x");
        fs::set_permissions(&f, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_executable(&f));
        make_executable(&f).unwrap();
        assert!(is_executable(&f));
        assert_eq!(
            fs::metadata(&f).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert!(make_executable(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn not_executable_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("app.AppImage");
        write(&f, b"x");
        fs::set_permissions(&f, fs::Permissions::from_mode(0o644)).unwrap();
        let err = Mount::open(&f, Duration::from_secs(1)).unwrap_err();
        assert!(err.0.starts_with("File is not executable"));
    }

    #[test]
    fn base_names() {
        assert_eq!(complete_base_name(Path::new("/a/xemu.appimage")), "xemu");
        assert_eq!(
            complete_base_name(Path::new("/a/org.foo.App.png")),
            "org.foo.App"
        );
        assert_eq!(complete_base_name(Path::new("/a/noext")), "noext");
    }

    #[test]
    fn mount_point_parsing() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().display();
        assert_eq!(
            find_mount_point(format!("{d}\n").as_bytes()),
            Some(dir.path().to_path_buf())
        );
        assert_eq!(find_mount_point(format!("{d}").as_bytes()), None); // incomplete line
        assert_eq!(find_mount_point(b"warning: something\n"), None);
        // Not created yet, but named like a runtime mount point.
        assert_eq!(
            find_mount_point(b"noise\n/tmp/.mount_xemuAbC123\n"),
            Some(PathBuf::from("/tmp/.mount_xemuAbC123"))
        );
        assert_eq!(find_mount_point(b"/does/not/exist\n"), None);
    }

    #[test]
    fn desktop_and_icon_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            &root.join("org.example.App.desktop"),
            b"[Desktop Entry]\nName=App\nIcon=org.example.App\n",
        );
        write(
            &root.join(".hidden.desktop"),
            b"[Desktop Entry]\nName=Hidden\n",
        );
        // 256x256 wins over 64x64; the symlink and wrong names are skipped.
        write(
            &root.join("usr/share/icons/hicolor/64x64/apps/org.example.App.png"),
            b"64",
        );
        write(
            &root.join("usr/share/icons/hicolor/256x256/apps/org.example.App.png"),
            b"256",
        );
        write(
            &root.join("usr/share/icons/hicolor/256x256/apps/other.png"),
            b"x",
        );

        let m = Mount::from_dir(root);
        assert_eq!(m.desktop_path(), Some(root.join("org.example.App.desktop")));
        assert_eq!(
            m.icon_path(),
            Some(root.join("usr/share/icons/hicolor/256x256/apps/org.example.App.png"))
        );
    }

    #[test]
    fn icon_fallbacks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("app.desktop"), b"[Desktop Entry]\nIcon=myicon\n");

        // Symlinked files in the icon folders don't count.
        write(&root.join("real.png"), b"x");
        fs::create_dir_all(root.join("usr/share/pixmaps")).unwrap();
        symlink(
            root.join("real.png"),
            root.join("usr/share/pixmaps/myicon.png"),
        )
        .unwrap();
        let m = Mount::from_dir(root);
        assert_eq!(m.icon_path(), None);

        // Relative to the root, extension added.
        write(&root.join("myicon.svg"), b"<svg/>");
        assert_eq!(m.icon_path(), Some(root.join("myicon.svg")));
        fs::remove_file(root.join("myicon.svg")).unwrap();

        // .DirIcon symlink (relative target).
        symlink("real.png", root.join(".DirIcon")).unwrap();
        assert_eq!(m.icon_path(), Some(root.join("real.png")));
        fs::remove_file(root.join(".DirIcon")).unwrap();

        // .DirIcon as a plain file.
        write(&root.join(".DirIcon"), b"png");
        assert_eq!(m.icon_path(), Some(root.join(".DirIcon")));
    }

    /// A fake AppImage (shell script) whose runtime can't mount: falls back to extraction, and
    /// the extracted files are deleted when the mount is dropped.
    #[test]
    fn falls_back_to_extract() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake.AppImage");
        write(
            &script,
            b"#!/bin/sh\nif [ \"$1\" = --appimage-extract ]; then\n  mkdir -p squashfs-root\n  \
              printf '[Desktop Entry]\\nName=Fake\\n' > squashfs-root/fake.desktop\n  exit 0\nfi\n\
              echo 'fuse: device not found' >&2\nexit 1\n",
        );
        make_executable(&script).unwrap();

        let mount = Mount::open(&script, Duration::from_secs(5)).unwrap();
        assert!(matches!(mount.kind, MountKind::Extracted(_)));
        assert!(mount.root().ends_with("squashfs-root"));
        let desktop = mount.desktop_path().unwrap();
        assert_eq!(DesktopEntry::read(&desktop).unwrap().get("Name"), "Fake");
        let root = mount.root().to_path_buf();
        drop(mount);
        assert!(!root.exists());
    }

    /// A fake runtime that "mounts" (prints a directory, then waits): stopping it on drop works.
    #[test]
    fn fuse_style_mount_is_stopped_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let mnt = dir.path().join("mnt");
        fs::create_dir(&mnt).unwrap();
        let script = dir.path().join("fake.AppImage");
        write(
            &script,
            format!("#!/bin/sh\necho {}\nexec sleep 30\n", mnt.display()).as_bytes(),
        );
        make_executable(&script).unwrap();

        let mount = Mount::open(&script, Duration::from_secs(5)).unwrap();
        assert_eq!(mount.root(), mnt);
        let started = Instant::now();
        drop(mount);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "SIGTERM should stop it promptly"
        );
        assert!(!mnt.exists(), "empty mount dir is removed");
    }

    /// Real AppImage, forced down the extraction path (zero mount timeout):
    /// `BAL_TEST_APPIMAGE=/path/to/copy.AppImage cargo test -- --ignored real_appimage`
    #[test]
    #[ignore]
    fn real_appimage_extract_fallback() {
        let path =
            PathBuf::from(std::env::var("BAL_TEST_APPIMAGE").expect("set BAL_TEST_APPIMAGE"));
        let mount = Mount::open(&path, Duration::ZERO).unwrap();
        assert!(matches!(mount.kind, MountKind::Extracted(_)));
        let desktop = mount.desktop_path().expect("desktop file");
        let icon = mount.icon_path().expect("icon");
        println!(
            "root {:?}\ndesktop {desktop:?}\nicon {icon:?}",
            mount.root()
        );
        let temp = mount.root().parent().unwrap().to_path_buf();
        drop(mount);
        assert!(!temp.exists(), "extracted files are deleted");
    }

    #[test]
    fn extract_failure_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("broken.AppImage");
        write(&script, b"#!/bin/sh\nexit 1\n");
        make_executable(&script).unwrap();
        assert_eq!(
            Mount::open(&script, Duration::from_secs(5)).unwrap_err().0,
            "AppImage does not support mount or extract."
        );
    }
}
