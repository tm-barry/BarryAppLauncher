//! The CLI commands: `--list`, `--info`, `--update`, `--update-all` (port of `CliHandler`).

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use barryapplauncher::core::dates::{format_date_time, update_download_text};
use barryapplauncher::core::integration::{
    AppImageMetadata, MetadataAction, read_metadata, registered_list,
};
use barryapplauncher::core::settings::{Settings, UpdateHeader};
use barryapplauncher::core::updater::install::{UpdateState, update_appimage};
use barryapplauncher::core::updater::{FetchResult, Release, fetch_releases};

use super::Report;
use super::term::{pad, spin_until, stdout_is_tty, style, terminal_size, use_unicode};

/// Per-AppImage release fetch timeout.
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
const INFO_WIDTH: usize = 80;
const INFO_LABEL_WIDTH: usize = 20;

struct Column {
    key: &'static str,
    name: &'static str,
    width: usize,
    split: char,
}

const COLUMNS: &[Column] = &[
    Column {
        key: "name",
        name: "Name",
        width: 20,
        split: ' ',
    },
    Column {
        key: "version",
        name: "Version",
        width: 20,
        split: ' ',
    },
    Column {
        key: "description",
        name: "Description",
        width: 40,
        split: ' ',
    },
    Column {
        key: "path",
        name: "Path",
        width: 40,
        split: '/',
    },
];

/// AppImage paths from the command line are made absolute, so `-i ./x.AppImage` finds the
/// integration (the Qt version compared the path as typed).
fn absolute(path: &str) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| PathBuf::from(path))
}

fn column_text(md: &AppImageMetadata, key: &str) -> String {
    match key {
        "name" => md.name.clone(),
        "version" => md.current_version().to_string(),
        "description" => md.comment.clone(),
        "path" => md.path.to_string_lossy().into_owned(),
        _ => String::new(),
    }
}

fn registered(settings: &Settings, report: &Report) -> Vec<AppImageMetadata> {
    let list = registered_list(&settings.app_image_location);
    for md in &list {
        report.errors(md.warnings.iter().cloned());
    }
    list
}

// ----------------- --list -----------------

pub fn list(columns: &str, table: bool, report: &Report) -> i32 {
    let apps = registered(&Settings::load(), report);
    if apps.is_empty() {
        println!("No registered AppImages found.");
        return 0;
    }

    let mut selected = Vec::new();
    for key in columns.split(',').map(str::trim).filter(|c| !c.is_empty()) {
        match COLUMNS.iter().find(|c| c.key == key) {
            Some(c) => selected.push(c),
            None => {
                let valid: Vec<&str> = COLUMNS.iter().map(|c| c.key).collect();
                eprintln!(
                    "Error: Invalid column '{key}'. Valid columns are: {}",
                    valid.join(",")
                );
                return 1;
            }
        }
    }

    let mut out = String::from("\nRegistered AppImages:\n");
    if table {
        let rule = "-".repeat(selected.iter().map(|c| c.width).sum());
        out += &format!("{rule}\n");
        for c in &selected {
            out += &pad(c.name, c.width);
        }
        out += &format!("\n{rule}\n");
        for (i, md) in apps.iter().enumerate() {
            let wrapped: Vec<Vec<String>> = selected
                .iter()
                .map(|c| wrap_text(&column_text(md, c.key), c.width.saturating_sub(2), c.split))
                .collect();
            let lines = wrapped.iter().map(Vec::len).max().unwrap_or(0);
            for line in 0..lines {
                for (c, col) in selected.iter().zip(&wrapped) {
                    out += &pad(col.get(line).map_or("", String::as_str), c.width);
                }
                out.push('\n');
            }
            if i + 1 < apps.len() {
                out.push('\n');
            }
        }
        out += &format!("{rule}\n");
    } else {
        out.push('\n');
        for md in &apps {
            for c in &selected {
                out += &format!("{}: {}\n", pad(c.name, 12), column_text(md, c.key));
            }
            out.push('\n');
        }
    }
    out += &format!("Total: {} AppImage(s)\n\n", apps.len());
    print!("{out}");
    0
}

/// `CliHandler::getWrappedText`: splits on `split` (keeping it on each part but the last),
/// packs parts into lines of at most `width` characters, and chops parts that are too long.
fn wrap_text(text: &str, width: usize, split: char) -> Vec<String> {
    let width = width.max(1);
    let parts: Vec<&str> = text.split(split).filter(|p| !p.is_empty()).collect();
    let mut lines = Vec::new();
    let mut current = String::new();
    for (i, part) in parts.iter().enumerate() {
        let mut word = part.to_string();
        if i + 1 < parts.len() {
            word.push(split);
        }
        let len = word.chars().count();
        if len > width {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            let chars: Vec<char> = word.chars().collect();
            lines.extend(chars.chunks(width).map(|c| c.iter().collect::<String>()));
        } else if current.chars().count() + len <= width {
            current += &word;
        } else {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            current = word;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

// ----------------- --info -----------------

pub fn info(path: &str, report: &Report) -> i32 {
    if path.is_empty() {
        eprintln!("Error: No AppImage path provided. Use: --info <appimage_path>");
        return 1;
    }
    let md = match read_metadata(&absolute(path), MetadataAction::Default) {
        Ok(md) => md,
        Err(e) => {
            report.error(e.0);
            return 1;
        }
    };
    report.errors(md.warnings.iter().cloned());

    let mut out = String::new();
    let mut field = |key: &str, value: &str| {
        if !value.is_empty() {
            out += &format!("{}: {value}\n", pad(key, INFO_LABEL_WIDTH));
        }
    };
    let title = "AppImage Information";
    let inner = INFO_WIDTH - 2;
    let left = (inner - title.len()) / 2;
    let right = inner - title.len() - left;
    let bar = "═".repeat(inner);
    let rule = "-".repeat(INFO_WIDTH);
    print!(
        "\n╔{bar}╗\n║{}{title}{}║\n╚{bar}╝\n\nGeneral Information:\n{rule}\n",
        " ".repeat(left),
        " ".repeat(right)
    );

    field("Name", &md.name);
    field("Version", md.current_version());
    field("Description", &md.comment);
    field("Path", &md.path.to_string_lossy());
    let desktop = md
        .desktop_file_path
        .as_deref()
        .map(|p| p.to_string_lossy().into_owned());
    field("Desktop Path", desktop.as_deref().unwrap_or(""));
    field("Categories", &md.categories);

    let u = &md.updater;
    if !u.kind.is_empty() {
        out += &format!("\nUpdate Information:\n{rule}\n");
        let mut field = |key: &str, value: &str| {
            if !value.is_empty() {
                out += &format!("{}: {value}\n", pad(key, INFO_LABEL_WIDTH));
            }
        };
        field("Update Type", &u.kind);
        field("Url", &u.url);
        field("Download Field", &u.download_field);
        field("Download Pattern", &u.download_pattern);
        field("Version Field", &u.version_field);
        field("Version Pattern", &u.version_pattern);
        field("Date Field", &u.date_field);
        if !u.filters.is_empty() {
            out += &format!("\nUpdate Filters:\n{rule}\n");
            for f in &u.filters {
                if !f.pattern.is_empty() {
                    out += &format!("{}: {}\n", pad(&f.field, INFO_LABEL_WIDTH), f.pattern);
                }
            }
        }
    }
    if !md.internal_integration {
        out += &format!(
            "\n{}: This AppImage appears to have been integrated by another application.\n",
            pad("Note", INFO_LABEL_WIDTH)
        );
    }
    out.push('\n');
    print!("{out}");
    0
}

// ----------------- Fetching releases -----------------

enum Fetch {
    Releases(FetchResult),
    TimedOut,
    /// No update type, or one this version doesn't know.
    Skipped,
}

/// Starts fetching releases on a background thread (so a fetch that hangs can be abandoned),
/// or returns `None` when there's nothing to fetch (the warning, if any, is reported).
fn start_fetch(
    md: &AppImageMetadata,
    headers: &[UpdateHeader],
    report: &Report,
) -> Option<mpsc::Receiver<FetchResult>> {
    match md.updater.kind.as_str() {
        "" => return None,
        "json" | "static" => {}
        other => {
            report.warning(format!("Unknown update type '{other}' for '{}'", md.name));
            return None;
        }
    }
    let (tx, rx) = mpsc::channel();
    let (settings, version, date) = (
        md.updater.clone(),
        md.update_current_version.clone(),
        md.update_current_date.clone(),
    );
    let headers = headers.to_vec();
    std::thread::spawn(move || {
        let _ = tx.send(fetch_releases(&settings, &version, &date, &headers));
    });
    Some(rx)
}

/// What an update check of one AppImage found.
#[derive(Clone, Copy, PartialEq)]
enum Outcome {
    UpdateAvailable,
    UpToDate,
    NoReleaseInfo,
    TimedOut,
    Skipped,
}

/// The release to offer: the latest one, if it's new (or always, with `force`).
fn outcome_of(fetch: &Fetch, force: bool) -> (Outcome, Option<Release>) {
    match fetch {
        Fetch::Skipped => (Outcome::Skipped, None),
        Fetch::TimedOut => (Outcome::TimedOut, None),
        Fetch::Releases(r) if r.releases.is_empty() => (Outcome::NoReleaseInfo, None),
        Fetch::Releases(r) => match r
            .releases
            .iter()
            .find(|r| r.is_latest && (force || r.is_new))
        {
            Some(release) => (Outcome::UpdateAvailable, Some(release.clone())),
            None => (Outcome::UpToDate, None),
        },
    }
}

/// Reads one line from stdin; `None` at end of input.
fn read_line() -> Option<String> {
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line),
    }
}

// ----------------- --update -----------------

pub fn update(path: &str, force: bool, report: &Report) -> i32 {
    if path.is_empty() {
        eprintln!("Error: No AppImage path provided. Use: --update <appimage_path>");
        return 1;
    }
    let settings = Settings::load();
    let md = match read_metadata(&absolute(path), MetadataAction::Default) {
        Ok(md) => md,
        Err(e) => {
            report.error(e.0);
            return 1;
        }
    };
    report.errors(md.warnings.iter().cloned());

    println!(
        "{}\n",
        style(&format!("{} ({})", md.name, md.current_version()), "1")
    );
    if md.updater.kind.is_empty() {
        let desktop = md
            .desktop_file_path
            .as_deref()
            .map(|p| p.to_string_lossy().into_owned());
        eprintln!(
            "Error: No update type set in {}",
            desktop.unwrap_or_default()
        );
        return 1;
    }

    let fetch = match start_fetch(&md, &settings.update_headers, report) {
        None => Fetch::Skipped,
        Some(rx) => {
            let deadline = Instant::now() + FETCH_TIMEOUT;
            let mut got = None;
            spin_until(
                "Checking for updates",
                || match rx.try_recv() {
                    Ok(r) => {
                        got = Some(r);
                        true
                    }
                    Err(mpsc::TryRecvError::Disconnected) => true,
                    Err(mpsc::TryRecvError::Empty) => Instant::now() >= deadline,
                },
                None,
            );
            got.map_or(Fetch::TimedOut, Fetch::Releases)
        }
    };

    let releases = match fetch {
        Fetch::TimedOut => {
            eprintln!("Error: Timed out while checking for updates.");
            return 1;
        }
        Fetch::Skipped => {
            eprintln!(
                "Error: Unable to check for updates (no valid update source; see warnings below)."
            );
            return 1;
        }
        Fetch::Releases(r) => {
            report.errors(r.errors);
            r.releases
        }
    };
    if releases.is_empty() {
        eprintln!("Error: No release information was returned for this AppImage.");
        return 1;
    }

    let selectable: Vec<&Release> = releases.iter().filter(|r| r.is_new || force).collect();
    if selectable.is_empty() {
        println!(
            "{}",
            style(
                "Your AppImage is already up to date. No updates available.",
                "32"
            )
        );
        return 0;
    }
    let default = selectable
        .iter()
        .position(|r| r.is_latest && (force || r.is_new));

    println!("Available updates:");
    for (i, r) in selectable.iter().enumerate() {
        let mut line = r.version.clone();
        if !r.date.is_empty() {
            if !r.version.is_empty() {
                line += " | ";
            }
            line += &format_date_time(&r.date);
        }
        if r.is_new {
            line += if r.is_latest {
                "  <-- new (latest)"
            } else {
                "  <-- new"
            };
        } else if r.is_latest {
            line += "  <-- latest";
        }
        let bold = r.is_new && r.is_latest;
        println!(
            "[{}] {}",
            i + 1,
            if bold { style(&line, "1") } else { line }
        );
    }

    let selection = loop {
        print!("\nSelect a release to update to");
        if let Some(d) = default {
            print!(" [default: {}]", selectable[d].version);
        }
        print!(" (1-{}, or 'c' to cancel): ", selectable.len());
        let _ = std::io::stdout().flush();

        let Some(line) = read_line() else {
            println!("Update cancelled (no input from stdin).");
            return 1;
        };
        let line = line.trim();
        if line.eq_ignore_ascii_case("c") || line.eq_ignore_ascii_case("cancel") {
            println!("Update cancelled by user.");
            return 0;
        }
        if line.is_empty()
            && let Some(d) = default
        {
            break d;
        }
        if let Ok(n) = line.parse::<usize>()
            && (1..=selectable.len()).contains(&n)
        {
            break n - 1;
        }
        println!("Invalid selection. Try again.");
    };
    println!();

    let release = selectable[selection].clone();
    let results = run_updates(&[(md, release)], &settings, report);
    println!();
    if results[0] {
        println!("{}", style("Update completed successfully.", "32"));
        0
    } else {
        eprintln!("Update failed.");
        1
    }
}

// ----------------- --update-all -----------------

pub fn update_all(force: bool, report: &Report) -> i32 {
    let settings = Settings::load();
    let apps = registered(&settings, report);
    if apps.is_empty() {
        println!("No registered AppImages found.");
        return 0;
    }

    let total = apps.len();
    let done = AtomicUsize::new(0);
    let finished = AtomicBool::new(false);
    let concurrency = settings.update_concurrency.max(1) as usize;
    let any_fetch = apps
        .iter()
        .any(|a| matches!(a.updater.kind.as_str(), "json" | "static"));

    let check = |apps: Vec<AppImageMetadata>| {
        let entries = check_all(
            apps,
            force,
            concurrency,
            &settings.update_headers,
            report,
            &done,
        );
        finished.store(true, Ordering::Release);
        entries
    };
    let mut entries = if any_fetch {
        std::thread::scope(|s| {
            let handle = s.spawn(|| check(apps));
            let suffix = || format!("({}/{total})", done.load(Ordering::Acquire));
            spin_until(
                "Checking for updates",
                || finished.load(Ordering::Acquire),
                Some(&suffix),
            );
            handle.join().unwrap()
        })
    } else {
        check(apps)
    };
    // Fetches finish in any order; present them by name.
    entries.sort_by_key(|(md, _, _)| md.name.to_lowercase());

    print_check_summary(&entries);
    let check_problems = entries
        .iter()
        .any(|(_, o, _)| matches!(o, Outcome::TimedOut | Outcome::NoReleaseInfo));

    let pending: Vec<(AppImageMetadata, Release)> = entries
        .into_iter()
        .filter_map(|(md, _, release)| Some((md, release?)))
        .collect();
    if pending.is_empty() {
        println!("No updates found.");
        return i32::from(check_problems);
    }

    let name_width = pending
        .iter()
        .map(|(md, _)| md.name.chars().count())
        .max()
        .unwrap_or(0);
    let current_width = pending
        .iter()
        .map(|(md, _)| md.current_version().chars().count())
        .max()
        .unwrap_or(0);
    let arrow = if use_unicode() { "→" } else { "->" };
    println!("{}", style("Updates available:", "1"));
    for (md, r) in &pending {
        println!(
            "  {}  {}  {arrow}  {}",
            pad(&md.name, name_width),
            pad(md.current_version(), current_width),
            style(&r.version, "32")
        );
    }

    print!("\nUpdate all? [Y/n] ");
    let _ = std::io::stdout().flush();
    let Some(response) = read_line() else {
        println!("Aborting updates (no input from stdin).");
        return 1;
    };
    let response = response.trim();
    if !response.is_empty() && response.to_lowercase() != "y" {
        println!("Aborting updates.");
        return 0;
    }
    println!();

    let results = run_updates(&pending, &settings, report);
    let failed: Vec<&str> = pending
        .iter()
        .zip(&results)
        .filter(|(_, ok)| !**ok)
        .map(|((md, _), _)| md.name.as_str())
        .collect();
    let succeeded = results.len() - failed.len();

    println!();
    if failed.is_empty() {
        println!(
            "{}",
            style(
                &format!("{succeeded} AppImage(s) updated successfully."),
                "32"
            )
        );
    } else {
        let msg = format!(
            "{succeeded} updated, {} failed: {}",
            failed.len(),
            failed.join(", ")
        );
        println!("{}", style(&msg, "31"));
    }
    i32::from(!failed.is_empty() || check_problems)
}

type Checked = (AppImageMetadata, Outcome, Option<Release>);

/// Checks every app, at most `concurrency` at a time, each with its own timeout. A fetch that
/// times out is abandoned (its thread finishes on its own) and frees its slot.
fn check_all(
    apps: Vec<AppImageMetadata>,
    force: bool,
    concurrency: usize,
    headers: &[UpdateHeader],
    report: &Report,
    done: &AtomicUsize,
) -> Vec<Checked> {
    let mut queue: VecDeque<AppImageMetadata> = apps.into();
    let mut running: HashMap<usize, (AppImageMetadata, Instant)> = HashMap::new();
    let mut entries = Vec::new();
    let (tx, rx) = mpsc::channel::<(usize, FetchResult)>();
    let mut next_id = 0;

    let finish = |md: AppImageMetadata, fetch: Fetch, entries: &mut Vec<Checked>| {
        if let Fetch::Releases(r) = &fetch {
            report.errors(r.errors.iter().cloned());
        }
        let (outcome, release) = outcome_of(&fetch, force);
        entries.push((md, outcome, release));
        done.fetch_add(1, Ordering::AcqRel);
    };

    loop {
        while running.len() < concurrency
            && let Some(md) = queue.pop_front()
        {
            match start_fetch(&md, headers, report) {
                None => finish(md, Fetch::Skipped, &mut entries),
                Some(fetch_rx) => {
                    let id = next_id;
                    next_id += 1;
                    let tx = tx.clone();
                    std::thread::spawn(move || {
                        if let Ok(r) = fetch_rx.recv() {
                            let _ = tx.send((id, r));
                        }
                    });
                    running.insert(id, (md, Instant::now() + FETCH_TIMEOUT));
                }
            }
        }
        if running.is_empty() {
            break;
        }
        let deadline = running.values().map(|(_, d)| *d).min().unwrap();
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok((id, result)) => {
                // Ignore late answers from fetches that already timed out.
                if let Some((md, _)) = running.remove(&id) {
                    finish(md, Fetch::Releases(result), &mut entries);
                }
            }
            Err(_) => {
                let now = Instant::now();
                let expired: Vec<usize> = running
                    .iter()
                    .filter(|(_, (_, d))| *d <= now)
                    .map(|(id, _)| *id)
                    .collect();
                for id in expired {
                    let (md, _) = running.remove(&id).unwrap();
                    finish(md, Fetch::TimedOut, &mut entries);
                }
            }
        }
    }
    entries
}

fn print_check_summary(entries: &[Checked]) {
    let count = |o: Outcome| entries.iter().filter(|(_, x, _)| *x == o).count();
    let parts: Vec<String> = [
        (Outcome::UpdateAvailable, "with updates"),
        (Outcome::UpToDate, "up to date"),
        (Outcome::TimedOut, "timed out"),
        (Outcome::NoReleaseInfo, "returned no release info"),
        (Outcome::Skipped, "skipped (no valid update source)"),
    ]
    .into_iter()
    .filter(|(o, _)| count(*o) > 0)
    .map(|(o, label)| format!("{} {label}", count(o)))
    .collect();
    println!(
        "Checked {} AppImage(s): {}",
        entries.len(),
        parts.join(", ")
    );
    for (md, outcome, _) in entries {
        match outcome {
            Outcome::TimedOut => {
                println!("{}", style(&format!("  ! {}: timed out", md.name), "33"))
            }
            Outcome::NoReleaseInfo => {
                println!(
                    "{}",
                    style(&format!("  ! {}: no release info returned", md.name), "33")
                )
            }
            _ => {}
        }
    }
    println!();
}

// ----------------- Running updates with a progress block -----------------

#[derive(Clone, Copy, PartialEq)]
enum RowState {
    Waiting,
    Downloading,
    Extracting,
    Installing,
    Done,
    Failed,
}

struct Row {
    name: String,
    version: String,
    state: RowState,
    printed: RowState,
    received: u64,
    total: Option<u64>,
}

/// One row of the progress block, e.g.
/// `↓ Krita      ████████░░░░  62%  14.2 MB / 22.9 MB` or `✓ Obsidian   updated to 1.6.0`.
fn format_row(row: &Row, name_width: usize, show_bar: bool, term_width: usize) -> String {
    let uni = use_unicode();
    let pick = |u: &'static str, a: &'static str| if uni { u } else { a };
    let (icon, color, mut detail) = match row.state {
        RowState::Waiting => (pick("·", "."), "2", "waiting".to_string()),
        RowState::Downloading => {
            let total = row.total.map_or(-1, |t| t as i64);
            let detail = if show_bar && total > 0 {
                let text = update_download_text(row.received as i64, total);
                let frac = (row.received as f64 / total as f64).clamp(0.0, 1.0);
                const BAR: usize = 12;
                let filled = (frac * BAR as f64 + 0.5) as usize;
                let bar = pick("█", "#").repeat(filled) + &pick("░", "-").repeat(BAR - filled);
                format!("{bar} {:>3}%  {text}", format!("{:.0}", frac * 100.0))
            } else if show_bar {
                update_download_text(row.received as i64, total)
            } else {
                "downloading...".to_string()
            };
            (pick("↓", ">"), "36", detail)
        }
        RowState::Extracting => (pick("»", "*"), "36", "extracting...".to_string()),
        RowState::Installing => (pick("»", "*"), "36", "installing...".to_string()),
        RowState::Done => {
            let d = if row.version.is_empty() {
                "updated".to_string()
            } else {
                format!("updated to {}", row.version)
            };
            (pick("✓", "+"), "32", d)
        }
        RowState::Failed => (pick("✗", "x"), "31", "failed".to_string()),
    };
    // Keep each row on one terminal line, or the in-place redraw drifts.
    if term_width > 0 {
        let avail = term_width.saturating_sub(1 + name_width + 4);
        detail = detail.chars().take(avail).collect();
    }
    let final_state = matches!(row.state, RowState::Done | RowState::Failed);
    format!(
        "{} {}  {}",
        style(icon, color),
        pad(&row.name, name_width),
        if final_state {
            style(&detail, color)
        } else {
            detail
        }
    )
}

/// Runs the updates (at most `update_concurrency` at a time) with a live progress row for each.
/// Redrawn in place on a terminal with room for it; otherwise one line per state change.
fn run_updates(
    pending: &[(AppImageMetadata, Release)],
    settings: &Settings,
    report: &Report,
) -> Vec<bool> {
    let rows: Vec<Row> = pending
        .iter()
        .map(|(md, r)| Row {
            name: md.name.clone(),
            version: r.version.clone(),
            state: RowState::Waiting,
            printed: RowState::Waiting,
            received: 0,
            total: None,
        })
        .collect();
    let name_width = rows
        .iter()
        .map(|r| r.name.chars().count())
        .max()
        .unwrap_or(0);
    let in_place = stdout_is_tty() && pending.len() + 2 < terminal_size().1;
    {
        let width = if in_place { terminal_size().0 } else { 0 };
        let mut out = std::io::stdout().lock();
        for row in &rows {
            let _ = writeln!(out, "{}", format_row(row, name_width, in_place, width));
        }
        let _ = out.flush();
    }

    let rows = Mutex::new(rows);
    let results = Mutex::new(vec![false; pending.len()]);
    let queue = Mutex::new((0..pending.len()).collect::<VecDeque<usize>>());
    let workers = (settings.update_concurrency.max(1) as usize).min(pending.len());
    let active = AtomicUsize::new(workers);

    let render = || {
        let mut rows = rows.lock().unwrap();
        let mut out = std::io::stdout().lock();
        if in_place {
            let width = terminal_size().0;
            let _ = write!(out, "\r\x1b[{}A", rows.len());
            for row in rows.iter() {
                let _ = writeln!(out, "\x1b[2K\r{}", format_row(row, name_width, true, width));
            }
        } else {
            for row in rows.iter_mut().filter(|r| r.state != r.printed) {
                row.printed = row.state;
                let _ = writeln!(out, "{}", format_row(row, name_width, false, 0));
            }
        }
        let _ = out.flush();
    };

    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let next = queue.lock().unwrap().pop_front();
                    let Some(i) = next else { break };
                    let (md, release) = &pending[i];
                    let set = |f: &dyn Fn(&mut Row)| f(&mut rows.lock().unwrap()[i]);
                    let result = update_appimage(
                        &md.path,
                        &release.download,
                        &release.version,
                        &release.date,
                        settings.keep_backup,
                        &mut |state| match state {
                            UpdateState::Downloading { received, total } => set(&|r| {
                                r.state = RowState::Downloading;
                                r.received = received;
                                r.total = total;
                            }),
                            UpdateState::Extracting => set(&|r| r.state = RowState::Extracting),
                            UpdateState::Installing => set(&|r| r.state = RowState::Installing),
                            UpdateState::Success => set(&|r| r.state = RowState::Done),
                            UpdateState::Failed => set(&|r| r.state = RowState::Failed),
                        },
                    );
                    if let Err(e) = &result {
                        report.error(e.0.clone());
                    }
                    let ok = result.is_ok();
                    set(&|r| r.state = if ok { RowState::Done } else { RowState::Failed });
                    results.lock().unwrap()[i] = ok;
                }
                active.fetch_sub(1, Ordering::AcqRel);
            });
        }
        while active.load(Ordering::Acquire) > 0 {
            std::thread::sleep(Duration::from_millis(100));
            render();
        }
    });
    render();
    results.into_inner().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapping_matches_qt() {
        assert_eq!(wrap_text("", 18, ' '), [""]);
        assert_eq!(
            wrap_text("Nintendo 3DS video game console emulator", 38, ' '),
            ["Nintendo 3DS video game console ", "emulator"]
        );
        // Parts keep their delimiter; overlong parts are chopped.
        assert_eq!(
            wrap_text(
                "/home/user/Applications/averyveryverylongname.appimage",
                10,
                '/'
            ),
            [
                "home/user/",
                "Applicatio",
                "ns/",
                "averyveryv",
                "erylongnam",
                "e.appimage"
            ]
        );
        assert_eq!(wrap_text("a b", 0, ' '), ["a", " ", "b"]); // width 0 acts as 1
    }

    fn row(state: RowState) -> Row {
        Row {
            name: "xemu".into(),
            version: "v1".into(),
            state,
            printed: state,
            received: 50,
            total: Some(100),
        }
    }

    #[test]
    fn rows_without_a_terminal() {
        // Not a TTY under `cargo test`: ASCII icons, no colour, no bar.
        assert_eq!(
            format_row(&row(RowState::Waiting), 6, false, 0),
            ". xemu    waiting"
        );
        assert_eq!(
            format_row(&row(RowState::Downloading), 6, false, 0),
            "> xemu    downloading..."
        );
        assert_eq!(
            format_row(&row(RowState::Done), 4, false, 0),
            "+ xemu  updated to v1"
        );
        assert_eq!(
            format_row(&row(RowState::Failed), 4, false, 0),
            "x xemu  failed"
        );
        let bar = format_row(&row(RowState::Downloading), 4, true, 0);
        assert!(bar.starts_with("> xemu  ######------  50%  "), "{bar}");
        // Truncated to the terminal width: 1 + name + 4 columns are reserved.
        assert_eq!(
            format_row(&row(RowState::Done), 4, false, 15),
            "+ xemu  update"
        );
    }
}
