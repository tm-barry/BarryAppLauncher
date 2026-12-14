//! App settings: `~/.config/tm-barry/BarryAppLauncher/settings.json`.
//!
//! The first time it's loaded, values are taken over from the Qt version's QSettings file
//! (`BarryAppLauncher.conf` in the same folder, or the older `~/.config/tm-barry/
//! BarryAppLauncher.conf`). The old file is left untouched, so the Qt build keeps working.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const DEFAULT_UPDATE_CONCURRENCY: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileOperation {
    /// Move the AppImage into the applications folder when registering it.
    #[default]
    Move,
    Copy,
}

/// The window's colour scheme. Stored as a string; anything unknown means "system".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum Theme {
    /// Follow the desktop's light/dark setting.
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    /// The index used by the UI: 0 system, 1 light, 2 dark.
    pub fn as_index(self) -> i32 {
        match self {
            Theme::System => 0,
            Theme::Light => 1,
            Theme::Dark => 2,
        }
    }

    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Theme::Light,
            2 => Theme::Dark,
            _ => Theme::System,
        }
    }
}

impl From<String> for Theme {
    fn from(value: String) -> Self {
        match value.as_str() {
            "light" => Theme::Light,
            "dark" => Theme::Dark,
            _ => Theme::System,
        }
    }
}

impl From<Theme> for String {
    fn from(theme: Theme) -> Self {
        match theme {
            Theme::System => "system",
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
        .into()
    }
}

/// A header sent with update requests to URLs containing `website` (all URLs if empty).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateHeader {
    pub website: String,
    pub header: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Where registered AppImages are moved/copied to.
    pub app_image_location: PathBuf,
    pub app_list_compact_view: bool,
    pub file_operation: FileOperation,
    /// Command for "launch in terminal"; `None` means use the detected terminal.
    pub terminal: Option<String>,
    /// Command for "open desktop file"; `None` means use the detected text editor.
    pub text_editor: Option<String>,
    /// Keep the previous AppImage as a backup when updating.
    pub keep_backup: bool,
    /// How many AppImages "update all" downloads at once.
    pub update_concurrency: u32,
    pub update_headers: Vec<UpdateHeader>,
    pub theme: Theme,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            app_image_location: home_dir().join("Applications"),
            app_list_compact_view: false,
            file_operation: FileOperation::Move,
            terminal: None,
            text_editor: None,
            keep_backup: false,
            update_concurrency: DEFAULT_UPDATE_CONCURRENCY,
            update_headers: Vec::new(),
            theme: Theme::System,
        }
    }
}

impl Settings {
    /// `$XDG_CONFIG_HOME/tm-barry` (or `~/.config/tm-barry`).
    fn org_dir() -> PathBuf {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home_dir().join(".config"))
            .join("tm-barry")
    }

    pub fn path() -> PathBuf {
        Self::org_dir().join("BarryAppLauncher/settings.json")
    }

    /// Load settings; a missing or unreadable file gives the defaults (after migrating the
    /// Qt version's settings, if there are any).
    pub fn load() -> Self {
        let org = Self::org_dir();
        let legacy = [
            org.join("BarryAppLauncher/BarryAppLauncher.conf"),
            org.join("BarryAppLauncher.conf"),
        ];
        Self::load_from(&Self::path(), &legacy)
    }

    fn load_from(path: &Path, legacy: &[PathBuf]) -> Self {
        if let Ok(json) = fs::read_to_string(path) {
            return serde_json::from_str(&json).unwrap_or_default();
        }
        let Some(conf) = legacy.iter().find_map(|p| fs::read_to_string(p).ok()) else {
            return Self::default();
        };
        let settings = Self::from_legacy_conf(&conf);
        let _ = settings.save_to(path);
        settings
    }

    pub fn save(&self) -> io::Result<()> {
        self.save_to(&Self::path())
    }

    /// Written to a temporary file and renamed over, so a crash can't leave half a file.
    fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        fs::write(&tmp, json + "\n")?;
        fs::rename(&tmp, path)
    }

    /// Headers whose `website` occurs in `url` (or is empty), skipping incomplete ones.
    pub fn headers_for<'a>(&'a self, url: &'a str) -> impl Iterator<Item = &'a UpdateHeader> {
        headers_for_url(&self.update_headers, url)
    }

    // ----------------- Migration from the Qt version -----------------

    /// Reads the handful of keys the Qt version stored in its QSettings INI file.
    fn from_legacy_conf(contents: &str) -> Self {
        let mut s = Self::default();
        let mut section = String::new();

        for line in contents.lines().map(str::trim) {
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = name.trim_start_matches('%').to_string();
                continue;
            }
            let Some((key, raw)) = line.split_once('=') else {
                continue;
            };
            let value = unquote_qsettings(raw.trim());
            let as_bool = || value.eq_ignore_ascii_case("true") || value == "1";
            let non_empty = || Some(value.clone()).filter(|v| !v.is_empty());

            match (section.as_str(), key.trim()) {
                ("General", "appImageDefaultLocation") if !value.is_empty() => {
                    s.app_image_location = file_url_to_path(&value);
                }
                ("General", "appListCompactView") => s.app_list_compact_view = as_bool(),
                ("General", "appImageFileOperation") => {
                    s.file_operation = if value == "0" {
                        FileOperation::Move
                    } else {
                        FileOperation::Copy
                    };
                }
                ("General", "terminal") => s.terminal = non_empty(),
                ("General", "textEditor") => s.text_editor = non_empty(),
                ("General", "keepBackup") => s.keep_backup = as_bool(),
                ("Update", "updateConcurrency") => {
                    s.update_concurrency = value.parse().unwrap_or(DEFAULT_UPDATE_CONCURRENCY);
                }
                ("Update", "headers") => {
                    s.update_headers = serde_json::from_str(&value).unwrap_or_default()
                }
                _ => {}
            }
        }
        s
    }
}

/// The headers to send to `url`: those whose `website` occurs in it (or is empty), skipping
/// ones without a name or value.
pub fn headers_for_url<'a>(
    headers: &'a [UpdateHeader],
    url: &'a str,
) -> impl Iterator<Item = &'a UpdateHeader> {
    headers.iter().filter(move |h| {
        !h.header.is_empty()
            && !h.value.is_empty()
            && (h.website.is_empty() || url.contains(&h.website))
    })
}

fn home_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// QSettings quotes values containing `,` `;` `=` (or edge spaces) and backslash-escapes
/// `"` and `\`. That's all that occurs in the values we migrate.
fn unquote_qsettings(raw: &str) -> String {
    let inner = raw
        .strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .unwrap_or(raw);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// The Qt version stored the folder as a `file://` URL (spaces left as-is, `%` escaped).
fn file_url_to_path(url: &str) -> PathBuf {
    let Some(rest) = url.strip_prefix("file://") else {
        return PathBuf::from(url);
    };
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(v) = rest
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    PathBuf::from(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Qt version's real settings file (token redacted, home folder renamed).
    const LEGACY: &str = include_str!("../../tests/fixtures/BarryAppLauncher.conf");

    fn expected_from_fixture() -> Settings {
        Settings {
            app_image_location: PathBuf::from("/home/user/Applications"),
            app_list_compact_view: true,
            file_operation: FileOperation::Move,
            terminal: Some("/usr/bin/konsole".into()),
            text_editor: Some("kate -b".into()),
            keep_backup: false,
            update_concurrency: 3,
            update_headers: vec![UpdateHeader {
                website: "api.github.com".into(),
                header: "Authorization".into(),
                value: "token REDACTED".into(),
            }],
            // Qt had no theme setting.
            theme: Theme::System,
        }
    }

    #[test]
    fn migrates_real_qt_conf() {
        assert_eq!(Settings::from_legacy_conf(LEGACY), expected_from_fixture());
    }

    #[test]
    fn load_migrates_once_and_keeps_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let json = dir.path().join("BarryAppLauncher/settings.json");
        let old = dir.path().join("BarryAppLauncher/BarryAppLauncher.conf");
        fs::create_dir_all(old.parent().unwrap()).unwrap();
        fs::write(&old, LEGACY).unwrap();

        let loaded = Settings::load_from(&json, std::slice::from_ref(&old));
        assert_eq!(loaded, expected_from_fixture());
        assert!(json.exists());
        assert_eq!(fs::read_to_string(&old).unwrap(), LEGACY);

        // Afterwards the JSON file wins, even if the old file changes.
        fs::write(&old, "[%General]\nkeepBackup=true\n").unwrap();
        assert!(!Settings::load_from(&json, &[old]).keep_backup);
    }

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut s = expected_from_fixture();
        s.file_operation = FileOperation::Copy;
        s.terminal = None;
        s.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path, &[]), s);
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("\"file_operation\": \"copy\"")
        );
    }

    #[test]
    fn defaults_for_missing_or_partial_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(Settings::load_from(&path, &[]), Settings::default());

        fs::write(&path, r#"{ "keep_backup": true, "unknown_key": 1 }"#).unwrap();
        let s = Settings::load_from(&path, &[]);
        assert!(s.keep_backup);
        assert_eq!(s.update_concurrency, 3);

        fs::write(&path, "not json").unwrap();
        assert_eq!(Settings::load_from(&path, &[]), Settings::default());
    }

    #[test]
    fn legacy_edge_cases() {
        let s = Settings::from_legacy_conf(
            "[%General]\nappImageDefaultLocation=file:///home/u/My Apps/100%25\nappImageFileOperation=1\nterminal=\n",
        );
        assert_eq!(s.app_image_location, PathBuf::from("/home/u/My Apps/100%"));
        assert_eq!(s.file_operation, FileOperation::Copy);
        assert_eq!(s.terminal, None);
        assert_eq!(unquote_qsettings(r#""a,b \"q\" c:\\x""#), r#"a,b "q" c:\x"#);
    }

    #[test]
    fn headers_for_url() {
        let mut s = expected_from_fixture();
        s.update_headers.push(UpdateHeader {
            website: String::new(),
            header: "X-All".into(),
            value: "1".into(),
        });
        s.update_headers.push(UpdateHeader {
            website: String::new(),
            header: "X-Empty".into(),
            value: String::new(),
        });
        let names = |url| {
            s.headers_for(url)
                .map(|h| h.header.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names("https://api.github.com/repos/a/b"),
            ["Authorization", "X-All"]
        );
        assert_eq!(names("https://gitlab.com/x"), ["X-All"]);
    }

    #[test]
    fn theme_round_trips_and_defaults_to_system() {
        for theme in [Theme::System, Theme::Light, Theme::Dark] {
            let s = Settings {
                theme,
                ..Default::default()
            };
            let json = serde_json::to_string(&s).unwrap();
            assert_eq!(
                serde_json::from_str::<Settings>(&json).unwrap().theme,
                theme
            );
            assert_eq!(Theme::from_index(theme.as_index()), theme);
        }
        assert_eq!(
            serde_json::from_str::<Settings>("{}").unwrap().theme,
            Theme::System
        );
        let odd: Settings =
            serde_json::from_str(r#"{"theme":"purple","keep_backup":true}"#).unwrap();
        assert_eq!(odd.theme, Theme::System);
        assert!(odd.keep_backup, "other settings still load");
    }
}
