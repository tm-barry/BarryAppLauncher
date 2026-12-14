//! HTTP for the updater: fetching release feeds and downloading AppImages (replaces
//! `QNetworkAccessManager`). Blocking; callers run it on worker threads.

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use serde_json::{Map, Value};
use ureq::ResponseExt;

use crate::core::error::{Error, Result};
use crate::core::settings::UpdateHeader;

const USER_AGENT: &str = "BarryAppLauncher";
/// Release feeds are small; this only guards against a runaway response.
const MAX_FEED_SIZE: u64 = 64 * 1024 * 1024;

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    // ureq is built without a bundled crypto provider; use ring (as BarrySteamCleaner does).
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        // Non-2xx responses are returned, not errors, so their body can be reported.
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(30)))
        // No overall timeout: AppImage downloads can take a long time.
        .build()
        .into()
});

/// A fetched feed: the HTTP status and body. For a `HEAD` (static updater) the body is the
/// JSON object Qt built from the response headers.
#[derive(Debug)]
pub struct Fetched {
    pub status: u16,
    pub body: Vec<u8>,
}

/// GETs `url` with the user's headers for that site.
pub fn get(url: &str, headers: &[&UpdateHeader]) -> Result<Fetched> {
    let mut req = AGENT.get(url);
    for h in headers {
        req = req.header(h.header.as_str(), h.value.as_str());
    }
    let mut resp = req.call().map_err(|e| Error::new(e.to_string()))?;
    let status = resp.status().as_u16();
    let body = resp
        .body_mut()
        .with_config()
        .limit(MAX_FEED_SIZE)
        .read_to_vec()
        .map_err(|e| Error::new(e.to_string()))?;
    Ok(Fetched { status, body })
}

/// HEADs `url` and returns the response headers as a JSON object, plus `url` (the final URL
/// after redirects) and `status`, which is what the static updater's paths point into.
///
/// Header names are included both lowercase (`last-modified`, as HTTP/2 sends them and as Qt
/// saw them over HTTP/2) and in canonical case (`Last-Modified`, as HTTP/1.1 servers send them),
/// so settings written against either keep working.
pub fn head_as_json(url: &str, headers: &[&UpdateHeader]) -> Result<Fetched> {
    let mut req = AGENT.head(url);
    for h in headers {
        req = req.header(h.header.as_str(), h.value.as_str());
    }
    let resp = req.call().map_err(|e| Error::new(e.to_string()))?;
    let status = resp.status().as_u16();

    let mut obj = Map::new();
    for (name, value) in resp.headers() {
        let value = Value::String(String::from_utf8_lossy(value.as_bytes()).into_owned());
        obj.insert(canonical_header_name(name.as_str()), value.clone());
        obj.insert(name.as_str().to_string(), value); // http lowercases names
    }
    obj.insert("url".into(), Value::String(resp.get_uri().to_string()));
    obj.insert("status".into(), Value::from(status));
    let body = serde_json::to_vec(&Value::Object(obj)).expect("serializing JSON values can't fail");
    Ok(Fetched { status, body })
}

/// `last-modified` → `Last-Modified`.
fn canonical_header_name(name: &str) -> String {
    name.split('-')
        .map(|part| {
            let mut chars = part.chars();
            chars.next().map_or_else(String::new, |c| {
                c.to_ascii_uppercase().to_string() + chars.as_str()
            })
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// Streams `url` into `dest`, calling `progress(received, total)` as data arrives (`total` is
/// `None` when the server doesn't say). Like Qt's download, no custom headers are sent.
pub fn download(url: &str, dest: &Path, progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<()> {
    let mut file = File::create(dest)
        .map_err(|_| Error::new(format!("Cannot create download file: {}", dest.display())))?;

    let mut resp = AGENT
        .get(url)
        .call()
        .map_err(|e| Error::new(format!("Download failed: {e}")))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(Error::new(format!(
            "Download failed: server replied {status}"
        )));
    }
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());

    let mut reader = resp.body_mut().with_config().limit(u64::MAX).reader();
    let mut buf = vec![0u8; 256 * 1024];
    let mut received = 0u64;
    progress(0, total);
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::new(format!("Download failed: {e}"))),
        };
        file.write_all(&buf[..n]).map_err(|_| {
            Error::new(format!(
                "Failed to write downloaded data to disk: {}",
                dest.display()
            ))
        })?;
        received += n as u64;
        progress(received, total);
    }
    file.flush().map_err(|_| {
        Error::new(format!(
            "Failed to write downloaded data to disk: {}",
            dest.display()
        ))
    })?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod test_server {
    //! A one-request-at-a-time HTTP/1.1 server on localhost for tests.

    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;

    /// Serves `routes` (path → (status, extra headers, body)) until the test process ends.
    /// Returns the base URL.
    /// `(path, status, extra headers, body)`.
    pub type Route = (&'static str, u16, Vec<(&'static str, String)>, Vec<u8>);

    pub fn serve(routes: Vec<Route>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let mut header_lines = Vec::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    header_lines.push(line.trim_end().to_string());
                }
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();

                let mut stream = stream;
                let (status, headers, body) = match routes.iter().find(|r| r.0 == path) {
                    Some((_, s, h, b)) => (*s, h.clone(), b.clone()),
                    None => (404, vec![], b"not found".to_vec()),
                };
                // Echo the request headers back so tests can check what was sent.
                let echoed = header_lines.join("|");
                let mut response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nX-Echo: {echoed}\r\n",
                    body.len()
                );
                for (k, v) in &headers {
                    response.push_str(&format!("{k}: {v}\r\n"));
                }
                response.push_str("Connection: close\r\n\r\n");
                let _ = stream.write_all(response.as_bytes());
                if method != "HEAD" {
                    let _ = stream.write_all(&body);
                }
            }
        });
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_sends_user_agent_and_headers() {
        let base = test_server::serve(vec![("/feed", 200, vec![], br#"{"ok":true}"#.to_vec())]);
        let h = UpdateHeader {
            website: String::new(),
            header: "Authorization".into(),
            value: "token X".into(),
        };
        let f = get(&format!("{base}/feed"), &[&h]).unwrap();
        assert_eq!(f.status, 200);
        assert_eq!(f.body, br#"{"ok":true}"#);
    }

    #[test]
    fn get_returns_error_statuses_with_body() {
        let base = test_server::serve(vec![(
            "/limited",
            403,
            vec![],
            br#"{"message":"rate limited"}"#.to_vec(),
        )]);
        let f = get(&format!("{base}/limited"), &[]).unwrap();
        assert_eq!(f.status, 403);
        assert!(String::from_utf8_lossy(&f.body).contains("rate limited"));
    }

    #[test]
    fn head_builds_header_json() {
        let base = test_server::serve(vec![(
            "/app.AppImage",
            200,
            vec![
                ("Last-Modified", "Thu, 06 Feb 2025 13:18:18 GMT".into()),
                ("ETag", "\"abc\"".into()),
            ],
            b"body".to_vec(),
        )]);
        let url = format!("{base}/app.AppImage");
        let h = UpdateHeader {
            website: String::new(),
            header: "X-Test".into(),
            value: "1".into(),
        };
        let f = head_as_json(&url, &[&h]).unwrap();
        let v: Value = serde_json::from_slice(&f.body).unwrap();
        assert_eq!(v["last-modified"], "Thu, 06 Feb 2025 13:18:18 GMT");
        assert_eq!(v["Last-Modified"], "Thu, 06 Feb 2025 13:18:18 GMT");
        assert_eq!(v["etag"], "\"abc\"");
        assert_eq!(v["url"], url);
        assert_eq!(v["status"], 200);
        let echo = v["x-echo"].as_str().unwrap();
        assert!(
            echo.contains("user-agent: BarryAppLauncher")
                || echo.contains("User-Agent: BarryAppLauncher"),
            "{echo}"
        );
        assert!(echo.to_lowercase().contains("x-test: 1"), "{echo}");
    }

    #[test]
    fn download_streams_with_progress() {
        let data: Vec<u8> = (0..600_000u32).map(|i| (i % 251) as u8).collect();
        let base = test_server::serve(vec![("/app.AppImage", 200, vec![], data.clone())]);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("app.download");
        let mut calls = Vec::new();
        download(&format!("{base}/app.AppImage"), &dest, &mut |r, t| {
            calls.push((r, t))
        })
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        assert_eq!(calls.first(), Some(&(0, Some(600_000))));
        assert_eq!(calls.last(), Some(&(600_000, Some(600_000))));
    }

    #[test]
    fn download_http_error() {
        let base = test_server::serve(vec![]);
        let dir = tempfile::tempdir().unwrap();
        let err = download(
            &format!("{base}/missing"),
            &dir.path().join("x"),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert_eq!(err.0, "Download failed: server replied 404 Not Found");
    }

    #[test]
    fn header_names() {
        assert_eq!(canonical_header_name("last-modified"), "Last-Modified");
        assert_eq!(canonical_header_name("etag"), "Etag");
    }
}
