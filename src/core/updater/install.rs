//! Installing an update (port of `AppImageUtil::updateAppImage`): download next to the
//! AppImage, unzip if needed, check it's a real AppImage, swap it in (keeping the old file
//! until everything worked), then refresh the desktop file. Any failure restores the
//! previous version.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use super::http;
use crate::core::appimage;
use crate::core::archive;
use crate::core::error::{Error, Result};
use crate::core::integration;

/// Progress reported while updating, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateState {
    /// `total` is `None` when the server doesn't send a size.
    Downloading {
        received: u64,
        total: Option<u64>,
    },
    /// Unpacking / checking the download.
    Extracting,
    Installing,
    Success,
    Failed,
}

/// Updates `appimage` from `download_url`, recording `version` / `date` as the installed
/// release. With `keep_backup` the previous file stays as `<appimage>.bak`. Blocking; the error
/// is the message to show (progress also gets `Failed`).
pub fn update_appimage(
    appimage: &Path,
    download_url: &str,
    version: &str,
    date: &str,
    keep_backup: bool,
    progress: &mut dyn FnMut(UpdateState),
) -> Result<()> {
    let result = download_and_install(appimage, download_url, keep_backup, progress, &mut |path| {
        integration::refresh_desktop_file(path, version, date)
    });
    progress(if result.is_ok() {
        UpdateState::Success
    } else {
        UpdateState::Failed
    });
    result
}

fn download_and_install(
    appimage: &Path,
    download_url: &str,
    keep_backup: bool,
    progress: &mut dyn FnMut(UpdateState),
    refresh: &mut dyn FnMut(&Path) -> Result<()>,
) -> Result<()> {
    if appimage.as_os_str().is_empty() || download_url.is_empty() {
        return Err(Error::new("No AppImage or download URL given."));
    }

    // Stream to disk next to the AppImage (same filesystem, so the final rename is atomic).
    let part = with_suffix(appimage, ".download");
    let downloaded = http::download(download_url, &part, &mut |received, total| {
        progress(UpdateState::Downloading { received, total });
    });
    if let Err(e) = downloaded {
        let _ = fs::remove_file(&part);
        return Err(e);
    }

    progress(UpdateState::Extracting);
    install_downloaded(&part, appimage, keep_backup, progress, refresh)
}

/// Steps after the download: `part` becomes the new `appimage`.
fn install_downloaded(
    part: &Path,
    appimage: &Path,
    keep_backup: bool,
    progress: &mut dyn FnMut(UpdateState),
    refresh: &mut dyn FnMut(&Path) -> Result<()>,
) -> Result<()> {
    // 1. Produce the candidate file.
    let new_path = with_suffix(appimage, ".new");
    let _ = fs::remove_file(&new_path);
    let prepared = if archive::looks_like_zip(part) {
        let ok = archive::extract_appimage_from_zip(part, &new_path);
        let _ = fs::remove_file(part);
        ok
    } else {
        fs::rename(part, &new_path).is_ok()
    };
    if !prepared || !new_path.exists() {
        let _ = fs::remove_file(part);
        let _ = fs::remove_file(&new_path);
        return Err(Error::new("Failed to prepare the downloaded AppImage."));
    }

    // 2. Validate before touching the installed AppImage.
    if !appimage::is_type2(&new_path).unwrap_or(false) {
        let _ = fs::remove_file(&new_path);
        return Err(Error::new(
            "The downloaded file is not a valid AppImage. The current version was kept.",
        ));
    }
    if let Err(e) = appimage::make_executable(&new_path) {
        let _ = fs::remove_file(&new_path);
        return Err(e);
    }

    progress(UpdateState::Installing);

    // 3. Swap in the new file, keeping the old one until everything has succeeded.
    let old_path = with_suffix(appimage, if keep_backup { ".bak" } else { ".old" });
    let _ = fs::remove_file(&old_path);
    let had_old = appimage.exists();
    if had_old && fs::rename(appimage, &old_path).is_err() {
        let _ = fs::remove_file(&new_path);
        return Err(Error::new("Failed to back up the current AppImage."));
    }
    let rollback = || {
        let _ = fs::remove_file(appimage);
        if had_old {
            let _ = fs::rename(&old_path, appimage);
        }
    };
    if fs::rename(&new_path, appimage).is_err() {
        rollback();
        let _ = fs::remove_file(&new_path);
        return Err(Error::new("Failed to install the new AppImage."));
    }

    // 4. Refreshing the desktop entry mounts the new AppImage, which doubles as a check that it
    //    runs. If it can't, restore the previous version.
    if let Err(e) = refresh(appimage) {
        rollback();
        return Err(Error::new(format!(
            "The updated AppImage could not be opened. The previous version was restored. ({e})"
        )));
    }

    if !keep_backup {
        let _ = fs::remove_file(&old_path);
    }
    Ok(())
}

/// `/a/app.appimage` + `.new` → `/a/app.appimage.new`.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s: OsString = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::updater::http::test_server::serve;
    use std::io::Write;

    const NEW_IMAGE: &[u8] = b"\x7fELF\x02\x01\x01\x00AI\x02 version 2";
    const OLD_IMAGE: &[u8] = b"\x7fELF\x02\x01\x01\x00AI\x02 version 1";

    struct Case {
        _dir: tempfile::TempDir,
        app: PathBuf,
    }

    fn installed() -> Case {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app.appimage");
        fs::write(&app, OLD_IMAGE).unwrap();
        Case { _dir: dir, app }
    }

    fn zip_of(name: &str, data: &[u8]) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        let mut w = zip::ZipWriter::new(&mut cursor);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        w.start_file(name, opts).unwrap();
        w.write_all(data).unwrap();
        w.finish().unwrap();
        cursor.into_inner()
    }

    fn run(
        c: &Case,
        url: &str,
        keep_backup: bool,
        refresh_ok: bool,
    ) -> (Result<()>, Vec<UpdateState>) {
        let mut states = Vec::new();
        let result = download_and_install(
            &c.app,
            url,
            keep_backup,
            &mut |s| states.push(s),
            &mut |_| {
                if refresh_ok {
                    Ok(())
                } else {
                    Err(Error::new("Failed to mount AppImage: x"))
                }
            },
        );
        (result, states)
    }

    fn leftovers(c: &Case) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(c.app.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn plain_update() {
        let base = serve(vec![("/new.AppImage", 200, vec![], NEW_IMAGE.to_vec())]);
        let c = installed();
        let (result, states) = run(&c, &format!("{base}/new.AppImage"), false, true);
        result.unwrap();
        assert_eq!(fs::read(&c.app).unwrap(), NEW_IMAGE);
        assert!(appimage::is_executable(&c.app));
        assert_eq!(leftovers(&c), ["app.appimage"]);
        assert!(matches!(
            states[0],
            UpdateState::Downloading { received: 0, .. }
        ));
        assert_eq!(
            &states[states.len() - 2..],
            [UpdateState::Extracting, UpdateState::Installing]
        );
    }

    #[test]
    fn zipped_update_with_backup() {
        let base = serve(vec![(
            "/release.zip",
            200,
            vec![],
            zip_of("dir/App-x86_64.AppImage", NEW_IMAGE),
        )]);
        let c = installed();
        run(&c, &format!("{base}/release.zip"), true, true)
            .0
            .unwrap();
        assert_eq!(fs::read(&c.app).unwrap(), NEW_IMAGE);
        assert_eq!(
            fs::read(c.app.with_extension("appimage.bak")).unwrap(),
            OLD_IMAGE
        );
        assert_eq!(leftovers(&c), ["app.appimage", "app.appimage.bak"]);
    }

    #[test]
    fn not_an_appimage_keeps_current() {
        let base = serve(vec![("/page", 200, vec![], b"<html>login</html>".to_vec())]);
        let c = installed();
        let err = run(&c, &format!("{base}/page"), false, true).0.unwrap_err();
        assert_eq!(
            err.0,
            "The downloaded file is not a valid AppImage. The current version was kept."
        );
        assert_eq!(fs::read(&c.app).unwrap(), OLD_IMAGE);
        assert_eq!(leftovers(&c), ["app.appimage"]);
    }

    #[test]
    fn zip_without_appimage() {
        let base = serve(vec![(
            "/release.zip",
            200,
            vec![],
            zip_of("README.md", b"hi"),
        )]);
        let c = installed();
        let err = run(&c, &format!("{base}/release.zip"), false, true)
            .0
            .unwrap_err();
        assert_eq!(err.0, "Failed to prepare the downloaded AppImage.");
        assert_eq!(leftovers(&c), ["app.appimage"]);
    }

    #[test]
    fn failed_download_leaves_original() {
        let base = serve(vec![]);
        let c = installed();
        let err = run(&c, &format!("{base}/missing"), true, true)
            .0
            .unwrap_err();
        assert!(err.0.starts_with("Download failed"), "{err}");
        assert_eq!(fs::read(&c.app).unwrap(), OLD_IMAGE);
        assert_eq!(leftovers(&c), ["app.appimage"]);
    }

    #[test]
    fn refresh_failure_rolls_back() {
        let base = serve(vec![("/new.AppImage", 200, vec![], NEW_IMAGE.to_vec())]);
        for keep_backup in [false, true] {
            let c = installed();
            let err = run(&c, &format!("{base}/new.AppImage"), keep_backup, false)
                .0
                .unwrap_err();
            assert!(err.0.starts_with(
                "The updated AppImage could not be opened. The previous version was restored."
            ));
            assert!(
                err.0.contains("Failed to mount AppImage"),
                "keeps the cause: {err}"
            );
            assert_eq!(fs::read(&c.app).unwrap(), OLD_IMAGE);
            assert_eq!(leftovers(&c), ["app.appimage"]);
        }
    }

    #[test]
    fn public_entry_reports_failed_state() {
        let c = installed();
        let mut states = Vec::new();
        assert!(update_appimage(&c.app, "", "v2", "", false, &mut |s| states.push(s)).is_err());
        assert_eq!(states, [UpdateState::Failed]);
    }
}
