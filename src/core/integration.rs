//! Desktop integration: reading an AppImage's metadata, registering it (moving/copying it into
//! the applications folder and writing a `.desktop` file and icon), unregistering it, and
//! listing what's registered. Port of the integration half of `AppImageUtil`.
//!
//! The `*_in` functions take the folders explicitly so they can be tested; the public ones
//! use the configured applications folder and `~/.local/share/applications`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::appimage::{self, MOUNT_TIMEOUT, Mount};
use super::desktop::{self, BAL, DesktopEntry};
use super::error::{Error, Result};
use super::settings::{FileOperation, Settings};
use super::updater::UpdaterSettings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataAction {
    Default,
    /// About to register: ignore any existing integration and read the image's own files.
    Register,
    Unregister,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppImageMetadata {
    pub name: String,
    pub version: String,
    pub comment: String,
    /// AppImage type (only 2 is supported).
    pub kind: u8,
    /// SHA-256, only filled for AppImages that can't be looked inside (not executable).
    pub checksum: String,
    pub categories: String,
    pub path: PathBuf,
    /// The integrating `.desktop` file; `None` if not integrated.
    pub desktop_file_path: Option<PathBuf>,
    /// The desktop file carries `X-AppImage-BAL=true` (ours, not one the app made itself).
    pub internal_integration: bool,
    pub icon_path: String,
    /// The image's own desktop file contents (only read when registering).
    pub mounted_desktop_contents: String,
    pub executable: bool,
    pub updater: UpdaterSettings,
    pub update_current_version: String,
    pub update_current_date: String,
    /// Problems that didn't stop reading the metadata (Qt reported them and carried on).
    pub warnings: Vec<String>,
}

impl AppImageMetadata {
    /// The version to show and compare: the last installed update's version, else the app's.
    pub fn current_version(&self) -> &str {
        if self.update_current_version.is_empty() {
            &self.version
        } else {
            &self.update_current_version
        }
    }

    /// `parseDesktopPathForMetadata`.
    fn apply_desktop_entry(&mut self, entry: &DesktopEntry) {
        self.name = entry.get("Name").into();
        self.version = entry.get(desktop::APPIMAGE_VERSION).into();
        self.comment = entry.get("Comment").into();
        self.categories = entry.get("Categories").into();
        self.icon_path = entry.get("Icon").into();
        self.internal_integration = entry.has_bal_marker();
        let (updater, error) = entry.updater_settings();
        self.updater = updater;
        self.warnings.extend(error);
        self.update_current_version = entry.get(desktop::UPDATE_CURRENT_VERSION).into();
        self.update_current_date = entry.get(desktop::UPDATE_CURRENT_DATE).into();
    }
}

// ----------------- Desktop file lookup -----------------

/// Where desktop files are searched for integrations.
pub fn search_paths() -> Vec<PathBuf> {
    vec![
        PathBuf::from("/usr/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
        local_integration_path(),
    ]
}

/// Where this app writes desktop files.
pub fn local_integration_path() -> PathBuf {
    home_dir().join(".local/share/applications")
}

fn home_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// The desktop file that integrates `appimage` (its first `Exec=` line runs it), or `None`.
/// A file carrying our `X-AppImage-BAL` marker wins; a foreign one (e.g. installed by the
/// AppImage itself) is only used when there is no marked file.
pub fn integrated_desktop_path(appimage: &Path) -> Option<PathBuf> {
    integrated_desktop_path_in(&search_paths(), appimage)
}

fn integrated_desktop_path_in(dirs: &[PathBuf], appimage: &Path) -> Option<PathBuf> {
    let target = appimage.to_string_lossy();
    let mut fallback = None;
    for (desktop_file, exec) in desktop_exec_lines(dirs) {
        if !split_command(&exec).iter().any(|part| *part == target) {
            continue;
        }
        if DesktopEntry::read(&desktop_file).is_ok_and(|e| e.has_bal_marker()) {
            return Some(desktop_file);
        }
        fallback.get_or_insert(desktop_file);
    }
    fallback
}

/// `(desktop file, command after "Exec=")` for the first `Exec=` line of every `.desktop` file
/// in `dirs`, in QDir order (by name, ignoring case; hidden files skipped).
pub(crate) fn desktop_exec_lines(dirs: &[PathBuf]) -> impl Iterator<Item = (PathBuf, String)> {
    dirs.iter().flat_map(|dir| {
        let mut files: Vec<PathBuf> = fs::read_dir(dir)
            .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
            .unwrap_or_default();
        files.retain(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            !name.starts_with('.') && name.to_lowercase().ends_with(".desktop") && p.is_file()
        });
        files.sort_by_cached_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
        files.into_iter().filter_map(|file| {
            let text = desktop::read_text(&file).ok()?;
            let exec = text
                .lines()
                .map(str::trim)
                .find_map(|l| l.strip_prefix("Exec="))?
                .to_string();
            Some((file, exec))
        })
    })
}

/// `QProcess::splitCommand`: splits on whitespace; double quotes group words, and three
/// consecutive quotes stand for a literal quote.
pub fn split_command(command: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote_count = 0;
    let mut in_quote = false;

    for c in command.chars() {
        if c == '"' {
            quote_count += 1;
            if quote_count == 3 {
                quote_count = 0;
                current.push(c);
            }
            continue;
        }
        if quote_count != 0 {
            if quote_count == 1 {
                in_quote = !in_quote;
            }
            quote_count = 0;
        }
        if !in_quote && c.is_whitespace() {
            if !current.is_empty() {
                args.push(std::mem::take(&mut current));
            }
        } else {
            current.push(c);
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

// ----------------- Metadata -----------------

/// `AppImageUtil::metadata`. Mounts the AppImage when it isn't integrated (and is executable).
pub fn read_metadata(appimage: &Path, action: MetadataAction) -> Result<AppImageMetadata> {
    read_metadata_with(appimage, action, &mut None)
}

/// As [`read_metadata`], reusing (or leaving behind, for the caller to use next) a mount.
/// Keep the mount alive while using `icon_path`: for an image that isn't integrated, it
/// points inside the mount.
pub fn read_metadata_with(
    appimage: &Path,
    action: MetadataAction,
    mount: &mut Option<Mount>,
) -> Result<AppImageMetadata> {
    read_metadata_in(appimage, action, mount, &search_paths())
}

fn read_metadata_in(
    appimage: &Path,
    action: MetadataAction,
    mount: &mut Option<Mount>,
    desktop_dirs: &[PathBuf],
) -> Result<AppImageMetadata> {
    if !appimage::is_type2(appimage)? {
        return Err(Error::new("Invalid/unsupported appimage type"));
    }

    let mut md = AppImageMetadata {
        path: appimage.to_path_buf(),
        kind: 2,
        executable: appimage::is_executable(appimage),
        ..Default::default()
    };

    let registering = action == MetadataAction::Register;
    let integrated = if registering {
        None
    } else {
        integrated_desktop_path_in(desktop_dirs, appimage)
    };

    if let Some(desktop_file) = integrated {
        md.apply_desktop_entry(&DesktopEntry::read(&desktop_file).unwrap_or_default());
        md.desktop_file_path = Some(desktop_file);
    } else if registering || (md.executable && action == MetadataAction::Default) {
        if mount.is_none() {
            match Mount::open(appimage, MOUNT_TIMEOUT) {
                Ok(m) => *mount = Some(m),
                Err(e) => md.warnings.push(e.0), // Qt reported it and returned what it had
            }
        }
        if let Some(m) = mount.as_ref()
            && let Some(desktop_file) = m.desktop_path()
        {
            let text = desktop::read_text(&desktop_file).unwrap_or_default();
            md.apply_desktop_entry(&DesktopEntry::parse(&text));
            if registering {
                md.mounted_desktop_contents = text;
            }
            md.icon_path = m
                .icon_path()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
    } else {
        // Can't look inside: use the file name and a checksum.
        md.name = appimage::complete_base_name(appimage);
        md.checksum = appimage::sha256_hex(appimage).unwrap_or_else(|e| {
            md.warnings.push(e.0);
            String::new()
        });
    }

    Ok(md)
}

// ----------------- Register -----------------

/// Where registration puts things.
#[derive(Debug, Clone)]
pub struct Targets {
    /// The applications folder AppImages are moved/copied into.
    pub apps_dir: PathBuf,
    pub file_operation: FileOperation,
    /// Where the `.desktop` file is written.
    pub desktop_dir: PathBuf,
}

impl Targets {
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            apps_dir: settings.app_image_location.clone(),
            file_operation: settings.file_operation,
            desktop_dir: local_integration_path(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    /// Where the AppImage is now.
    pub appimage_path: PathBuf,
    pub desktop_path: PathBuf,
    /// Problems that didn't stop the registration (e.g. the icon couldn't be copied).
    pub warnings: Vec<String>,
}

/// `AppImageUtil::registerAppImage`: moves (or copies) the AppImage into the applications
/// folder as `<name>.appimage`, copies its icon to `.icons/` next to it, and writes
/// `~/.local/share/applications/<name>.desktop` from the image's own desktop file.
pub fn register(appimage: &Path, settings: &Settings) -> Result<Registration> {
    register_in(appimage, &Targets::from_settings(settings), &mut None)
}

/// As [`register`], into `targets`, reusing `mount` if the image is already mounted.
pub fn register_in(
    appimage: &Path,
    targets: &Targets,
    mount: &mut Option<Mount>,
) -> Result<Registration> {
    // Read everything before moving/copying the file, so a failure leaves it untouched.
    let md = read_metadata_in(appimage, MetadataAction::Register, mount, &[])?;
    if md.mounted_desktop_contents.is_empty() {
        // The mount error, if there was one, says more than Qt's generic message.
        let message = md.warnings.first().map_or(
            "Could not read the desktop entry inside the AppImage.",
            String::as_str,
        );
        return Err(Error::new(message));
    }
    let mut warnings = md.warnings.clone();

    let new_path = place_appimage(appimage, &md.name, targets)
        .ok_or_else(|| Error::new("Failed to move/copy appimage."))?;
    let base_name = appimage::complete_base_name(&new_path);
    let new_path_str = new_path.to_string_lossy().into_owned();

    // Copy the icon (md.icon_path points inside the mounted image).
    let mut new_icon = String::new();
    if !md.icon_path.is_empty() {
        let suffix = suffix(Path::new(&md.icon_path));
        let file_name = if suffix.is_empty() {
            base_name.clone()
        } else {
            format!("{base_name}.{suffix}")
        };
        let icon_dir = targets.apps_dir.join(".icons");
        let target = icon_dir.join(file_name);
        let _ = fs::create_dir_all(&icon_dir);
        let _ = fs::remove_file(&target);
        match fs::copy(&md.icon_path, &target) {
            Ok(_) => new_icon = target.to_string_lossy().replace('"', ""),
            Err(_) => warnings.push("Failed to create icon".into()),
        }
    }

    // Point Exec/TryExec/Icon at the new files.
    let mut content = md
        .mounted_desktop_contents
        .split('\n')
        .map(|line| {
            if line.starts_with("Exec=") {
                desktop::parse_exec_line(line, &new_path_str)
            } else if line.starts_with("TryExec=") {
                format!("TryExec={new_path_str}") // a plain path, never quoted
            } else if !new_icon.is_empty() && line.starts_with("Icon=") {
                format!("Icon={new_icon}")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if !content.ends_with('\n') {
        content.push('\n');
    }

    // The marker goes inside [Desktop Entry] (replacing one the image already has).
    desktop::update_desktop_key(&mut content, &format!("{BAL}=true"), BAL, "");
    // Store the version so listing doesn't have to hash the AppImage every time.
    if !md.version.is_empty() {
        desktop::update_desktop_key(&mut content, "", desktop::APPIMAGE_VERSION, &md.version);
    }

    let desktop_path = targets.desktop_dir.join(format!("{base_name}.desktop"));
    write_atomic(&desktop_path, &content)
        .map_err(|e| Error::io("Failed to write desktop entry", e))?;

    Ok(Registration {
        appimage_path: new_path,
        desktop_path,
        warnings,
    })
}

/// `handleIntegrationFileOperation`: `<apps_dir>/<name>.appimage` (lowercased, spaces → `-`,
/// characters invalid in file names → `_`), or `name(1).appimage` etc. if taken. `None` if the
/// move/copy failed.
fn place_appimage(source: &Path, name: &str, targets: &Targets) -> Option<PathBuf> {
    if !source.exists() {
        return None;
    }
    let mut app_name: String = name
        .replace(' ', "-")
        .chars()
        .map(|c| if r#"/\:*?"<>|"#.contains(c) { '_' } else { c })
        .collect();
    if app_name.is_empty() {
        app_name = base_name(source);
    }

    let wanted = targets
        .apps_dir
        .join(format!("{}.appimage", app_name.trim().to_lowercase()));
    if source == wanted {
        return Some(wanted);
    }
    let new_path = next_available_filename(&wanted);
    fs::create_dir_all(&targets.apps_dir).ok()?;

    let ok = match targets.file_operation {
        // Like QFile::rename: falls back to copy + remove (e.g. across filesystems).
        FileOperation::Move => {
            fs::rename(source, &new_path).is_ok()
                || (fs::copy(source, &new_path).is_ok() && fs::remove_file(source).is_ok())
        }
        FileOperation::Copy => fs::copy(source, &new_path).is_ok(),
    };
    ok.then_some(new_path)
}

/// `findNextAvailableFilename`: `name.ext`, then `name(1).ext`, `name(2).ext`, ...
fn next_available_filename(path: &Path) -> PathBuf {
    let dir = path.parent().unwrap_or(Path::new(""));
    let base = appimage::complete_base_name(path);
    let ext = suffix(path);
    let mut candidate = path.to_path_buf();
    let mut counter = 1;
    while candidate.exists() {
        let name = if ext.is_empty() {
            format!("{base}({counter})")
        } else {
            format!("{base}({counter}).{ext}")
        };
        candidate = dir.join(name);
        counter += 1;
    }
    candidate
}

/// `QFileInfo::suffix`: the part after the last `.` of the file name.
fn suffix(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    name.rfind('.')
        .map(|i| name[i + 1..].to_string())
        .unwrap_or_default()
}

/// `QFileInfo::baseName`: the file name up to its first `.`.
fn base_name(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    name.split('.').next().unwrap_or_default().to_string()
}

/// Write to a temporary file next to `path`, then rename over it (like `QSaveFile`).
pub(crate) fn write_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, contents)?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

// ----------------- Unregister -----------------

/// `AppImageUtil::unregisterAppImage`: removes the icon and the `.desktop` file, and the
/// AppImage itself if `delete_appimage`. Files that are already gone are skipped.
pub fn unregister(appimage: &Path, delete_appimage: bool) -> Result<()> {
    unregister_in(appimage, delete_appimage, &search_paths())
}

fn unregister_in(appimage: &Path, delete_appimage: bool, desktop_dirs: &[PathBuf]) -> Result<()> {
    if !appimage.exists() {
        return Err(Error::new(format!(
            "Source file does not exist: {}",
            appimage.display()
        )));
    }
    let md = read_metadata_in(
        appimage,
        MetadataAction::Unregister,
        &mut None,
        desktop_dirs,
    )?;

    remove_file_if_exists(Path::new(&md.icon_path), "icon file")?;
    if let Some(desktop_file) = &md.desktop_file_path {
        remove_file_if_exists(desktop_file, "desktop file")?;
    }
    if delete_appimage {
        remove_file_if_exists(&md.path, "AppImage file")?;
    }
    Ok(())
}

fn remove_file_if_exists(path: &Path, label: &str) -> Result<()> {
    if path.as_os_str().is_empty() || !path.exists() {
        return Ok(()); // Qt only logged a warning
    }
    fs::remove_file(path)
        .map_err(|_| Error::new(format!("Failed to remove {label}: {}", path.display())))
}

// ----------------- Listing -----------------

/// `AppImageUtil::getRegisteredList`: the AppImages in the applications folder that a desktop
/// file runs, with metadata from that desktop file. Sorted by file name.
pub fn registered_list(apps_dir: &Path) -> Vec<AppImageMetadata> {
    registered_list_in(apps_dir, &search_paths())
}

fn registered_list_in(apps_dir: &Path, desktop_dirs: &[PathBuf]) -> Vec<AppImageMetadata> {
    // Scan the desktop folders once. A file with our marker wins over foreign ones referencing
    // the same path, and once a path maps to a marked file it isn't looked at again.
    let mut desktop_by_exec: HashMap<String, PathBuf> = HashMap::new();
    let mut marked_paths: HashSet<String> = HashSet::new();
    for (desktop_file, exec) in desktop_exec_lines(desktop_dirs) {
        let mut marked: Option<bool> = None; // read the file at most once, and only if needed
        for part in split_command(&exec) {
            if !part.starts_with('/') || marked_paths.contains(&part) {
                continue;
            }
            let is_marked = *marked.get_or_insert_with(|| {
                DesktopEntry::read(&desktop_file).is_ok_and(|e| e.has_bal_marker())
            });
            if is_marked {
                desktop_by_exec.insert(part.clone(), desktop_file.clone());
                marked_paths.insert(part);
            } else {
                desktop_by_exec
                    .entry(part)
                    .or_insert_with(|| desktop_file.clone());
            }
        }
    }

    let apps_dir = std::path::absolute(apps_dir).unwrap_or_else(|_| apps_dir.to_path_buf());
    let mut files: Vec<PathBuf> = fs::read_dir(&apps_dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    files.retain(|p| {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        // Regular files only (no symlinks), not hidden, "*.appimage" in any case.
        !name.starts_with('.')
            && name.ends_with(".appimage")
            && fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_file())
    });
    files.sort_by_cached_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));

    files
        .into_iter()
        .filter_map(|path| {
            let desktop_file = desktop_by_exec
                .get(path.to_string_lossy().as_ref())?
                .clone();
            let mut md = AppImageMetadata {
                kind: if appimage::is_type2(&path).unwrap_or(false) {
                    2
                } else {
                    1
                },
                // Qt left this false in the list; filled in here since it's cheap.
                executable: appimage::is_executable(&path),
                ..Default::default()
            };
            md.apply_desktop_entry(&DesktopEntry::read(&desktop_file).unwrap_or_default());
            md.path = path;
            md.desktop_file_path = Some(desktop_file);
            Some(md)
        })
        .collect()
}

// ----------------- Refresh -----------------

/// `AppImageUtil::saveUpdaterSettings`: replaces the updater keys of an integrated desktop
/// file (an empty `settings.kind` removes them). As in Qt, the stored current update version
/// and date are dropped too, on purpose: the new settings may match a different file with the
/// same version (e.g. after fixing a pattern that picked the wrong architecture), which should
/// be offered again.
pub fn save_updater_settings(desktop_path: &Path, settings: &UpdaterSettings) -> Result<()> {
    if !desktop_path.exists() {
        return Err(Error::new(format!(
            "Desktop file does not exist: {}",
            desktop_path.display()
        )));
    }
    let contents = desktop::read_text(desktop_path).map_err(|_| {
        Error::new(format!(
            "Cannot read desktop file: {}",
            desktop_path.display()
        ))
    })?;
    let updated = desktop::apply_updater_settings(&contents, &settings.kind, settings);
    write_atomic(desktop_path, &updated)
        .map_err(|e| Error::new(format!("Failed to save desktop file: {e}")))
}

/// `AppImageUtil::refreshDesktopFile`, run after an update: copies `Exec`, `Name`, `Comment`,
/// `Categories` and the version from the (new) AppImage's own desktop file into its integrated
/// one, replaces the icon, and records `update_version` / `update_date` if given. The user's
/// updater settings are kept. Mounting the image doubles as a check that it runs.
pub fn refresh_desktop_file(
    appimage: &Path,
    update_version: &str,
    update_date: &str,
) -> Result<()> {
    refresh_desktop_file_in(
        appimage,
        update_version,
        update_date,
        &search_paths(),
        &mut None,
    )
}

pub(crate) fn refresh_desktop_file_in(
    appimage: &Path,
    update_version: &str,
    update_date: &str,
    desktop_dirs: &[PathBuf],
    mount: &mut Option<Mount>,
) -> Result<()> {
    let desktop_path = integrated_desktop_path_in(desktop_dirs, appimage).ok_or_else(|| {
        Error::new(format!(
            "Failed to find integrated desktop file for: {}",
            appimage.display()
        ))
    })?;
    let current = desktop::read_text(&desktop_path).unwrap_or_default();
    let current_icon = DesktopEntry::parse(&current).get("Icon").to_string();

    if mount.is_none() {
        let opened = Mount::open(appimage, MOUNT_TIMEOUT).map_err(|e| {
            Error::new(format!(
                "Failed to mount AppImage: {} ({e})",
                appimage.display()
            ))
        })?;
        *mount = Some(opened);
    }
    let m = mount.as_ref().expect("mounted above");
    let mounted_desktop = m.desktop_path().ok_or_else(|| {
        Error::new(format!(
            "Failed to find mounted desktop file for: {}",
            appimage.display()
        ))
    })?;
    let mounted = desktop::read_text(&mounted_desktop).unwrap_or_default();

    // Replace the integrated icon with the new one (keeping its file name).
    if let Some(new_icon) = m.icon_path()
        && !current_icon.is_empty()
    {
        let _ = fs::remove_file(&current_icon);
        let _ = fs::copy(new_icon, &current_icon);
    }
    *mount = None; // unmount before writing, as Qt did

    // Without a version of its own the AppImage keeps the update version, if any (Qt fell
    // back to an MD5 hash of the file, shown as the version).
    let contents = desktop::refresh_contents(
        &current,
        &mounted,
        &appimage.to_string_lossy(),
        update_version,
        update_version,
        update_date,
    );
    write_atomic(&desktop_path, &contents)
        .map_err(|e| Error::io("Failed to save updated desktop file", e))
}

#[cfg(test)]
mod tests {
    #[test]
    fn saving_updater_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.desktop");
        fs::write(&path, "[Desktop Entry]\nName=App\nX-AppImage-BAL=true\nX-AppImage-BAL-UpdateType=static\nX-AppImage-BAL-UpdateCurrentVersion=v1\n").unwrap();
        let settings = UpdaterSettings {
            kind: "json".into(),
            url: "https://example.com/r".into(),
            ..Default::default()
        };
        save_updater_settings(&path, &settings).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[Desktop Entry]\nName=App\nX-AppImage-BAL=true\nX-AppImage-BAL-UpdateType=json\nX-AppImage-BAL-UpdateUrl=https://example.com/r\n"
        );
        let missing = dir.path().join("missing.desktop");
        let err = save_updater_settings(&missing, &settings).unwrap_err();
        assert!(err.0.starts_with("Desktop file does not exist: "), "{err}");
    }

    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn split_command_like_qprocess() {
        assert_eq!(
            split_command("/a/app.appimage %U"),
            ["/a/app.appimage", "%U"]
        );
        assert_eq!(
            split_command(r#""/a/my app.appimage" --x"#),
            ["/a/my app.appimage", "--x"]
        );
        assert_eq!(split_command(r#"env A=1  b"#), ["env", "A=1", "b"]);
        assert_eq!(split_command(r#"say """hi""""#), ["say", "\"hi\""]);
        assert_eq!(split_command(r#"a "" b"#), ["a", "b"]);
        assert_eq!(split_command("   "), Vec::<String>::new());
    }

    fn write(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn integrated_lookup_prefers_marked_files() {
        let dir = tempfile::tempdir().unwrap();
        let (sys, local) = (dir.path().join("sys"), dir.path().join("local"));
        let app = "/home/user/Applications/xemu.appimage";

        // A foreign desktop file (made by the app) comes first, ours later.
        write(
            &sys.join("a-foreign.desktop"),
            &format!("[Desktop Entry]\nExec={app} %U\n"),
        );
        write(
            &local.join("xemu.desktop"),
            &format!("[Desktop Entry]\nExec={app}\nX-AppImage-BAL=true\n"),
        );
        write(
            &local.join("other.desktop"),
            "[Desktop Entry]\nExec=/usr/bin/other\nX-AppImage-BAL=true\n",
        );
        let dirs = [sys.clone(), local.clone()];

        assert_eq!(
            integrated_desktop_path_in(&dirs, Path::new(app)),
            Some(local.join("xemu.desktop"))
        );
        fs::remove_file(local.join("xemu.desktop")).unwrap();
        assert_eq!(
            integrated_desktop_path_in(&dirs, Path::new(app)),
            Some(sys.join("a-foreign.desktop"))
        );
        assert_eq!(
            integrated_desktop_path_in(&dirs, Path::new("/nope.appimage")),
            None
        );
    }

    #[test]
    fn only_first_exec_line_counts_and_quotes_work() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_path_buf();
        write(
            &d.join("a.desktop"),
            "[Desktop Entry]\nExec=/x/other\n[Desktop Action a]\nExec=/x/app\n",
        );
        write(
            &d.join("b.desktop"),
            "[Desktop Entry]\nExec=\"/x/my app\" %U\nX-AppImage-BAL=true\n",
        );
        assert_eq!(
            integrated_desktop_path_in(std::slice::from_ref(&d), Path::new("/x/app")),
            None
        );
        assert_eq!(
            integrated_desktop_path_in(std::slice::from_ref(&d), Path::new("/x/my app")),
            Some(d.join("b.desktop"))
        );
    }

    #[test]
    fn current_version_prefers_update_version() {
        let mut md = AppImageMetadata {
            version: "0.8.140".into(),
            ..Default::default()
        };
        assert_eq!(md.current_version(), "0.8.140");
        md.update_current_version = "v0.8.140".into();
        assert_eq!(md.current_version(), "v0.8.140");
    }

    // ----------------- Register / unregister / list -----------------

    /// Not runnable, but passes the type-2 check; the image contents come from a directory.
    fn fake_appimage(path: &Path) {
        write(path, "\x7fELF\x02\x01\x01\x00AI\x02 fake appimage");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    struct Setup {
        _dir: tempfile::TempDir,
        root: PathBuf,
        image: PathBuf,
        targets: Targets,
    }

    fn setup(desktop: &str) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let image = root.join("image");
        write(&image.join("someapp.desktop"), desktop);
        write(
            &image.join("usr/share/icons/hicolor/256x256/apps/someapp.png"),
            "png",
        );
        let targets = Targets {
            apps_dir: root.join("Applications"),
            file_operation: FileOperation::Move,
            desktop_dir: root.join("applications"),
        };
        Setup {
            _dir: dir,
            root,
            image,
            targets,
        }
    }

    const APP_DESKTOP: &str = "[Desktop Entry]\nName=Some App\nExec=AppRun %U\nTryExec=AppRun\nIcon=someapp\n\n\
                               [Desktop Action new]\nName=New\nExec=AppRun --new\n";

    #[test]
    fn register_moves_and_writes_desktop_file() {
        let s = setup(APP_DESKTOP);
        let source = s.root.join("Downloads/Some App-x86_64.AppImage");
        fake_appimage(&source);

        let reg = register_in(&source, &s.targets, &mut Some(Mount::from_dir(&s.image))).unwrap();
        let apps = &s.targets.apps_dir;
        assert_eq!(reg.appimage_path, apps.join("some-app.appimage"));
        assert_eq!(
            reg.desktop_path,
            s.targets.desktop_dir.join("some-app.desktop")
        );
        assert!(reg.warnings.is_empty());
        assert!(!source.exists(), "moved");
        assert_eq!(
            fs::read_to_string(apps.join(".icons/some-app.png")).unwrap(),
            "png"
        );

        let a = apps.display();
        assert_eq!(
            fs::read_to_string(&reg.desktop_path).unwrap(),
            format!(
                "[Desktop Entry]\nName=Some App\nExec={a}/some-app.appimage %U\nTryExec={a}/some-app.appimage\n\
                 Icon={a}/.icons/some-app.png\nX-AppImage-BAL=true\n\n\
                 [Desktop Action new]\nName=New\nExec={a}/some-app.appimage --new\n"
            )
        );
    }

    #[test]
    fn register_copy_and_name_clash() {
        let mut s = setup(APP_DESKTOP);
        s.targets.file_operation = FileOperation::Copy;
        let first = s.root.join("a.AppImage");
        let second = s.root.join("b.AppImage");
        fake_appimage(&first);
        fake_appimage(&second);

        let r1 = register_in(&first, &s.targets, &mut Some(Mount::from_dir(&s.image))).unwrap();
        let r2 = register_in(&second, &s.targets, &mut Some(Mount::from_dir(&s.image))).unwrap();
        assert!(first.exists() && second.exists(), "copied, not moved");
        assert_eq!(r1.appimage_path.file_name().unwrap(), "some-app.appimage");
        assert_eq!(
            r2.appimage_path.file_name().unwrap(),
            "some-app(1).appimage"
        );
        assert_eq!(r2.desktop_path.file_name().unwrap(), "some-app(1).desktop");
        assert!(s.targets.apps_dir.join(".icons/some-app(1).png").exists());
    }

    #[test]
    fn register_keeps_a_single_marker_and_shipped_updater_settings() {
        // Like BarrySteamCleaner's own desktop file: marker and updater keys already present.
        let s = setup(
            "[Desktop Entry]\nName=Tool\nExec=tool\nIcon=someapp\nX-AppImage-Version=1.0\nX-AppImage-BAL=true\n\
             X-AppImage-BAL-UpdateType=json\nX-AppImage-BAL-UpdateUrl=https://example.com\n",
        );
        let source = s.root.join("tool.AppImage");
        fake_appimage(&source);
        let reg = register_in(&source, &s.targets, &mut Some(Mount::from_dir(&s.image))).unwrap();
        let text = fs::read_to_string(&reg.desktop_path).unwrap();
        assert_eq!(text.matches("X-AppImage-BAL=true").count(), 1);
        assert_eq!(text.matches("X-AppImage-Version=").count(), 1);
        assert!(text.contains("X-AppImage-Version=1.0\n"));
        assert!(text.contains("X-AppImage-BAL-UpdateUrl=https://example.com\n"));
    }

    #[test]
    fn register_failure_leaves_file_untouched() {
        let s = setup(APP_DESKTOP);
        let empty_image = s.root.join("empty-image");
        fs::create_dir_all(&empty_image).unwrap();
        let source = s.root.join("x.AppImage");
        fake_appimage(&source);
        let err = register_in(
            &source,
            &s.targets,
            &mut Some(Mount::from_dir(&empty_image)),
        )
        .unwrap_err();
        assert_eq!(
            err.0,
            "Could not read the desktop entry inside the AppImage."
        );
        assert!(source.exists());
        assert!(!s.targets.apps_dir.exists());
    }

    #[test]
    fn already_in_place_is_not_renamed() {
        let s = setup(APP_DESKTOP);
        let source = s.targets.apps_dir.join("some-app.appimage");
        fake_appimage(&source);
        let reg = register_in(&source, &s.targets, &mut Some(Mount::from_dir(&s.image))).unwrap();
        assert_eq!(reg.appimage_path, source);
    }

    #[test]
    fn file_name_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let targets = Targets {
            apps_dir: dir.path().join("apps"),
            file_operation: FileOperation::Copy,
            desktop_dir: dir.path().join("d"),
        };
        let src = dir.path().join("orig.name.AppImage");
        write(&src, "x");
        let placed = |name: &str| {
            let p = place_appimage(&src, name, &targets).unwrap();
            p.file_name().unwrap().to_string_lossy().into_owned()
        };
        assert_eq!(
            placed(r#"My App: v2/"beta"?"#),
            "my-app_-v2__beta__.appimage"
        );
        assert_eq!(placed(""), "orig.appimage"); // QFileInfo::baseName: up to the first dot
        assert_eq!(placed(" Padded "), "-padded-.appimage"); // spaces replaced before trimming
    }

    #[test]
    fn list_and_unregister() {
        let s = setup(APP_DESKTOP);
        let source = s.root.join("Some App.AppImage");
        fake_appimage(&source);
        let reg = register_in(&source, &s.targets, &mut Some(Mount::from_dir(&s.image))).unwrap();

        // An unregistered AppImage, a symlink, and a foreign desktop file for the registered one.
        fake_appimage(&s.targets.apps_dir.join("loose.AppImage"));
        std::os::unix::fs::symlink(&reg.appimage_path, s.targets.apps_dir.join("link.appimage"))
            .unwrap();
        let foreign_dir = s.root.join("system");
        let foreign = format!(
            "[Desktop Entry]\nName=Foreign\nExec={}\n",
            reg.appimage_path.display()
        );
        write(&foreign_dir.join("aaa.desktop"), &foreign);

        let dirs = [foreign_dir.clone(), s.targets.desktop_dir.clone()];
        let list = registered_list_in(&s.targets.apps_dir, &dirs);
        assert_eq!(list.len(), 1);
        let md = &list[0];
        assert_eq!(md.name, "Some App"); // our marked file beat the foreign one
        assert_eq!(md.path, reg.appimage_path);
        assert_eq!(md.desktop_file_path.as_ref(), Some(&reg.desktop_path));
        assert_eq!(md.kind, 2);
        assert!(md.executable && md.internal_integration);

        unregister_in(&reg.appimage_path, false, &dirs).unwrap();
        assert!(!reg.desktop_path.exists());
        assert!(!s.targets.apps_dir.join(".icons/some-app.png").exists());
        assert!(reg.appimage_path.exists(), "kept unless asked to delete");

        // Unregistering with delete removes the AppImage (the foreign file is now its integration).
        unregister_in(&reg.appimage_path, true, &dirs).unwrap();
        assert!(!foreign_dir.join("aaa.desktop").exists());
        assert!(!reg.appimage_path.exists());
        let err = unregister_in(&reg.appimage_path, true, &dirs).unwrap_err();
        assert!(err.0.starts_with("Source file does not exist"));
    }

    // ----------------- Refresh -----------------

    #[test]
    fn refresh_after_update() {
        let s = setup(APP_DESKTOP);
        let source = s.root.join("Some App.AppImage");
        fake_appimage(&source);
        let reg = register_in(&source, &s.targets, &mut Some(Mount::from_dir(&s.image))).unwrap();
        let dirs = [s.targets.desktop_dir.clone()];

        // The "new version": different comment and version, new icon, Exec with other args.
        let new_image = s.root.join("new-image");
        write(
            &new_image.join("someapp.desktop"),
            "[Desktop Entry]\nName=Some App\nComment=Now better\nExec=AppRun --v2 %U\nIcon=someapp\n\
             X-AppImage-Version=2.0\n",
        );
        write(
            &new_image.join("usr/share/icons/hicolor/256x256/apps/someapp.png"),
            "new png",
        );

        refresh_desktop_file_in(
            &reg.appimage_path,
            "v2.0",
            "2026-12-20T00:00:00Z",
            &dirs,
            &mut Some(Mount::from_dir(&new_image)),
        )
        .unwrap();

        let e = DesktopEntry::read(&reg.desktop_path).unwrap();
        assert_eq!(e.get("Comment"), "Now better");
        assert_eq!(
            e.get("Exec"),
            format!("{} --v2 %U", reg.appimage_path.display())
        );
        assert_eq!(e.get(desktop::APPIMAGE_VERSION), "2.0");
        assert_eq!(e.get(desktop::UPDATE_CURRENT_VERSION), "v2.0");
        assert_eq!(e.get(desktop::UPDATE_CURRENT_DATE), "2026-12-20T00:00:00Z");
        assert!(e.has_bal_marker());
        let icon = s.targets.apps_dir.join(".icons/some-app.png");
        assert_eq!(e.get("Icon"), icon.to_string_lossy());
        assert_eq!(fs::read_to_string(icon).unwrap(), "new png");
    }

    #[test]
    fn refresh_needs_an_integration() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("x.appimage");
        fake_appimage(&app);
        let err = refresh_desktop_file_in(&app, "", "", &[dir.path().to_path_buf()], &mut None)
            .unwrap_err();
        assert!(err.0.starts_with("Failed to find integrated desktop file"));
    }
}
