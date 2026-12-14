//! Prints what the core reads from AppImages, for comparing with the Qt version.
//!
//!     cargo run --example metadata -- ~/Applications/xemu.appimage [--register]

use std::path::PathBuf;
use std::time::Instant;

use barryapplauncher::core::integration::{MetadataAction, read_metadata};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let action = if args.iter().any(|a| a == "--register") {
        MetadataAction::Register
    } else {
        MetadataAction::Default
    };

    for path in args.iter().filter(|a| !a.starts_with("--")) {
        let started = Instant::now();
        match read_metadata(&PathBuf::from(path), action) {
            Ok(md) => {
                println!(
                    "{path}  ({:?}, {} ms)",
                    action,
                    started.elapsed().as_millis()
                );
                println!("  name:        {}", md.name);
                println!(
                    "  version:     {} (current: {})",
                    md.version,
                    md.current_version()
                );
                println!("  comment:     {}", md.comment);
                println!("  categories:  {}", md.categories);
                println!("  executable:  {}", md.executable);
                println!(
                    "  desktop:     {:?} (ours: {})",
                    md.desktop_file_path, md.internal_integration
                );
                println!("  icon:        {}", md.icon_path);
                println!("  checksum:    {}", md.checksum);
                println!("  updater:     {:?}", md.updater);
                println!("  update date: {}", md.update_current_date);
                for w in &md.warnings {
                    println!("  warning:     {w}");
                }
            }
            Err(e) => println!("{path}: error: {e}"),
        }
    }
}
