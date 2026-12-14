//! Register / unregister an AppImage with the current settings (try it in a sandbox HOME).
//!
//!     cargo run --example integrate -- register <appimage>
//!     cargo run --example integrate -- unregister <appimage> [--delete]

use std::path::Path;

use barryapplauncher::core::integration::{register, unregister};
use barryapplauncher::core::settings::Settings;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(command), Some(path)) = (args.first(), args.get(1)) else {
        eprintln!("usage: integrate register|unregister <appimage> [--delete]");
        std::process::exit(2);
    };
    let result = match command.as_str() {
        "register" => register(Path::new(path), &Settings::load()).map(|r| {
            println!(
                "registered: {}\ndesktop:    {}",
                r.appimage_path.display(),
                r.desktop_path.display()
            );
            for w in r.warnings {
                println!("warning:    {w}");
            }
        }),
        "unregister" => unregister(Path::new(path), args.iter().any(|a| a == "--delete"))
            .map(|()| println!("unregistered")),
        other => {
            eprintln!("unknown command: {other}");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
