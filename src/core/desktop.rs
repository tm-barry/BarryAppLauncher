//! `.desktop` file reading and editing (ports of the desktop helpers in `appimageutil.cpp`).
//!
//! Files are handled as text, line by line, so unknown keys, other sections and comments
//! survive edits. The `X-AppImage-BAL*` keys are a shared format: BarrySteamCleaner's own
//! `.desktop` file uses them too.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use super::updater::{UpdaterFilter, UpdaterSettings};

pub const BAL: &str = "X-AppImage-BAL";
pub const UPDATE_PREFIX: &str = "X-AppImage-BAL-Update";
pub const UPDATE_TYPE: &str = "X-AppImage-BAL-UpdateType";
pub const UPDATE_URL: &str = "X-AppImage-BAL-UpdateUrl";
pub const UPDATE_DOWNLOAD_FIELD: &str = "X-AppImage-BAL-UpdateDownloadField";
pub const UPDATE_DOWNLOAD_PATTERN: &str = "X-AppImage-BAL-UpdateDownloadPattern";
pub const UPDATE_DATE_FIELD: &str = "X-AppImage-BAL-UpdateDateField";
pub const UPDATE_VERSION_FIELD: &str = "X-AppImage-BAL-UpdateVersionField";
pub const UPDATE_VERSION_PATTERN: &str = "X-AppImage-BAL-UpdateVersionPattern";
pub const UPDATE_FILTERS: &str = "X-AppImage-BAL-UpdateFilters";
pub const UPDATE_CURRENT_VERSION: &str = "X-AppImage-BAL-UpdateCurrentVersion";
pub const UPDATE_CURRENT_DATE: &str = "X-AppImage-BAL-UpdateCurrentDate";
pub const APPIMAGE_VERSION: &str = "X-AppImage-Version";

/// Reads a desktop file as Qt did with `QIODevice::Text`: every `\r` is dropped.
pub fn read_text(path: &Path) -> io::Result<String> {
    let bytes = fs::read(path)?;
    Ok(String::from_utf8_lossy(&bytes).replace('\r', ""))
}

// ----------------- Escaping -----------------

/// `AppImageUtil::escapeDesktopValue`.
pub fn escape_value(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
        .replace('"', "\\\"")
}

/// Reverses [`escape_value`] (and the standard desktop-entry escapes), dropping surrounding quotes.
pub fn unescape_value(value: &str) -> String {
    let value = if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        &value[1..value.len() - 1]
    } else {
        value
    };
    if !value.contains('\\') {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('s') => out.push(' '),
            Some(other) => out.push(other), // \\ and \" and anything else
            None => out.push('\\'),         // trailing backslash is kept
        }
    }
    out
}

// ----------------- Reading -----------------

/// The `[Desktop Entry]` group as key → unescaped value. The first occurrence of a key wins.
/// (Not a generic INI parser: regex patterns such as `\d{1,3}` must come through untouched.)
#[derive(Debug, Clone, Default)]
pub struct DesktopEntry {
    entries: HashMap<String, String>,
}

impl DesktopEntry {
    pub fn parse(text: &str) -> Self {
        let mut entries = HashMap::new();
        let mut in_entry = false;
        for raw in text.split('\n') {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                in_entry = line == "[Desktop Entry]";
                continue;
            }
            if !in_entry {
                continue;
            }
            match line.find('=') {
                Some(eq) if eq > 0 => {
                    entries
                        .entry(line[..eq].trim().to_string())
                        .or_insert_with(|| unescape_value(line[eq + 1..].trim()));
                }
                _ => {}
            }
        }
        Self { entries }
    }

    pub fn read(path: &Path) -> io::Result<Self> {
        read_text(path).map(|t| Self::parse(&t))
    }

    /// The value, or `""` if the key is missing (like `QHash::value`).
    pub fn get(&self, key: &str) -> &str {
        self.entries.get(key).map_or("", String::as_str)
    }

    /// Carries `X-AppImage-BAL=true`: one of our integrations rather than a desktop file an
    /// AppImage created for itself.
    pub fn has_bal_marker(&self) -> bool {
        self.get(BAL).eq_ignore_ascii_case("true")
    }

    /// The updater settings stored in the file. A malformed filter list gives no filters and
    /// an error message (Qt reported it and carried on).
    pub fn updater_settings(&self) -> (UpdaterSettings, Option<String>) {
        let (filters, error) = match parse_filters(self.get(UPDATE_FILTERS)) {
            Ok(f) => (f, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        let settings = UpdaterSettings {
            kind: self.get(UPDATE_TYPE).into(),
            url: self.get(UPDATE_URL).into(),
            version_field: self.get(UPDATE_VERSION_FIELD).into(),
            version_pattern: self.get(UPDATE_VERSION_PATTERN).into(),
            download_field: self.get(UPDATE_DOWNLOAD_FIELD).into(),
            download_pattern: self.get(UPDATE_DOWNLOAD_PATTERN).into(),
            date_field: self.get(UPDATE_DATE_FIELD).into(),
            filters,
        };
        (settings, error)
    }
}

/// `AppImageUtil::parseFilters`: a JSON array of `{"field": ..., "pattern": ...}`.
pub fn parse_filters(json: &str) -> Result<Vec<UpdaterFilter>, String> {
    if json.is_empty() {
        return Ok(Vec::new());
    }
    let fail = |msg: String| format!("Failed to parse UpdateFilters JSON: {msg}");
    let Value::Array(items) = serde_json::from_str(json).map_err(|e| fail(e.to_string()))? else {
        return Err(fail("not an array".into()));
    };
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    Ok(items
        .iter()
        .filter(|v| v.is_object())
        .map(|v| UpdaterFilter {
            field: text(v, "field"),
            pattern: text(v, "pattern"),
        })
        .collect())
}

// ----------------- Editing -----------------

/// `AppImageUtil::saveUpdaterSettings` as a text transform: removes every
/// `X-AppImage-BAL-Update*` key from `[Desktop Entry]` and, if `kind` is not empty, writes the
/// new settings after the entry's last non-empty line. Output always ends with one newline.
///
/// Note (Qt behaviour, kept): this also drops `UpdateCurrentVersion`/`UpdateCurrentDate`.
pub fn apply_updater_settings(contents: &str, kind: &str, settings: &UpdaterSettings) -> String {
    let mut lines: Vec<&str> = contents.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }

    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 8);
    let mut in_entry = false;
    let mut entry_end: Option<usize> = None;

    for line in lines {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_entry = trimmed == "[Desktop Entry]";
            out.push(line.to_string());
            if in_entry {
                entry_end = Some(out.len());
            }
            continue;
        }
        if in_entry
            && (trimmed.starts_with(UPDATE_PREFIX)
                || (!kind.is_empty() && trimmed.starts_with("X-AppImage-BAL=")))
        {
            continue;
        }
        out.push(line.to_string());
        if in_entry && !trimmed.is_empty() {
            entry_end = Some(out.len());
        }
    }

    if !kind.is_empty() {
        let mut new_lines = vec![format!("{BAL}=true"), format!("{UPDATE_TYPE}={kind}")];
        for (key, value) in [
            (UPDATE_URL, &settings.url),
            (UPDATE_DOWNLOAD_FIELD, &settings.download_field),
            (UPDATE_DOWNLOAD_PATTERN, &settings.download_pattern),
            (UPDATE_DATE_FIELD, &settings.date_field),
            (UPDATE_VERSION_FIELD, &settings.version_field),
            (UPDATE_VERSION_PATTERN, &settings.version_pattern),
        ] {
            if !value.is_empty() {
                new_lines.push(format!("{key}={}", escape_value(value)));
            }
        }
        if !settings.filters.is_empty() {
            // serde_json's map is sorted, like QJsonObject: {"field":..,"pattern":..}.
            let array: Vec<Value> = settings
                .filters
                .iter()
                .map(|f| json!({ "field": f.field, "pattern": f.pattern }))
                .collect();
            let compact = serde_json::to_string(&array).expect("serializing strings can't fail");
            new_lines.push(format!("{UPDATE_FILTERS}=\"{}\"", escape_value(&compact)));
        }
        let at = entry_end.unwrap_or(out.len());
        out.splice(at..at, new_lines);
    }

    out.join("\n") + "\n"
}

/// `AppImageUtil::updateDesktopKey`: copies the `key=value` line from `source` into `target`
/// (replacing the existing line, or inserting it at the end of `[Desktop Entry]`). If `source`
/// has no such line, `key=fallback` is used when `fallback` isn't empty.
pub fn update_desktop_key(target: &mut String, source: &str, key: &str, fallback: &str) {
    static ENTRY_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^\[Desktop Entry\]").unwrap());
    static NEXT_SECTION_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^\s*\[[^\]]+\].*$").unwrap());

    let key_re = Regex::new(&format!(r"(?m)^{}=.+$", regex::escape(key)))
        .expect("escaped key is a valid regex");

    let line = match key_re.find(source) {
        Some(m) => m.as_str().to_string(),
        None if !fallback.is_empty() => format!("{key}={fallback}"),
        None => return,
    };

    if let Some(m) = key_re.find(target) {
        target.replace_range(m.range(), &line);
        return;
    }

    let Some(entry) = ENTRY_RE.find(target) else {
        target.push('\n');
        target.push_str(&line);
        return;
    };
    let section_start = entry.end();
    let mut insert_at = NEXT_SECTION_RE
        .find_at(target, section_start)
        .map_or(target.len(), |m| m.start());

    // Step back over trailing blank lines so the key lands next to the others.
    let bytes = target.as_bytes();
    while insert_at > section_start && matches!(bytes[insert_at - 1], b'\n' | b'\r') {
        insert_at -= 1;
    }
    target.insert_str(insert_at, &format!("\n{line}"));
}

/// `AppImageUtil::parseExecLine`: points an `Exec=` line at `appimage_path`, keeping any
/// leading `env VAR=value ...` and the arguments.
/// Removes `key` from the `[Desktop Entry]` section.
fn remove_entry_key(target: &mut String, key: &str) {
    let prefix = format!("{key}=");
    let mut in_entry = false;
    let mut out: Vec<&str> = Vec::new();
    for line in target.split('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_entry = trimmed == "[Desktop Entry]";
        } else if in_entry && line.starts_with(&prefix) {
            continue;
        }
        out.push(line);
    }
    *target = out.join("\n");
}

pub fn parse_exec_line(line: &str, appimage_path: &str) -> String {
    static EXEC_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^Exec=(?:env\s+((?:\S+=\S+\s?)*))?(".*?"|\S+)(?:\s+([^\n\r]*))?$"#).unwrap()
    });

    if !line.starts_with("Exec=") {
        return line.to_string();
    }
    let Some(m) = EXEC_RE.captures(line) else {
        return line.to_string();
    };
    let env = m.get(1).map_or("", |g| g.as_str()).trim();
    let args = m.get(3).map_or("", |g| g.as_str()).trim();

    let mut result = String::from("Exec=");
    if !env.is_empty() {
        result.push_str("env ");
        result.push_str(env);
        result.push(' ');
    }
    result.push_str(&quote_path(appimage_path));
    if !args.is_empty() {
        result.push(' ');
        result.push_str(args);
    }
    result
}

/// Strips quotes, then quotes the path only if it contains a space.
pub fn quote_path(path: &str) -> String {
    let path = path.replace('"', "");
    if path.contains(' ') {
        format!("\"{path}\"")
    } else {
        path
    }
}

/// The text side of `AppImageUtil::refreshDesktopFile`: carries `Exec`, `Name`, `Comment`,
/// `Categories` and `X-AppImage-Version` from the AppImage's own desktop file (`mounted`) into
/// the integrated one (`current`). The user's `X-AppImage-BAL-Update*` settings are kept.
///
/// `fallback_version` is used when `mounted` has no version (the caller passes the update
/// version). With neither, a stored version is removed: it belonged to the old file.
pub fn refresh_contents(
    current: &str,
    mounted: &str,
    appimage_path: &str,
    fallback_version: &str,
    update_version: &str,
    update_date: &str,
) -> String {
    let source: String = mounted
        .split('\n')
        .map(|l| {
            if l.starts_with("Exec=") {
                parse_exec_line(l, appimage_path)
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");

    let mut contents = current.to_string();
    for key in ["Exec", "Name", "Comment", "Categories"] {
        update_desktop_key(&mut contents, &source, key, "");
    }
    if DesktopEntry::parse(&source)
        .get(APPIMAGE_VERSION)
        .is_empty()
        && fallback_version.is_empty()
    {
        remove_entry_key(&mut contents, APPIMAGE_VERSION);
    } else {
        update_desktop_key(&mut contents, &source, APPIMAGE_VERSION, fallback_version);
    }

    if !update_version.is_empty() {
        let line = format!("{UPDATE_CURRENT_VERSION}={update_version}");
        update_desktop_key(&mut contents, &line, UPDATE_CURRENT_VERSION, "");
    }
    if !update_date.is_empty() {
        let line = format!("{UPDATE_CURRENT_DATE}={update_date}");
        update_desktop_key(&mut contents, &line, UPDATE_CURRENT_DATE, "");
    }
    contents
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::pattern::Pattern;

    const XEMU: &str = include_str!("../../tests/fixtures/desktop/xemu.desktop");
    const CEMU: &str = include_str!("../../tests/fixtures/desktop/cemu.desktop");
    const SHADPS4: &str = include_str!("../../tests/fixtures/desktop/shadps4-qt-launcher.desktop");
    const STEAMCLEANER: &str =
        include_str!("../../tests/fixtures/desktop/barrysteamcleaner.desktop");

    #[test]
    fn reads_real_files() {
        let e = DesktopEntry::parse(XEMU);
        assert_eq!(e.get("Name"), "xemu");
        assert_eq!(e.get(APPIMAGE_VERSION), "0.8.140");
        assert!(e.has_bal_marker());
        let (s, err) = e.updater_settings();
        assert!(err.is_none());
        assert_eq!(s.kind, "json");
        assert_eq!(s.download_field, "assets[*].browser_download_url");
        // `\\.` in the file is `\.` in the pattern, and the lookahead compiles.
        assert_eq!(s.download_pattern, r"xemu-(?!.*-dbg-).*-x86_64\.AppImage");
        assert!(Pattern::new(&s.download_pattern).is_match("xemu-0.8.140-x86_64.AppImage"));
        assert_eq!(e.get(UPDATE_CURRENT_DATE), "2026-12-05T23:09:03Z");

        let e = DesktopEntry::parse(SHADPS4);
        assert_eq!(
            e.updater_settings().0.version_pattern,
            "shadPS4QtLauncher-(.*)"
        );

        let e = DesktopEntry::parse(CEMU);
        assert_eq!(e.get("GenericName"), "Wii U Emulator"); // localized keys are separate keys
        assert_eq!(e.get("GenericName[fr]"), "Émulateur de Wii U");
        assert_eq!(e.get("Missing"), "");
    }

    #[test]
    fn first_occurrence_wins_and_other_sections_ignored() {
        let e = DesktopEntry::parse(
            "[Desktop Entry]\nName=A\nName=B\n[Desktop Action x]\nExec=other\n",
        );
        assert_eq!(e.get("Name"), "A");
        assert_eq!(e.get("Exec"), "");
        let e = DesktopEntry::parse(STEAMCLEANER); // has X-AppImage-BAL=true twice
        assert!(e.has_bal_marker());
    }

    #[test]
    fn filters() {
        let line = r#"[Desktop Entry]
X-AppImage-BAL-UpdateFilters="[{\"field\":\"prerelease\",\"pattern\":\"true\"}]"
"#;
        let (s, err) = DesktopEntry::parse(line).updater_settings();
        assert!(err.is_none());
        assert_eq!(
            s.filters,
            [UpdaterFilter {
                field: "prerelease".into(),
                pattern: "true".into()
            }]
        );
        assert!(parse_filters("{bad").is_err());
        assert!(parse_filters("{}").is_err());
        assert_eq!(parse_filters(""), Ok(Vec::new()));
    }

    #[test]
    fn escape_round_trip() {
        for s in [r".*\.AppImage", r#"a "quoted" \d{1,3}"#, "tab\tnl\n", ""] {
            assert_eq!(unescape_value(&escape_value(s)), s);
        }
        assert_eq!(escape_value(r".*\.AppImage"), r".*\\.AppImage");
        assert_eq!(unescape_value(r"a\sb"), "a b");
    }

    #[test]
    fn resaving_settings_rewrites_the_same_lines() {
        let (settings, _) = DesktopEntry::parse(XEMU).updater_settings();
        let out = apply_updater_settings(XEMU, "json", &settings);
        // Same file minus the current version/date lines (Qt drops those too).
        let expected: String = XEMU
            .lines()
            .filter(|l| {
                !l.starts_with(UPDATE_CURRENT_VERSION) && !l.starts_with(UPDATE_CURRENT_DATE)
            })
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(out, expected);
    }

    #[test]
    fn saving_filters_matches_qt_format() {
        let settings = UpdaterSettings {
            url: "https://example.com".into(),
            filters: vec![UpdaterFilter {
                field: "prerelease".into(),
                pattern: "true".into(),
            }],
            ..Default::default()
        };
        let out = apply_updater_settings("[Desktop Entry]\nName=A\n", "json", &settings);
        assert_eq!(
            out,
            "[Desktop Entry]\nName=A\nX-AppImage-BAL=true\nX-AppImage-BAL-UpdateType=json\n\
             X-AppImage-BAL-UpdateUrl=https://example.com\n\
             X-AppImage-BAL-UpdateFilters=\"[{\\\"field\\\":\\\"prerelease\\\",\\\"pattern\\\":\\\"true\\\"}]\"\n"
        );
        let (read_back, _) = DesktopEntry::parse(&out).updater_settings();
        assert_eq!(read_back.filters, settings.filters);
    }

    #[test]
    fn saving_inserts_before_other_sections_and_blank_lines() {
        let input = "[Desktop Entry]\nName=A\nX-AppImage-BAL-UpdateUrl=old\n\n[Desktop Action new]\nExec=x\n";
        let settings = UpdaterSettings {
            url: "new".into(),
            ..Default::default()
        };
        assert_eq!(
            apply_updater_settings(input, "static", &settings),
            "[Desktop Entry]\nName=A\nX-AppImage-BAL=true\nX-AppImage-BAL-UpdateType=static\n\
             X-AppImage-BAL-UpdateUrl=new\n\n[Desktop Action new]\nExec=x\n"
        );
    }

    #[test]
    fn clearing_settings_keeps_the_marker() {
        let out = apply_updater_settings(XEMU, "", &UpdaterSettings::default());
        assert!(out.contains("X-AppImage-BAL=true\n"));
        assert!(!out.contains(UPDATE_PREFIX));
    }

    #[test]
    fn exec_lines() {
        let p = "/home/user/Applications/app.appimage";
        assert_eq!(parse_exec_line("Exec=AppRun %U", p), format!("Exec={p} %U"));
        assert_eq!(
            parse_exec_line("Exec=env FOO=1 BAR=2 AppRun --flag %F", p),
            format!("Exec=env FOO=1 BAR=2 {p} --flag %F")
        );
        assert_eq!(
            parse_exec_line("Exec=\"/opt/my app/run\" %U", p),
            format!("Exec={p} %U")
        );
        assert_eq!(
            parse_exec_line("Exec=AppRun", "/a b/app.appimage"),
            "Exec=\"/a b/app.appimage\""
        );
        assert_eq!(parse_exec_line("Name=x", p), "Name=x");
    }

    #[test]
    fn update_key_replaces_or_inserts() {
        let mut t =
            String::from("[Desktop Entry]\nName=Old\nExec=x\n\n[Desktop Action a]\nName=Action\n");
        update_desktop_key(&mut t, "Name=New\n", "Name", "");
        update_desktop_key(&mut t, "Comment=Hi\n", "Comment", "");
        update_desktop_key(&mut t, "", APPIMAGE_VERSION, "abc123");
        update_desktop_key(&mut t, "", "Categories", ""); // nothing to do
        assert_eq!(
            t,
            "[Desktop Entry]\nName=New\nExec=x\nComment=Hi\nX-AppImage-Version=abc123\n\n[Desktop Action a]\nName=Action\n"
        );
        // Values with "\1" are copied literally (no back-reference expansion).
        update_desktop_key(&mut t, r"Exec=run \1 $1", "Exec", "");
        assert!(t.contains("Exec=run \\1 $1\n"));
    }

    #[test]
    fn refresh_from_new_appimage() {
        let mounted = "[Desktop Entry]\nName=xemu\nExec=xemu %U\nComment=New comment\nCategories=Game;\n\
                       X-AppImage-Version=0.8.141\n[Desktop Action a]\nExec=xemu --other\n";
        let out = refresh_contents(
            XEMU,
            mounted,
            "/home/user/Applications/xemu.appimage",
            "",
            "v0.8.141",
            "2026-12-20T00:00:00Z",
        );
        let e = DesktopEntry::parse(&out);
        assert_eq!(e.get("Exec"), "/home/user/Applications/xemu.appimage %U");
        assert_eq!(e.get("Comment"), "New comment");
        assert_eq!(e.get("Categories"), "Game;");
        assert_eq!(e.get(APPIMAGE_VERSION), "0.8.141");
        assert_eq!(e.get(UPDATE_CURRENT_VERSION), "v0.8.141");
        assert_eq!(e.get(UPDATE_CURRENT_DATE), "2026-12-20T00:00:00Z");
        // User settings untouched, icon path untouched.
        assert_eq!(
            e.updater_settings().0,
            DesktopEntry::parse(XEMU).updater_settings().0
        );
        assert_eq!(e.get("Icon"), "/home/user/Applications/.icons/xemu.svg");
    }

    #[test]
    fn refresh_without_any_version_drops_the_stale_one() {
        let current = "[Desktop Entry]\nName=Orca\nX-AppImage-Version=4c2499\nX-AppImage-BAL=true\n\n[Desktop Action a]\nX-AppImage-Version=keep\n";
        let mounted = "[Desktop Entry]\nName=Orca\nExec=AppRun %F\n";
        let out = refresh_contents(current, mounted, "/apps/orca.appimage", "", "", "");
        assert!(!out.contains("4c2499"), "{out}");
        assert!(
            out.contains("X-AppImage-Version=keep"),
            "other sections untouched: {out}"
        );
        // An update version still fills in.
        let out = refresh_contents(
            current,
            mounted,
            "/apps/orca.appimage",
            "2.3.1",
            "2.3.1",
            "",
        );
        assert_eq!(DesktopEntry::parse(&out).get(APPIMAGE_VERSION), "2.3.1");
    }
}
