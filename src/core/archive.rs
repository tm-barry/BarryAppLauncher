//! Zip-packaged releases: pulling the AppImage out of a downloaded zip (port of `ArchiveUtil`,
//! with the `zip` crate instead of libarchive).

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// Starts with a zip local file header (`PK\x03\x04`).
pub fn looks_like_zip(path: &Path) -> bool {
    let mut magic = [0u8; 4];
    File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && magic == *b"PK\x03\x04"
}

/// Writes the first file in the zip whose name ends in `.AppImage` (any case, any folder) to
/// `output`. False if there is none or the zip can't be read.
pub fn extract_appimage_from_zip(zip_path: &Path, output: &Path) -> bool {
    let Ok(mut archive) = File::open(zip_path)
        .map_err(drop)
        .and_then(|f| zip::ZipArchive::new(f).map_err(drop))
    else {
        return false;
    };
    for i in 0..archive.len() {
        let Ok(mut entry) = archive.by_index(i) else {
            return false;
        };
        let is_appimage = entry
            .name()
            .is_ok_and(|n| n.to_lowercase().ends_with(".appimage"));
        if !entry.is_file() || !is_appimage {
            continue;
        }
        return File::create(output)
            .and_then(|mut out| io::copy(&mut entry, &mut out))
            .is_ok();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut w = zip::ZipWriter::new(File::create(path).unwrap());
        // Stored (no compression): the writer side is only built for tests.
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, data) in entries {
            if name.ends_with('/') {
                w.add_directory(*name, opts).unwrap();
            } else {
                w.start_file(*name, opts).unwrap();
                w.write_all(data).unwrap();
            }
        }
        w.finish().unwrap();
    }

    #[test]
    fn extracts_first_appimage() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("release.zip");
        make_zip(
            &zip_path,
            &[
                ("README.md", b"hi"),
                ("weird.appimage/", b""),
                ("bin/App-x86_64.AppImage", b"first"),
                ("b.AppImage", b"second"),
            ],
        );
        assert!(looks_like_zip(&zip_path));
        let out = dir.path().join("out");
        assert!(extract_appimage_from_zip(&zip_path, &out));
        assert_eq!(std::fs::read(&out).unwrap(), b"first");
    }

    #[test]
    fn no_appimage_or_not_a_zip() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("release.zip");
        make_zip(&zip_path, &[("README.md", b"hi")]);
        assert!(!extract_appimage_from_zip(
            &zip_path,
            &dir.path().join("out")
        ));

        let not_zip = dir.path().join("x");
        std::fs::write(&not_zip, b"\x7fELF...").unwrap();
        assert!(!looks_like_zip(&not_zip));
        assert!(!extract_appimage_from_zip(
            &not_zip,
            &dir.path().join("out")
        ));
        assert!(!looks_like_zip(&dir.path().join("missing")));
    }
}
