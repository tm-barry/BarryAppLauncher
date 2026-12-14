//! Updaters: settings and presets, fetching release lists ([`fetch_releases`]), and
//! downloading/installing an update ([`install::update_appimage`]).

pub mod http;
pub mod install;
pub mod releases;

pub use releases::Release;

use crate::core::settings::{UpdateHeader, headers_for_url};

/// Keep releases whose `field` (a JSON path into the release) matches `pattern`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdaterFilter {
    pub field: String,
    pub pattern: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdaterSettings {
    /// `json` or `static`; empty means no updater.
    pub kind: String,
    pub url: String,
    pub version_field: String,
    pub version_pattern: String,
    pub download_field: String,
    pub download_pattern: String,
    pub date_field: String,
    pub filters: Vec<UpdaterFilter>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdaterPreset {
    pub name: String,
    pub settings: UpdaterSettings,
}

/// `UpdaterFactory::getDefaultPresets`.
pub fn default_presets() -> Vec<UpdaterPreset> {
    let github = |url: &str| UpdaterSettings {
        kind: "json".into(),
        url: url.into(),
        version_field: "tag_name".into(),
        download_field: "assets[*].browser_download_url".into(),
        download_pattern: r".*\.AppImage".into(),
        date_field: "published_at".into(),
        ..Default::default()
    };
    vec![
        UpdaterPreset {
            name: "GitHub-Latest".into(),
            settings: github("https://api.github.com/repos/{owner}/{repo}/releases/latest"),
        },
        UpdaterPreset {
            name: "GitHub-Prerelease".into(),
            settings: UpdaterSettings {
                filters: vec![UpdaterFilter {
                    field: "prerelease".into(),
                    pattern: "true".into(),
                }],
                ..github("https://api.github.com/repos/{owner}/{repo}/releases")
            },
        },
    ]
}

/// The `{placeholder}` names in a preset URL template, in order, without repeats.
pub fn preset_placeholders(template: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else { break };
        let name = &after[..end];
        if name.is_empty() {
            rest = &after[end + 1..];
            continue;
        }
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
        rest = &after[end + 1..];
    }
    names
}

/// JavaScript's `encodeURIComponent`, as the Qt preset dialog used.
pub fn encode_uri_component(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Fills a preset URL template: each `{name}` becomes its value, URI-encoded.
pub fn fill_preset_url(template: &str, values: &[(String, String)]) -> String {
    values
        .iter()
        .fold(template.to_string(), |url, (name, value)| {
            url.replace(&format!("{{{name}}}"), &encode_uri_component(value))
        })
}

/// Releases from an updater, with problems reported along the way.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FetchResult {
    pub releases: Vec<Release>,
    pub errors: Vec<String>,
}

/// Fetches and parses the release list for `settings` (a `json` feed, or the headers of a
/// `static` download URL), marking the latest release and those newer than
/// `current_version` / `current_date`. Blocking. Unknown updater kinds give no releases.
pub fn fetch_releases(
    settings: &UpdaterSettings,
    current_version: &str,
    current_date: &str,
    headers: &[UpdateHeader],
) -> FetchResult {
    let url = settings.url.as_str();
    let send: Vec<&UpdateHeader> = headers_for_url(headers, url).collect();
    let fetched = match settings.kind.as_str() {
        "json" => http::get(url, &send),
        "static" => http::head_as_json(url, &send),
        _ => return FetchResult::default(),
    };

    let mut result = FetchResult::default();
    match fetched {
        Ok(f) if (200..300).contains(&f.status) => {
            let (releases, errors) = if settings.kind == "json" {
                releases::parse_json_releases(&f.body, settings)
            } else {
                releases::parse_static_releases(&f.body, settings)
            };
            result.releases = releases;
            result.errors = errors;
        }
        Ok(f) => result.errors.push(api_error(f.status, &f.body)),
        Err(e) => result
            .errors
            .push(format!("API Error (0): Request failed with status 0: {e}")),
    }
    releases::mark_releases(&mut result.releases, current_version, current_date);
    result
}

/// `API Error (403): Request failed with status 403: <message from the JSON body>`.
fn api_error(status: u16, body: &[u8]) -> String {
    let mut message = format!("Request failed with status {status}");
    if let Ok(serde_json::Value::Object(obj)) = serde_json::from_slice::<serde_json::Value>(body)
        && let Some(m) = obj.get("message")
    {
        message.push_str(": ");
        message.push_str(m.as_str().unwrap_or(""));
    }
    format!("API Error ({status}): {message}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn preset_templates() {
        let t = "https://api.github.com/repos/{owner}/{repo}/releases?x={owner}&{}";
        assert_eq!(preset_placeholders(t), ["owner", "repo"]);
        assert_eq!(
            preset_placeholders("no placeholders {"),
            Vec::<String>::new()
        );
        let values = [
            ("owner".to_string(), "tm barry".to_string()),
            ("repo".to_string(), "a/b".to_string()),
        ];
        assert_eq!(
            fill_preset_url(t, &values),
            "https://api.github.com/repos/tm%20barry/a%2Fb/releases?x=tm%20barry&{}"
        );
        assert_eq!(
            encode_uri_component("Ab9-_.!~*'()é?"),
            "Ab9-_.!~*'()%C3%A9%3F"
        );
    }

    use super::*;
    use http::test_server::serve;

    fn feed_settings(base: &str, path: &str) -> UpdaterSettings {
        UpdaterSettings {
            kind: "json".into(),
            url: format!("{base}{path}"),
            version_field: "tag_name".into(),
            download_field: "assets[*].browser_download_url".into(),
            download_pattern: r".*\.AppImage".into(),
            date_field: "published_at".into(),
            ..Default::default()
        }
    }

    #[test]
    fn fetch_json_feed() {
        let feed = br#"[
            {"tag_name":"v2","published_at":"2025-02-01T00:00:00Z","assets":[{"browser_download_url":"https://x/2.AppImage"}]},
            {"tag_name":"v1","published_at":"2025-01-01T00:00:00Z","assets":[{"browser_download_url":"https://x/1.AppImage"}]}
        ]"#;
        let base = serve(vec![("/releases", 200, vec![], feed.to_vec())]);
        let settings = feed_settings(&base, "/releases");
        let r = fetch_releases(&settings, "v1", "2025-01-01T00:00:00Z", &[]);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.releases.len(), 2);
        assert!(r.releases[0].is_latest && r.releases[0].is_new);
        assert!(!r.releases[1].is_new);
        // Qt behaviour: same version but no stored date falls back to dates, so it counts as new.
        assert!(fetch_releases(&settings, "v1", "", &[]).releases[1].is_new);
    }

    #[test]
    fn fetch_reports_api_errors() {
        let body = br#"{"message":"API rate limit exceeded"}"#.to_vec();
        let base = serve(vec![("/limited", 403, vec![], body)]);
        let r = fetch_releases(&feed_settings(&base, "/limited"), "", "", &[]);
        assert!(r.releases.is_empty());
        assert_eq!(
            r.errors,
            ["API Error (403): Request failed with status 403: API rate limit exceeded"]
        );

        let r = fetch_releases(&feed_settings("http://127.0.0.1:1", "/x"), "", "", &[]);
        assert!(
            r.errors[0].starts_with("API Error (0): Request failed with status 0"),
            "{:?}",
            r.errors
        );
    }

    #[test]
    fn fetch_static() {
        let modified = ("Last-Modified", "Thu, 06 Feb 2025 13:18:18 GMT".to_string());
        let base = serve(vec![("/app.AppImage", 200, vec![modified], b"x".to_vec())]);
        let settings = UpdaterSettings {
            kind: "static".into(),
            url: format!("{base}/app.AppImage"),
            date_field: "Last-Modified".into(),
            ..Default::default()
        };
        let r = fetch_releases(&settings, "", "Wed, 05 Feb 2025 00:00:00 GMT", &[]);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.releases.len(), 1);
        assert_eq!(r.releases[0].download, settings.url);
        assert!(r.releases[0].is_new);
    }

    #[test]
    fn headers_only_go_to_matching_sites() {
        // The test server echoes the request headers back in `X-Echo`; a static fetch exposes it.
        let base = serve(vec![("/app.AppImage", 200, vec![], b"x".to_vec())]);
        let headers = [
            UpdateHeader {
                website: "127.0.0.1".into(),
                header: "X-Mine".into(),
                value: "yes".into(),
            },
            UpdateHeader {
                website: "api.github.com".into(),
                header: "Authorization".into(),
                value: "token T".into(),
            },
        ];
        let settings = UpdaterSettings {
            kind: "static".into(),
            url: format!("{base}/app.AppImage"),
            date_field: "x-echo".into(),
            ..Default::default()
        };
        let echoed = fetch_releases(&settings, "", "", &headers).releases[0]
            .date
            .to_lowercase();
        assert!(echoed.contains("x-mine: yes"), "{echoed}");
        assert!(!echoed.contains("authorization"), "{echoed}");
    }

    #[test]
    fn unknown_kind_does_nothing() {
        let settings = UpdaterSettings {
            url: "http://127.0.0.1:1".into(),
            ..Default::default()
        };
        assert_eq!(
            fetch_releases(&settings, "", "", &[]),
            FetchResult::default()
        );
    }
}
