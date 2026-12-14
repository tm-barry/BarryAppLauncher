//! Checks an integrated AppImage for updates and optionally installs the newest one.
//! Try it in a sandbox HOME.
//!
//!     cargo run --example update -- <appimage> [--install] [--keep-backup]

use std::io::Write;
use std::path::Path;

use barryapplauncher::core::integration::{MetadataAction, read_metadata};
use barryapplauncher::core::settings::Settings;
use barryapplauncher::core::updater::fetch_releases;
use barryapplauncher::core::updater::install::{UpdateState, update_appimage};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.iter().find(|a| !a.starts_with("--")) else {
        eprintln!("usage: update <appimage> [--install] [--keep-backup]");
        std::process::exit(2);
    };
    let settings = Settings::load();
    let md = read_metadata(Path::new(path), MetadataAction::Default).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(1);
    });
    println!(
        "{} installed: {} ({})",
        md.name,
        md.current_version(),
        md.update_current_date
    );

    let fetched = fetch_releases(
        &md.updater,
        &md.update_current_version,
        &md.update_current_date,
        &settings.update_headers,
    );
    for e in &fetched.errors {
        println!("error: {e}");
    }
    for r in &fetched.releases {
        let flags = format!(
            "{}{}",
            if r.is_latest { " latest" } else { "" },
            if r.is_new { " NEW" } else { "" }
        );
        println!("  {}  {}{flags}\n    {}", r.version, r.date, r.download);
    }

    if !args.iter().any(|a| a == "--install") {
        return;
    }
    let Some(release) = fetched.releases.iter().find(|r| r.is_new && r.is_latest) else {
        println!("no new release to install");
        return;
    };
    let keep_backup = args.iter().any(|a| a == "--keep-backup") || settings.keep_backup;
    let mut last_pct = -1i64;
    let result = update_appimage(
        &md.path,
        &release.download,
        &release.version,
        &release.date,
        keep_backup,
        &mut |s| match s {
            UpdateState::Downloading {
                received,
                total: Some(total),
            } if total > 0 => {
                let pct = (received * 100 / total) as i64;
                if pct / 10 != last_pct / 10 {
                    last_pct = pct;
                    print!(" {pct}%");
                    let _ = std::io::stdout().flush();
                }
            }
            UpdateState::Downloading { .. } => {}
            other => println!("\n  {other:?}"),
        },
    );
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
