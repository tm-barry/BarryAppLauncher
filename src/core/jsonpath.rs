//! Port of `JsonUtil::getValuesByPath`: the small path language used in updater settings.
//!
//! Segments are separated by `.` (outside brackets) and each may end with:
//! - `[*]`: every element of the array
//! - `[n]`: element `n`
//! - `[rx:field:pattern,field2:pattern2,...]` (or `regex:`): elements whose `field` matches
//!   every pattern; with no field, the element itself (if it's a string) is matched.
//!
//! A segment with an empty key applies to the current value itself, so `[*]` on a root array
//! expands it. Filters are separated by commas outside any `()`, `{}` or `[]` of the patterns
//! (Qt split on every comma, so `\d{1,3}` couldn't be written); `\,` is a literal comma.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::pattern::Pattern;

#[derive(Debug, Default)]
pub struct PathResult<'a> {
    pub values: Vec<&'a Value>,
    /// Problems Qt reported through `ErrorManager` while carrying on (e.g. index out of range).
    pub errors: Vec<String>,
}

pub fn get_values_by_path<'a>(root: &'a Value, path: &str) -> PathResult<'a> {
    static INDEX_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.*)\[([0-9]+)\]$").unwrap());
    static MULTI_REGEX_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(.*)\[(?:regex|rx):([^:,]*):(.*)\]$").unwrap());

    let mut result = PathResult {
        values: vec![root],
        errors: Vec::new(),
    };
    if path.is_empty() {
        return result;
    }

    for raw_seg in split_path_preserve_brackets(path) {
        let seg = raw_seg.trim();
        let is_wildcard = seg.ends_with("[*]");
        let mut array_index: Option<usize> = None;
        let mut filters: Vec<(String, Pattern)> = Vec::new();
        let mut key = seg;

        if let Some(m) = INDEX_RE.captures(seg) {
            key = m.get(1).unwrap().as_str();
            // QString::toInt gives 0 on overflow.
            array_index = Some(m[2].parse::<i32>().unwrap_or(0) as usize);
        } else if let Some(m) = MULTI_REGEX_RE.captures(seg) {
            key = m.get(1).unwrap().as_str();
            let combined = format!("{}:{}", &m[2], &m[3]);
            for f in split_filters(&combined)
                .into_iter()
                .filter(|f| !f.is_empty())
            {
                let f = f.trim();
                let (field, pattern) = match f.split_once(':') {
                    Some((field, pattern)) => (field.trim(), pattern.trim()),
                    None => ("", f),
                };
                filters.push((field.to_string(), Pattern::new(pattern)));
            }
        } else if is_wildcard {
            key = &seg[..seg.len() - 3];
        }

        let mut next = Vec::new();
        for &val in &result.values {
            let child: Option<&Value> = match val {
                Value::Object(obj) if !key.is_empty() => obj.get(key),
                Value::Array(_) if key.is_empty() => Some(val),
                _ => None,
            };
            let child_array = child.and_then(Value::as_array);

            if let (true, Some(arr)) = (is_wildcard, child_array) {
                next.extend(arr.iter());
            } else if let (Some(index), Some(arr)) = (array_index, child_array) {
                match arr.get(index) {
                    Some(v) => next.push(v),
                    None => result
                        .errors
                        .push(format!("Index {index} out of range for key {key}")),
                }
            } else if let (false, Some(arr)) = (filters.is_empty(), child_array) {
                next.extend(arr.iter().filter(|item| matches_filters(item, &filters)));
            } else if array_index.is_none() && !is_wildcard && filters.is_empty() {
                next.extend(child);
            }
        }

        result.values = next;
        if result.values.is_empty() {
            break;
        }
    }
    result
}

fn matches_filters(item: &Value, filters: &[(String, Pattern)]) -> bool {
    if !item.is_object() && !item.is_string() {
        return false;
    }
    filters.iter().all(|(field, pattern)| {
        let field_value = match item.as_object().and_then(|o| o.get(field)) {
            Some(v) if !field.is_empty() => to_qjson_string(v),
            _ => to_qjson_string(item), // fall back to the whole value
        };
        pattern.is_match(field_value)
    })
}

/// `JsonUtil::splitPathPreserveBrackets`: split on `.` outside brackets, dropping empty parts.
pub fn split_path_preserve_brackets(path: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut level = 0i32;
    let mut start = 0;
    let mut escaped = false;
    for (i, c) in path.char_indices() {
        // Inside brackets (a filter's patterns), `\[` and `\]` don't count.
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' if level > 0 => escaped = true,
            '[' => level += 1,
            ']' => level -= 1,
            '.' if level == 0 => {
                if i > start {
                    segments.push(&path[start..i]);
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < path.len() {
        segments.push(&path[start..]);
    }
    segments
}

/// Splits `field:pattern,field2:pattern2` on the commas between filters: those outside any
/// `()`, `{}` or `[]` of the patterns and not escaped. So a pattern can contain `\d{1,3}`,
/// `(a|b,c)` or `[,;]`; `\,` (a literal comma in a regex) never separates.
fn split_filters(combined: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = 0i32; // () and {}
    let mut class: Option<usize> = None; // start of a [...] character class
    let mut escaped = false;
    for (i, c) in combined.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
            continue;
        }
        if let Some(open) = class {
            // `]` right after `[` or `[^` is a literal, as in regex.
            let first = &combined[open + 1..i];
            if c == ']' && !first.is_empty() && first != "^" {
                class = None;
            }
            continue;
        }
        match c {
            '[' => class = Some(i),
            '(' | '{' => depth += 1,
            ')' | '}' => depth = (depth - 1).max(0),
            ',' if depth == 0 => {
                parts.push(&combined[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&combined[start..]);
    parts
}

/// `QJsonValue::toString()`: the string, or empty for anything that isn't a string.
pub fn to_qjson_string(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

/// `QJsonValue::toVariant().toString()`, used by the updaters to read version/date fields:
/// strings as-is, booleans as `true`/`false`, numbers in decimal, anything else empty.
pub fn to_variant_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Null | Value::Array(_) | Value::Object(_) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn strings(root: &Value, path: &str) -> Vec<String> {
        get_values_by_path(root, path)
            .values
            .into_iter()
            .map(to_variant_string)
            .collect()
    }

    fn github_release() -> Value {
        json!({
            "tag_name": "v0.8.140",
            "name": "xemu 0.8.140",
            "prerelease": false,
            "published_at": "2026-12-05T23:09:03Z",
            "assets": [
                { "name": "xemu-0.8.140-dbg-x86_64.AppImage",
                  "browser_download_url": "https://example.com/xemu-0.8.140-dbg-x86_64.AppImage" },
                { "name": "xemu-0.8.140-x86_64.AppImage",
                  "browser_download_url": "https://example.com/xemu-0.8.140-x86_64.AppImage" },
                { "name": "xemu-win-x86_64.zip",
                  "browser_download_url": "https://example.com/xemu-win-x86_64.zip" }
            ]
        })
    }

    #[test]
    fn empty_path_returns_root() {
        let v = json!({"a": 1});
        assert_eq!(get_values_by_path(&v, "").values, vec![&v]);
    }

    #[test]
    fn plain_keys() {
        let r = github_release();
        assert_eq!(strings(&r, "tag_name"), ["v0.8.140"]);
        assert_eq!(strings(&r, "published_at"), ["2026-12-05T23:09:03Z"]);
        assert_eq!(strings(&r, "prerelease"), ["false"]);
        assert!(strings(&r, "missing").is_empty());
    }

    #[test]
    fn wildcard_download_field() {
        let r = github_release();
        assert_eq!(strings(&r, "assets[*].browser_download_url").len(), 3);
    }

    #[test]
    fn index() {
        let r = github_release();
        assert_eq!(
            strings(&r, "assets[1].name"),
            ["xemu-0.8.140-x86_64.AppImage"]
        );
        let res = get_values_by_path(&r, "assets[9].name");
        assert!(res.values.is_empty());
        assert_eq!(res.errors, ["Index 9 out of range for key assets"]);
    }

    #[test]
    fn regex_filters() {
        let r = github_release();
        assert_eq!(
            strings(
                &r,
                r"assets[rx:name:.*\.AppImage,name:^((?!-dbg-).)*$].browser_download_url"
            ),
            ["https://example.com/xemu-0.8.140-x86_64.AppImage"]
        );
        assert_eq!(
            strings(&r, r"assets[regex:name:\.zip$].name"),
            ["xemu-win-x86_64.zip"]
        );
        // Filter on a field the element doesn't have: falls back to the element (an object → "").
        assert!(strings(&r, "assets[rx:nope:x].name").is_empty());
    }

    #[test]
    fn regex_filter_on_string_array() {
        let v = json!({"files": ["a.AppImage", "b.zip"]});
        assert_eq!(strings(&v, r"files[rx::\.zip$]"), ["b.zip"]);
    }

    #[test]
    fn root_array() {
        let v = json!([{"tag_name": "a"}, {"tag_name": "b"}]);
        assert_eq!(strings(&v, "[*].tag_name"), ["a", "b"]);
        assert_eq!(strings(&v, "[1].tag_name"), ["b"]);
        assert_eq!(get_values_by_path(&v, "[*]").values.len(), 2);
    }

    #[test]
    fn null_is_kept_missing_is_not() {
        let v = json!({"a": null});
        assert_eq!(get_values_by_path(&v, "a").values, vec![&Value::Null]);
        assert!(get_values_by_path(&v, "b").values.is_empty());
    }

    #[test]
    fn non_array_with_index_or_wildcard_gives_nothing() {
        let v = json!({"a": {"b": 1}});
        assert!(get_values_by_path(&v, "a[*]").values.is_empty());
        assert!(get_values_by_path(&v, "a[0]").values.is_empty());
    }

    #[test]
    fn split_keeps_dots_in_brackets() {
        assert_eq!(
            split_path_preserve_brackets(r"assets[rx:name:.*\.AppImage].url"),
            [r"assets[rx:name:.*\.AppImage]", "url"]
        );
        assert_eq!(split_path_preserve_brackets("a..b."), ["a", "b"]);
    }

    #[test]
    fn variant_strings() {
        assert_eq!(to_variant_string(&json!(true)), "true");
        assert_eq!(to_variant_string(&json!(42)), "42");
        assert_eq!(to_variant_string(&json!(1.5)), "1.5");
        assert_eq!(to_variant_string(&json!(null)), "");
        assert_eq!(to_variant_string(&json!({"a": 1})), "");
    }

    #[test]
    fn filter_commas_inside_patterns() {
        assert_eq!(split_filters("name:a,tag:b"), ["name:a", "tag:b"]);
        assert_eq!(split_filters(r"name:\d{1,3}"), [r"name:\d{1,3}"]);
        assert_eq!(
            split_filters("name:(a|b,c),tag:x"),
            ["name:(a|b,c)", "tag:x"]
        );
        assert_eq!(split_filters("name:[,;]x,tag:y"), ["name:[,;]x", "tag:y"]);
        assert_eq!(split_filters("name:[],]x,tag:y"), ["name:[],]x", "tag:y"]);
        assert_eq!(split_filters("name:[^],]x,tag:y"), ["name:[^],]x", "tag:y"]);
        assert_eq!(split_filters(r"name:a\,b,tag:y"), [r"name:a\,b", "tag:y"]);
        assert_eq!(split_filters(r"name:\(,tag:y"), [r"name:\(", "tag:y"]);
        assert_eq!(split_filters("name:a,"), ["name:a", ""]);
    }

    #[test]
    fn filters_with_commas_in_paths() {
        let v: Value = serde_json::from_str(
            r#"{"assets":[{"name":"app-1.AppImage","url":"u1"},{"name":"app-1234.AppImage","url":"u2"},{"name":"a,b.AppImage","url":"u3"}]}"#,
        )
        .unwrap();
        assert_eq!(strings(&v, r"assets[rx:name:^app-\d{1,3}\.].url"), ["u1"]);
        assert_eq!(
            strings(&v, r"assets[rx:name:a\,b,name:AppImage$].url"),
            ["u3"]
        );
        assert_eq!(
            strings(&v, r"assets[rx:name:^[^,]*$,name:1234].url"),
            ["u2"]
        );
        // An escaped bracket doesn't end the filter.
        assert_eq!(
            strings(&v, r"assets[rx:name:^[^\],]*$,name:-1\.].url"),
            ["u1"]
        );
    }
}
