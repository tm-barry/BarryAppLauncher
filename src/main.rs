//! BarryAppLauncher: the CLI (`--list`, `--info`, `--update`, `--update-all`) and, without a
//! command, the GUI.

mod cli;
mod gui;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match cli::run(&args) {
        cli::Outcome::Exit(code) => std::process::exit(code),
        cli::Outcome::Gui(file) => {
            if let Err(e) = gui::run(file) {
                eprintln!("Error: could not start the GUI: {e}");
                std::process::exit(1);
            }
        }
    }
}
