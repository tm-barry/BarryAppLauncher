//! Command-line interface (port of `CliHandler`): same options, output and exit codes as the
//! Qt version, so scripts keep working.
//!
//! Arguments are parsed the way Qt's `QCommandLineParser` did in `ParseAsLongOptions` mode:
//! `-list` is the same as `--list` (so `-lt` is *not* `-l -t`), `--opt=value` and
//! `--opt value` both work, and unknown options are ignored.

mod commands;
mod term;

use std::sync::Mutex;

/// What `main` should do after the CLI looked at the arguments.
pub enum Outcome {
    /// A command ran (or help/version was printed): exit with this code.
    Exit(i32),
    /// No command: start the GUI, optionally opening this AppImage.
    Gui(Option<String>),
}

#[derive(Debug, Default, PartialEq)]
struct Args {
    help: bool,
    version: bool,
    list: bool,
    table: bool,
    columns: Option<String>,
    info: Option<String>,
    update: Option<String>,
    update_all: bool,
    force: bool,
    positional: Vec<String>,
}

/// (names, takes a value)
const OPTIONS: &[(&[&str], bool)] = &[
    (&["h", "help", "help-all"], false),
    (&["v", "version"], false),
    (&["l", "list"], false),
    (&["t", "table"], false),
    (&["c", "columns"], true),
    (&["i", "info"], true),
    (&["u", "update"], true),
    (&["U", "update-all"], false),
    (&["f", "force"], false),
];

fn parse_args(args: &[String]) -> Args {
    let mut parsed = Args::default();
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        let name = if arg == "--" {
            parsed.positional.extend(iter.by_ref().cloned());
            break;
        } else if let Some(long) = arg.strip_prefix("--") {
            long
        } else if let Some(word) = arg.strip_prefix('-').filter(|w| !w.is_empty()) {
            word // single-dash words are long options
        } else {
            parsed.positional.push(arg.clone());
            continue;
        };

        let (name, inline_value) = match name.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (name, None),
        };
        let Some((names, takes_value)) = OPTIONS.iter().find(|(names, _)| names.contains(&name))
        else {
            continue; // unknown option: ignored, as the Qt version did
        };
        let value = if *takes_value {
            // A missing value still sets the option, with an empty value (as Qt did).
            Some(
                inline_value
                    .or_else(|| iter.next().cloned())
                    .unwrap_or_default(),
            )
        } else if inline_value.is_some() {
            continue; // unexpected value: option not set
        } else {
            None
        };

        match names[0] {
            "h" => parsed.help = true,
            "v" => parsed.version = true,
            "l" => parsed.list = true,
            "t" => parsed.table = true,
            "c" => parsed.columns = value,
            "i" => parsed.info = value,
            "u" => parsed.update = value,
            "U" => parsed.update_all = true,
            "f" => parsed.force = true,
            _ => unreachable!(),
        }
    }
    parsed
}

fn help_text(argv0: &str) -> String {
    format!(
        "Usage: {argv0} [options] [appimage]
Integrate and manage AppImages on your desktop

Options:
  -h, --help                    Displays help on commandline options.
  --help-all                    Same as --help.
  -v, --version                 Displays version information.
  -l, --list                    List all registered AppImages
  -t, --table                   Show table output
  -c, --columns <columns>       Columns to display (comma-separated):
                                name,version,path,description
  -i, --info <appimage_path>    Display info of appimage
  -u, --update <appimage_path>  Updates appimage
  -U, --update-all              Updates all appimages
  -f, --force                   Force update: show and allow selection of all
                                releases

Arguments:
  appimage                      AppImage file to open (optional)
"
    )
}

/// Runs the command given on the command line, if any.
pub fn run(args: &[String]) -> Outcome {
    let a = parse_args(args);

    if a.help {
        print!(
            "{}",
            help_text(args.first().map_or("barryapplauncher", String::as_str))
        );
        return Outcome::Exit(0);
    }
    if a.version {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return Outcome::Exit(0);
    }

    let report = Report::default();
    let code = if a.list {
        let columns = a.columns.clone().unwrap_or_else(|| {
            if a.table {
                "name,version,description"
            } else {
                "name,version,path,description"
            }
            .to_string()
        });
        commands::list(&columns, a.table, &report)
    } else if let Some(path) = &a.info {
        commands::info(path, &report)
    } else if let Some(path) = &a.update {
        commands::update(path, a.force, &report)
    } else if a.update_all {
        commands::update_all(a.force, &report)
    } else {
        return Outcome::Gui(a.positional.into_iter().next());
    };
    Outcome::Exit(report.finish(code))
}

/// Errors and warnings collected while a command runs (Qt's `ErrorManager` in CLI mode),
/// printed to stderr at the end. Any error makes the exit code 1.
#[derive(Default)]
pub(crate) struct Report {
    warnings: Mutex<Vec<String>>,
    errors: Mutex<Vec<String>>,
}

impl Report {
    pub fn error(&self, message: impl Into<String>) {
        self.errors.lock().unwrap().push(message.into());
    }

    pub fn errors(&self, messages: impl IntoIterator<Item = String>) {
        self.errors.lock().unwrap().extend(messages);
    }

    pub fn warning(&self, message: impl Into<String>) {
        self.warnings.lock().unwrap().push(message.into());
    }

    fn finish(&self, exit_code: i32) -> i32 {
        let warnings = self.warnings.lock().unwrap();
        let errors = self.errors.lock().unwrap();
        if !warnings.is_empty() {
            eprintln!("\nWarnings:");
            for w in warnings.iter() {
                eprintln!("  - {w}");
            }
        }
        if !errors.is_empty() {
            eprintln!("\nErrors:");
            for e in errors.iter() {
                eprintln!("  - {e}");
            }
        }
        if exit_code == 0 && !errors.is_empty() {
            1
        } else {
            exit_code
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Args {
        let mut v = vec!["bal".to_string()];
        v.extend(args.iter().map(|s| s.to_string()));
        parse_args(&v)
    }

    #[test]
    fn long_short_and_single_dash_words() {
        assert!(p(&["--list"]).list);
        assert!(p(&["-l"]).list);
        assert!(p(&["-list"]).list);
        assert!(p(&["-U"]).update_all);
        assert!(p(&["--update-all"]).update_all);
        // Not combined short flags: "-lt" is an unknown long option.
        assert_eq!(p(&["-lt"]), Args::default());
    }

    #[test]
    fn values() {
        assert_eq!(
            p(&["-c", "name,path"]).columns.as_deref(),
            Some("name,path")
        );
        assert_eq!(p(&["--columns=name"]).columns.as_deref(), Some("name"));
        assert_eq!(
            p(&["-info", "/a/b.appimage"]).info.as_deref(),
            Some("/a/b.appimage")
        );
        // The next argument is the value even if it looks like an option.
        assert_eq!(p(&["-u", "--force"]).update.as_deref(), Some("--force"));
        assert_eq!(p(&["-u"]).update.as_deref(), Some("")); // missing value
        assert!(!p(&["--list=yes"]).list); // unexpected value
    }

    #[test]
    fn positional_and_unknown() {
        let a = p(&["--bogus", "/x/app.AppImage", "-t", "--", "-weird"]);
        assert_eq!(a.positional, ["/x/app.AppImage", "-weird"]);
        assert!(a.table);
        assert_eq!(p(&["-"]).positional, ["-"]);
    }
}
