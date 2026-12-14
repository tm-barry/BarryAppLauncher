//! Lists registered AppImages (name, version, path), for comparing with the Qt `--list`.
//!
//!     cargo run --example list

use barryapplauncher::core::integration::registered_list;
use barryapplauncher::core::settings::Settings;

fn main() {
    let settings = Settings::load();
    for md in registered_list(&settings.app_image_location) {
        println!(
            "{}\t{}\t{}",
            md.name,
            md.current_version(),
            md.path.display()
        );
    }
}
