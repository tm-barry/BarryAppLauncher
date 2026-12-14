//! Turning a release feed into a list of releases (ports of `JsonUpdater::parseData`,
//! `StaticUpdater::parseData` and `IUpdater::markReleases` / `isNewRelease`). No networking.

use std::cmp::Ordering;

use serde_json::Value;

use super::UpdaterSettings;
use crate::core::dates::parse_date_time;
use crate::core::jsonpath::{get_values_by_path, to_variant_string};
use crate::core::pattern::Pattern;
use crate::core::version::compare_versions;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Release {
    pub download: String,
    pub version: String,
    pub date: String,
    /// Newer than the installed version (or date).
    pub is_new: bool,
    /// The highest version (then latest date) in the list.
    pub is_latest: bool,
}

/// Releases from a JSON feed (e.g. the GitHub releases API), plus problems that were reported
/// along the way without stopping the parse.
pub fn parse_json_releases(data: &[u8], settings: &UpdaterSettings) -> (Vec<Release>, Vec<String>) {
    let mut errors = Vec::new();
    let root: Value = match serde_json::from_slice(data) {
        Ok(v @ (Value::Array(_) | Value::Object(_))) => v,
        Ok(_) => return (Vec::new(), vec!["Unexpected JSON structure".into()]),
        Err(e) => return (Vec::new(), vec![format!("JSON parse error: {e}")]),
    };

    let download_re = Pattern::new(&settings.download_pattern);
    if !download_re.is_valid() {
        errors.push(format!(
            "Invalid download regex: {}",
            settings.download_pattern
        ));
    }
    let version_re = version_pattern(settings, &mut errors);

    // A root array is a list of releases; a root object is a single release.
    let candidates: Vec<&Value> = match &root {
        Value::Array(items) => items.iter().collect(),
        _ => vec![&root],
    };

    let mut releases = Vec::new();
    for release in candidates.into_iter().filter(|v| v.is_object()) {
        let included = settings.filters.iter().all(|f| {
            let value = first_value(release, &f.field, &mut errors);
            let re = Pattern::new(&f.pattern);
            re.is_valid() && re.is_match(&value)
        });
        if !included {
            continue;
        }

        let version = extract_version(release, settings, &version_re, &mut errors);
        let date = first_value(release, &settings.date_field, &mut errors);

        let found = get_values_by_path(release, &settings.download_field);
        errors.extend(found.errors);
        let download = found
            .values
            .iter()
            .filter_map(|v| v.as_str())
            .find(|url| download_re.is_empty() || download_re.is_match(url))
            .unwrap_or_default()
            .to_string();

        if !download.is_empty() {
            releases.push(Release {
                download,
                version,
                date,
                ..Default::default()
            });
        }
    }
    (releases, errors)
}

/// The single "release" of a static download URL: `data` is the JSON object built from the
/// HEAD response's headers (plus `url`, the final URL after redirects, and `status`).
pub fn parse_static_releases(
    data: &[u8],
    settings: &UpdaterSettings,
) -> (Vec<Release>, Vec<String>) {
    let mut errors = Vec::new();
    let root: Value = match serde_json::from_slice(data) {
        Ok(v @ (Value::Array(_) | Value::Object(_))) => v,
        Ok(_) => {
            return (
                Vec::new(),
                vec!["Unexpected static header structure".into()],
            );
        }
        Err(e) => return (Vec::new(), vec![format!("Static headers parse error: {e}")]),
    };
    // QJsonValue::toObject() on an array gives an empty object.
    let obj = if root.is_object() {
        root
    } else {
        Value::Object(Default::default())
    };

    let version_re = version_pattern(settings, &mut errors);
    let version = extract_version(&obj, settings, &version_re, &mut errors);
    let date = first_value(&obj, &settings.date_field, &mut errors);
    let download = first_value(&obj, "url", &mut errors);

    let releases = if download.is_empty() {
        Vec::new()
    } else {
        vec![Release {
            download,
            version,
            date,
            ..Default::default()
        }]
    };
    (releases, errors)
}

fn version_pattern(settings: &UpdaterSettings, errors: &mut Vec<String>) -> Pattern {
    let re = Pattern::new(&settings.version_pattern);
    if !re.is_valid() {
        errors.push(format!(
            "Invalid version regex: {}",
            settings.version_pattern
        ));
    }
    re
}

/// The first value at `path`, as `QJsonValue::toVariant().toString()` would give it.
fn first_value(obj: &Value, path: &str, errors: &mut Vec<String>) -> String {
    let found = get_values_by_path(obj, path);
    errors.extend(found.errors);
    found
        .values
        .first()
        .map(|v| to_variant_string(v))
        .unwrap_or_default()
}

/// The version field, narrowed by the version pattern: its first group if that matched
/// something, else the whole match. Unchanged when the pattern doesn't match.
fn extract_version(
    obj: &Value,
    settings: &UpdaterSettings,
    re: &Pattern,
    errors: &mut Vec<String>,
) -> String {
    let found = get_values_by_path(obj, &settings.version_field);
    errors.extend(found.errors);
    let Some(first) = found.values.first() else {
        return String::new();
    };
    let version = to_variant_string(first);
    if re.is_empty() {
        return version;
    }
    match re.captured(&version, 1) {
        Some(group) if !group.is_empty() => group,
        Some(_) => re.captured(&version, 0).unwrap_or(version),
        None => version,
    }
}

/// `IUpdater::markReleases`: flags the latest release (the first one with the highest version,
/// then date) and every release newer than what's installed.
pub fn mark_releases(releases: &mut [Release], current_version: &str, current_date: &str) {
    // std::max_element: the first element that nothing after it is "greater" than.
    let less = |a: &Release, b: &Release| match compare_versions(&a.version, &b.version) {
        Ordering::Equal => parse_date_time(&a.date) < parse_date_time(&b.date), // invalid < valid
        cmp => cmp == Ordering::Less,
    };
    let mut latest: Option<usize> = None;
    for i in 0..releases.len() {
        if latest.is_none_or(|l| less(&releases[l], &releases[i])) {
            latest = Some(i);
        }
    }
    if let Some(i) = latest {
        releases[i].is_latest = true;
    }
    for r in releases.iter_mut() {
        r.is_new = is_new_release(r, current_version, current_date);
    }
}

/// `IUpdater::isNewRelease`: compares versions if there's an installed version, else dates.
/// A release with a date is new when nothing is known about the installed one.
pub fn is_new_release(release: &Release, current_version: &str, current_date: &str) -> bool {
    if !current_version.is_empty() {
        match compare_versions(&release.version, current_version) {
            Ordering::Less => return false,
            Ordering::Greater => return true,
            Ordering::Equal => {}
        }
    }
    match (
        parse_date_time(&release.date),
        parse_date_time(current_date),
    ) {
        (Some(r), Some(c)) => r > c,
        (Some(_), None) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::updater::{UpdaterFilter, default_presets};

    const XEMU_LATEST: &[u8] = include_bytes!("../../../tests/fixtures/updater/xemu-latest.json");
    const SHADPS4_RELEASES: &[u8] =
        include_bytes!("../../../tests/fixtures/updater/shadps4-qtlauncher-releases.json");

    fn xemu_settings() -> UpdaterSettings {
        UpdaterSettings {
            kind: "json".into(),
            version_field: "tag_name".into(),
            download_field: "assets[*].browser_download_url".into(),
            download_pattern: r"xemu-(?!.*-dbg-).*-x86_64\.AppImage".into(),
            date_field: "published_at".into(),
            ..Default::default()
        }
    }

    #[test]
    fn github_latest_with_lookahead_pattern() {
        let (releases, errors) = parse_json_releases(XEMU_LATEST, &xemu_settings());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(releases.len(), 1);
        let r = &releases[0];
        assert!(
            r.download.ends_with("-x86_64.AppImage") && !r.download.contains("-dbg-"),
            "{}",
            r.download
        );
        assert!(r.version.starts_with('v'));
        assert!(parse_date_time(&r.date).is_some());
    }

    #[test]
    fn release_list_with_version_pattern_and_zip() {
        // As configured in shadps4-qt-launcher.desktop.
        let settings = UpdaterSettings {
            kind: "json".into(),
            version_field: "name".into(),
            version_pattern: "shadPS4QtLauncher-(.*)".into(),
            download_field: "assets[*].browser_download_url".into(),
            download_pattern: r"shadPS4QtLauncher-linux.*\.zip".into(),
            date_field: "published_at".into(),
            ..Default::default()
        };
        let (mut releases, errors) = parse_json_releases(SHADPS4_RELEASES, &settings);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(releases.len(), 1);
        let r = &releases[0];
        assert_eq!(r.version, "2026-12-12-588d2e3"); // the release name, narrowed by the pattern
        assert!(
            r.download.ends_with(".zip") && r.download.contains("linux"),
            "{}",
            r.download
        );

        // The values stored in the real shadps4-qt-launcher.desktop: already installed.
        mark_releases(&mut releases, "2026-12-12-588d2e3", "2026-12-12T13:45:20Z");
        assert!(releases[0].is_latest);
        assert!(!releases[0].is_new);
        // An older install sees it as new.
        mark_releases(&mut releases, "2026-12-01-0000000", "2026-12-01T00:00:00Z");
        assert!(releases[0].is_new);
    }

    #[test]
    fn prerelease_preset_filter() {
        // Filters read booleans as "true"/"false".
        let mut settings = default_presets()[1].settings.clone();
        settings.download_pattern = ".*".into();
        let data = br#"[
            {"tag_name":"v2-beta","prerelease":true,"published_at":"2025-01-02T00:00:00Z",
             "assets":[{"browser_download_url":"https://x/2.AppImage"}]},
            {"tag_name":"v1","prerelease":false,"published_at":"2025-01-01T00:00:00Z",
             "assets":[{"browser_download_url":"https://x/1.AppImage"}]}
        ]"#;
        let (releases, _) = parse_json_releases(data, &settings);
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].version, "v2-beta");
    }

    #[test]
    fn invalid_patterns_are_reported() {
        let mut settings = xemu_settings();
        settings.download_pattern = "([bad".into();
        settings.version_pattern = "(also bad".into();
        settings.filters = vec![UpdaterFilter {
            field: "tag_name".into(),
            pattern: ".*".into(),
        }];
        let (releases, errors) = parse_json_releases(XEMU_LATEST, &settings);
        assert!(
            releases.is_empty(),
            "an invalid download pattern matches nothing"
        );
        assert_eq!(errors.len(), 2);

        let (_, errors) = parse_json_releases(b"not json", &settings);
        assert!(errors[0].starts_with("JSON parse error"));
        let (_, errors) = parse_json_releases(b"42", &settings);
        assert_eq!(errors, ["Unexpected JSON structure"]);
    }

    #[test]
    fn version_pattern_whole_match_when_group_empty() {
        let mut settings = xemu_settings();
        settings.download_pattern = String::new();
        settings.version_pattern = r"\d+\.\d+(x)?".into();
        let data = br#"{"tag_name":"release 1.2.3","assets":[{"browser_download_url":"u"}]}"#;
        assert_eq!(parse_json_releases(data, &settings).0[0].version, "1.2");
        settings.version_pattern = "nomatch".into();
        assert_eq!(
            parse_json_releases(data, &settings).0[0].version,
            "release 1.2.3"
        );
    }

    #[test]
    fn static_headers() {
        let settings = UpdaterSettings {
            kind: "static".into(),
            date_field: "last-modified".into(),
            version_field: "etag".into(),
            version_pattern: r#""?([0-9a-f]+)"#.into(),
            ..Default::default()
        };
        let data = br#"{"last-modified":"Thu, 06 Feb 2025 13:18:18 GMT","etag":"\"abc123\"",
                        "url":"https://cdn.example.com/App-latest.AppImage","status":200}"#;
        let (releases, errors) = parse_static_releases(data, &settings);
        assert!(errors.is_empty());
        assert_eq!(
            releases,
            [Release {
                download: "https://cdn.example.com/App-latest.AppImage".into(),
                version: "abc123".into(),
                date: "Thu, 06 Feb 2025 13:18:18 GMT".into(),
                ..Default::default()
            }]
        );
        assert!(
            parse_static_releases(br#"{"status":404}"#, &settings)
                .0
                .is_empty()
        );
    }

    fn rel(version: &str, date: &str) -> Release {
        Release {
            version: version.into(),
            date: date.into(),
            ..Default::default()
        }
    }

    #[test]
    fn latest_is_first_max() {
        let mut rs = [
            rel("v1.0", "2025-01-01"),
            rel("v1.1", "2025-01-01"),
            rel("v1.1", "2025-01-01"),
        ];
        mark_releases(&mut rs, "", "");
        assert_eq!(
            rs.iter().map(|r| r.is_latest).collect::<Vec<_>>(),
            [false, true, false]
        );

        // Same version: later date wins; a missing date loses to any date.
        let mut rs = [
            rel("nightly", ""),
            rel("nightly", "2025-01-02"),
            rel("nightly", "2025-01-01"),
        ];
        mark_releases(&mut rs, "", "");
        assert!(rs[1].is_latest);
    }

    #[test]
    fn new_release_rules() {
        assert!(is_new_release(&rel("v1.1", ""), "v1.0", ""));
        assert!(!is_new_release(
            &rel("v0.9", "2030-01-01"),
            "v1.0",
            "2020-01-01"
        ));
        // Equal versions fall back to dates.
        assert!(is_new_release(
            &rel("v1.0", "2025-01-02"),
            "v1.0",
            "2025-01-01"
        ));
        assert!(!is_new_release(
            &rel("v1.0", "2025-01-01"),
            "v1.0",
            "2025-01-01"
        ));
        // Nothing installed known: any dated release is new.
        assert!(is_new_release(&rel("v1.0", "2025-01-01"), "", ""));
        assert!(!is_new_release(&rel("v1.0", ""), "", ""));
    }
}
