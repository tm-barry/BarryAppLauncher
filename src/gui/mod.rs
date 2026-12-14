//! The Slint GUI (port of `AppImageManager` and the QML pages).
//!
//! Everything the UI shows lives in [`State`] on the UI thread. Slow work (reading metadata,
//! fetching releases, updating) runs on worker threads, which hand their results back with
//! [`post`].

mod icons;
#[cfg(test)]
mod snapshot;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;

use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use barryapplauncher::core::appimage::make_executable;
use barryapplauncher::core::dates::update_download_text;
use barryapplauncher::core::integration::{
    self, AppImageMetadata, MetadataAction, read_metadata_with, registered_list,
};
use barryapplauncher::core::launch;
use barryapplauncher::core::settings::{FileOperation, Settings, Theme, UpdateHeader};
use barryapplauncher::core::updater::install::{UpdateState, update_appimage};
use barryapplauncher::core::updater::{
    Release, UpdaterFilter, UpdaterPreset, default_presets, fetch_releases, fill_preset_url,
    preset_placeholders,
};

use icons::IconData;

slint::include_modules!();

/// Icon sizes on screen (logical pixels); icons are decoded at these times the scale factor.
const LIST_ICON_SIZE: f32 = 48.0;
const LIST_ICON_SIZE_COMPACT: f32 = 32.0;
const INFO_ICON_SIZE: f32 = 96.0;

/// A decoded list icon, kept between list loads.
#[derive(Clone)]
struct CachedIcon {
    /// The file's modification time when decoded.
    modified: Option<std::time::SystemTime>,
    /// Pixel sizes decoded for (normal, compact).
    sizes: (u32, u32),
    normal: Option<slint::Image>,
    compact: Option<slint::Image>,
}

/// What a cached icon was decoded from: the file's modification time and the pixel sizes.
type IconKey = (Option<std::time::SystemTime>, (u32, u32));

/// The result of checking one list icon in the background.
enum IconCheck {
    /// The cached one is still current.
    Unchanged,
    Decoded(Option<std::time::SystemTime>, Option<Vec<IconData>>),
}

/// One registered AppImage in the list, with what the last update check found.
struct ListedApp {
    meta: AppImageMetadata,
    icon: Option<CachedIcon>,
    releases: Vec<Release>,
    /// Release chosen for "Update All" (starts as the latest new one).
    selected: Option<usize>,
    /// Update progress; `None` while waiting for its turn.
    progress: Option<UpdateState>,
}

impl ListedApp {
    fn has_new_release(&self) -> bool {
        self.releases.iter().any(|r| r.is_new)
    }
}

/// The AppImage on the AppInfo page, with its (possibly edited, unsaved) update settings.
struct CurrentApp {
    meta: AppImageMetadata,
    icon: Option<slint::Image>,
    /// The update settings in `meta.updater` differ from what's saved.
    dirty: bool,
    /// From "Check for Update".
    releases: Vec<Release>,
    progress: Option<UpdateState>,
}

/// Where to go once the unsaved-changes question is answered.
enum Pending {
    Back,
    Open(PathBuf),
    Quit,
}

/// The "Apply Preset" dialog.
struct PresetDialog {
    preset: UpdaterPreset,
    names: Vec<String>,
    values: Vec<String>,
}

impl PresetDialog {
    fn url(&self) -> String {
        let pairs: Vec<(String, String)> = self
            .names
            .iter()
            .cloned()
            .zip(self.values.iter().cloned())
            .collect();
        fill_preset_url(&self.preset.settings.url, &pairs)
    }

    fn valid(&self) -> bool {
        self.values.iter().all(|v| !v.trim().is_empty())
    }
}

type Waiter = Box<dyn FnOnce(&Rc<Gui>)>;

/// (fraction, indeterminate, text) for a progress bar (Qt's `FormatterUtil`).
fn progress_view(progress: Option<UpdateState>) -> (f32, bool, String) {
    match progress {
        None => (0.0, false, "Waiting...".into()),
        Some(UpdateState::Downloading {
            received,
            total: Some(total),
        }) if total > 0 => (
            received as f32 / total as f32,
            false,
            update_download_text(received as i64, total as i64),
        ),
        Some(UpdateState::Downloading { .. }) => (0.0, true, "Downloading...".into()),
        Some(UpdateState::Extracting) => (0.0, true, "Extracting...".into()),
        Some(UpdateState::Installing) => (0.0, true, "Installing...".into()),
        Some(UpdateState::Success) => (1.0, false, "Success".into()),
        Some(UpdateState::Failed) => (0.0, false, "Failed".into()),
    }
}

/// Passes progress on at most ~10 times a second (every change of step still goes through).
/// A download reports every network read, often a few KiB, which would flood the UI thread.
fn throttled(mut report: impl FnMut(UpdateState)) -> impl FnMut(UpdateState) {
    let mut last: Option<(std::mem::Discriminant<UpdateState>, std::time::Instant)> = None;
    move |state| {
        let kind = std::mem::discriminant(&state);
        let now = std::time::Instant::now();
        let finished = matches!(
            state,
            UpdateState::Downloading { received, total: Some(total) } if received >= total
        );
        let due = match last {
            Some((k, at)) => k != kind || finished || now.duration_since(at).as_millis() >= 100,
            None => true,
        };
        if due {
            last = Some((kind, now));
            report(state);
        }
    }
}

#[derive(Default)]
struct State {
    settings: Settings,
    /// In display order: apps with a new release first, then by name.
    apps: Vec<ListedApp>,
    loading_list: bool,
    /// Run once the list load in progress finishes (Qt chained on the coalesced future).
    list_waiters: Vec<Waiter>,
    /// Operations on a single AppImage in progress (Qt's reference-counted "busy").
    busy: u32,
    updating: bool,
    current: Option<CurrentApp>,
    pending: Option<Pending>,
    presets: Vec<UpdaterPreset>,
    preset_dialog: Option<PresetDialog>,
    generation: i32,
    /// Update headers being edited in Preferences.
    draft_headers: Vec<UpdateHeader>,
    detected_terminal: Option<String>,
    detected_editor: Option<String>,
    /// Decoded list icons by icon path.
    icon_cache: HashMap<String, CachedIcon>,
}

struct Gui {
    ui: slint::Weak<AppWindow>,
    state: RefCell<State>,
    rows: Rc<VecModel<AppRow>>,
    filters: Rc<VecModel<FilterItem>>,
    headers: Rc<VecModel<HeaderItem>>,
}

thread_local! {
    static GUI: RefCell<Option<Rc<Gui>>> = const { RefCell::new(None) };
}

/// Runs `f` on the UI thread with the GUI; callable from any thread.
fn post(f: impl FnOnce(&Rc<Gui>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(gui) = GUI.with(|g| g.borrow().clone()) {
            f(&gui);
        }
    });
}

/// Runs `work` on a new thread, then `done` with its result on the UI thread.
fn background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&Rc<Gui>, T) + Send + 'static,
) {
    std::thread::spawn(move || {
        let result = work();
        post(move |gui| done(gui, result));
    });
}

/// Runs `job` for every item on at most `limit` threads at once, blocking until all are done.
fn run_limited<T: Send>(items: Vec<T>, limit: u32, job: impl Fn(T) + Sync) {
    let queue = Mutex::new(VecDeque::from(items));
    let workers = (limit.max(1) as usize).min(queue.lock().unwrap().len());
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let next = queue.lock().unwrap().pop_front();
                    match next {
                        Some(item) => job(item),
                        None => break,
                    }
                }
            });
        }
    });
}

impl Gui {
    fn state<R>(&self, f: impl FnOnce(&AppState) -> R) -> Option<R> {
        self.ui.upgrade().map(|ui| f(&ui.global::<AppState>()))
    }

    // ----------------- Messages -----------------

    /// Shows an error dialog (Qt's `ErrorManager`). Messages that arrive while it's open are
    /// added to it; Qt replaced the text, so only the last one was readable.
    fn show_message(&self, title: &str, message: &str) {
        if message.is_empty() {
            return;
        }
        self.state(|s| {
            let current = s.get_message_text();
            if current.is_empty() {
                s.set_message_title(title.into());
                s.set_message_text(message.into());
            } else if !current.split("\n\n").any(|m| m == message) {
                s.set_message_text(format!("{current}\n\n{message}").into());
            }
        });
    }

    fn show_error(&self, message: &str) {
        self.show_message("Error", message);
    }

    fn show_errors(&self, messages: &[String]) {
        for m in messages {
            self.show_error(m);
        }
    }

    // ----------------- Busy flags -----------------

    fn busy_begin(&self) {
        let mut st = self.state.borrow_mut();
        st.busy += 1;
        drop(st);
        self.state(|s| s.set_loading_app(true));
    }

    fn busy_end(&self) {
        let mut st = self.state.borrow_mut();
        st.busy = st.busy.saturating_sub(1);
        let busy = st.busy > 0;
        drop(st);
        self.state(|s| s.set_loading_app(busy));
    }

    fn set_loading_list(&self, loading: bool) {
        self.state.borrow_mut().loading_list = loading;
        self.state(|s| s.set_loading_list(loading));
    }

    fn set_updating(&self, updating: bool) {
        self.state.borrow_mut().updating = updating;
        self.state(|s| s.set_updating(updating));
    }

    // ----------------- App list -----------------

    fn row(app: &ListedApp, section: &str) -> AppRow {
        let selected = app.selected.and_then(|i| app.releases.get(i));
        let (progress, indeterminate, text) = progress_view(app.progress);
        let releases: Vec<ReleaseItem> = app
            .releases
            .iter()
            .enumerate()
            .map(|(i, r)| ReleaseItem {
                version: r.version.as_str().into(),
                is_new: r.is_new,
                selected: app.selected == Some(i),
            })
            .collect();
        AppRow {
            path: app.meta.path.to_string_lossy().as_ref().into(),
            name: app.meta.name.as_str().into(),
            version: selected
                .map_or(app.meta.current_version(), |r| r.version.as_str())
                .into(),
            version_bold: selected.is_some(),
            comment: app.meta.comment.as_str().into(),
            has_icon: app.icon.as_ref().is_some_and(|i| i.normal.is_some()),
            icon: app
                .icon
                .as_ref()
                .and_then(|i| i.normal.clone())
                .unwrap_or_default(),
            icon_compact: app
                .icon
                .as_ref()
                .and_then(|i| i.compact.clone())
                .unwrap_or_default(),
            section: section.into(),
            has_new_release: app.has_new_release(),
            releases: ModelRc::new(VecModel::from(releases)),
            has_selected: selected.is_some(),
            progress,
            progress_indeterminate: indeterminate,
            progress_text: text.into(),
        }
    }

    /// Sorts (new releases first, then by name) and rebuilds the list rows.
    fn rebuild_rows(&self) {
        let mut st = self.state.borrow_mut();
        st.apps
            .sort_by_cached_key(|a| (!a.has_new_release(), a.meta.name.to_lowercase()));
        let mut last_section = None;
        let rows: Vec<AppRow> = st
            .apps
            .iter()
            .map(|app| {
                let new = app.has_new_release();
                let section = if last_section != Some(new) {
                    last_section = Some(new);
                    if new {
                        "Updates Available"
                    } else {
                        "Registered"
                    }
                } else {
                    ""
                };
                Self::row(app, section)
            })
            .collect();
        let any_new = st.apps.iter().any(ListedApp::has_new_release);
        drop(st);
        self.rows.set_vec(rows);
        self.state(|s| s.set_has_any_new_release(any_new));
    }

    /// Refreshes one row in place (keeps the scroll position).
    fn refresh_row(&self, path: &Path) {
        let st = self.state.borrow();
        let Some(index) = st.apps.iter().position(|a| a.meta.path == path) else {
            return;
        };
        let section = self
            .rows
            .row_data(index)
            .map(|r| r.section)
            .unwrap_or_default();
        let row = Self::row(&st.apps[index], &section);
        drop(st);
        self.rows.set_row_data(index, row);
    }

    /// `loadAppImageList`. A load already in progress is reused; `then` runs when it's done.
    fn load_list(self: &Rc<Self>, then: Option<Waiter>) {
        let mut st = self.state.borrow_mut();
        st.list_waiters.extend(then);
        if st.loading_list {
            return;
        }
        let dir = st.settings.app_image_location.clone();
        drop(st);
        self.set_loading_list(true);

        background(
            move || registered_list(&dir),
            |gui, list: Vec<AppImageMetadata>| {
                let mut errors = Vec::new();
                {
                    // Icons come from the cache for now; `load_list_icons` checks them.
                    let mut st = gui.state.borrow_mut();
                    let apps = list
                        .into_iter()
                        .map(|meta| {
                            errors.extend(meta.warnings.iter().cloned());
                            ListedApp {
                                icon: st.icon_cache.get(&meta.icon_path).cloned(),
                                meta,
                                releases: Vec::new(),
                                selected: None,
                                progress: None,
                            }
                        })
                        .collect();
                    st.apps = apps;
                }
                gui.rebuild_rows();
                gui.set_loading_list(false);
                gui.load_list_icons();
                gui.show_errors(&errors);
                let waiters = std::mem::take(&mut gui.state.borrow_mut().list_waiters);
                for w in waiters {
                    w(gui);
                }
            },
        );
    }

    /// Pixel size for something shown at `logical` pixels.
    fn pixels(&self, logical: f32) -> u32 {
        let scale = self
            .ui
            .upgrade()
            .map_or(1.0, |ui| ui.window().scale_factor());
        (logical * scale).round().max(1.0) as u32
    }

    fn list_icon_sizes(&self) -> (u32, u32) {
        (
            self.pixels(LIST_ICON_SIZE),
            self.pixels(LIST_ICON_SIZE_COMPACT),
        )
    }

    /// Decodes the list icons that are new, changed on disk or cached at another size (in
    /// parallel), and updates their rows.
    fn load_list_icons(self: &Rc<Self>) {
        let sizes = self.list_icon_sizes();
        let st = self.state.borrow();
        // (icon path, what the cache holds for it: modification time and sizes)
        let mut jobs: Vec<(String, Option<IconKey>)> = Vec::new();
        for app in &st.apps {
            let path = &app.meta.icon_path;
            if !jobs.iter().any(|(p, _)| p == path) {
                let cached = st.icon_cache.get(path).map(|c| (c.modified, c.sizes));
                jobs.push((path.clone(), cached));
            }
        }
        drop(st);
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8)) as u32;
        background(
            move || {
                let results = Mutex::new(Vec::new());
                run_limited(jobs, threads, |(path, cached)| {
                    let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
                    let check = if cached == Some((modified, sizes)) {
                        IconCheck::Unchanged
                    } else {
                        IconCheck::Decoded(modified, icons::load_sizes(&path, &[sizes.0, sizes.1]))
                    };
                    results.lock().unwrap().push((path, check));
                });
                results.into_inner().unwrap()
            },
            move |gui, results: Vec<(String, IconCheck)>| {
                let mut changed = Vec::new();
                {
                    let mut st = gui.state.borrow_mut();
                    let mut cache = std::mem::take(&mut st.icon_cache);
                    let mut fresh = HashMap::new();
                    for (path, check) in results {
                        let entry = match check {
                            IconCheck::Unchanged => cache.remove(&path),
                            IconCheck::Decoded(modified, data) => {
                                let mut images =
                                    data.unwrap_or_default().into_iter().map(icons::to_image);
                                let normal = images.next().flatten();
                                let compact = images.next().flatten();
                                changed.push(path.clone());
                                Some(CachedIcon {
                                    modified,
                                    sizes,
                                    normal,
                                    compact,
                                })
                            }
                        };
                        if let Some(entry) = entry {
                            fresh.insert(path, entry);
                        }
                    }
                    // Icons of apps no longer listed are dropped.
                    st.icon_cache = fresh;
                    let State {
                        apps, icon_cache, ..
                    } = &mut *st;
                    for app in apps.iter_mut() {
                        app.icon = icon_cache.get(&app.meta.icon_path).cloned();
                    }
                }
                let paths: Vec<PathBuf> = gui
                    .state
                    .borrow()
                    .apps
                    .iter()
                    .filter(|a| changed.contains(&a.meta.icon_path))
                    .map(|a| a.meta.path.clone())
                    .collect();
                for path in paths {
                    gui.refresh_row(&path);
                }
                // The window's scale may have changed (or become known) meanwhile.
                if gui.list_icon_sizes() != sizes {
                    gui.load_list_icons();
                }
            },
        );
    }

    /// The window moved to a screen with another scale: icons are decoded again to fit.
    fn scale_changed(self: &Rc<Self>) {
        self.load_list_icons();
        let icon_path = self
            .state
            .borrow()
            .current
            .as_ref()
            .map(|c| c.meta.icon_path.clone());
        // Only icons on disk; one inside a (since unmounted) AppImage keeps its size.
        if let Some(icon_path) = icon_path.filter(|p| Path::new(p).exists()) {
            let size = self.pixels(INFO_ICON_SIZE);
            background(
                move || icons::load(&icon_path, size),
                |gui, icon| {
                    if let Some(icon) = icon.and_then(icons::to_image)
                        && let Some(app) = gui.state.borrow_mut().current.as_mut()
                    {
                        app.icon = Some(icon);
                    }
                    gui.push_app(false);
                },
            );
        }
    }

    /// `checkForAllUpdates`: reload the list, then fetch every app's releases.
    fn check_all_updates(self: &Rc<Self>) {
        self.load_list(Some(Box::new(|gui| gui.fetch_all_releases())));
    }

    fn fetch_all_releases(self: &Rc<Self>) {
        let st = self.state.borrow();
        let jobs: Vec<(PathBuf, AppImageMetadata)> = st
            .apps
            .iter()
            .filter(|a| !a.meta.updater.kind.is_empty())
            .map(|a| (a.meta.path.clone(), a.meta.clone()))
            .collect();
        let headers = st.settings.update_headers.clone();
        let limit = st.settings.update_concurrency;
        drop(st);
        self.set_loading_list(true);

        background(
            move || {
                let results = Mutex::new(Vec::new());
                run_limited(jobs, limit, |(path, meta)| {
                    let fetched = fetch_releases(
                        &meta.updater,
                        &meta.update_current_version,
                        &meta.update_current_date,
                        &headers,
                    );
                    results.lock().unwrap().push((path, fetched));
                });
                results.into_inner().unwrap()
            },
            |gui, results| {
                let mut errors = Vec::new();
                {
                    let mut st = gui.state.borrow_mut();
                    for (path, fetched) in results {
                        errors.extend(fetched.errors);
                        if let Some(app) = st.apps.iter_mut().find(|a| a.meta.path == path) {
                            app.selected = fetched
                                .releases
                                .iter()
                                .position(|r| r.is_new && r.is_latest);
                            app.releases = fetched.releases;
                        }
                    }
                }
                gui.rebuild_rows();
                gui.set_loading_list(false);
                gui.show_errors(&errors);
            },
        );
    }

    /// Picks (or, picked again, clears) the release to install for one app.
    fn select_release(&self, path: &str, index: usize) {
        let path = PathBuf::from(path);
        {
            let mut st = self.state.borrow_mut();
            let Some(app) = st.apps.iter_mut().find(|a| a.meta.path == path) else {
                return;
            };
            app.selected = if app.selected == Some(index) {
                None
            } else {
                Some(index)
            };
        }
        self.refresh_row(&path);
    }

    /// `updateAllAppImages`: installs every selected release, `update_concurrency` at a time.
    fn update_all(self: &Rc<Self>) {
        let mut st = self.state.borrow_mut();
        if st.updating {
            return;
        }
        let jobs: Vec<(PathBuf, Release)> = st
            .apps
            .iter_mut()
            .filter_map(|a| {
                let release = a.releases.get(a.selected?)?.clone();
                a.progress = None;
                Some((a.meta.path.clone(), release))
            })
            .collect();
        let keep_backup = st.settings.keep_backup;
        let limit = st.settings.update_concurrency;
        drop(st);
        self.set_updating(true);
        self.rebuild_rows();

        background(
            move || {
                let results = Mutex::new(Vec::new());
                run_limited(jobs, limit, |(path, release)| {
                    let progress_path = path.clone();
                    let result = update_appimage(
                        &path,
                        &release.download,
                        &release.version,
                        &release.date,
                        keep_backup,
                        &mut throttled(move |state| {
                            let path = progress_path.clone();
                            post(move |gui| gui.set_progress(&path, state));
                        }),
                    );
                    results
                        .lock()
                        .unwrap()
                        .push((path, release.version, result.map_err(|e| e.0)));
                });
                results.into_inner().unwrap()
            },
            |gui, results| {
                let mut errors = Vec::new();
                {
                    let mut st = gui.state.borrow_mut();
                    for (path, version, result) in &results {
                        match result {
                            Ok(()) => {
                                if let Some(app) = st.apps.iter_mut().find(|a| a.meta.path == *path)
                                {
                                    app.meta.update_current_version = version.clone();
                                    app.releases.clear();
                                    app.selected = None;
                                }
                            }
                            Err(e) => errors.push(e.clone()),
                        }
                    }
                }
                gui.show_errors(&errors);
                // Keep failures visible; reload only when everything worked.
                if errors.is_empty() {
                    gui.load_list(None);
                } else {
                    gui.rebuild_rows();
                }
                gui.set_updating(false);
            },
        );
    }

    fn set_progress(&self, path: &Path, state: UpdateState) {
        {
            let mut st = self.state.borrow_mut();
            let Some(app) = st.apps.iter_mut().find(|a| a.meta.path == path) else {
                return;
            };
            app.progress = Some(state);
        }
        self.refresh_row(path);
    }

    // ----------------- Preferences -----------------

    fn save_settings(&self) {
        let saved = self.state.borrow().settings.save();
        if let Err(e) = saved {
            self.show_error(&format!("Failed to save settings: {e}"));
        }
    }

    /// Pushes the settings to the Preferences dialog. `reload_fields` also resets the
    /// override text boxes and the header rows.
    fn push_prefs(&self, reload_fields: bool) {
        let mut st = self.state.borrow_mut();
        let s = &st.settings;
        let location = s.app_image_location.to_string_lossy().into_owned();
        let operation = match s.file_operation {
            FileOperation::Move => 0,
            FileOperation::Copy => 1,
        };
        let terminal = s
            .terminal
            .clone()
            .or_else(|| st.detected_terminal.clone())
            .unwrap_or_default();
        let editor = s
            .text_editor
            .clone()
            .or_else(|| st.detected_editor.clone())
            .unwrap_or_default();
        let (keep_backup, concurrency) = (s.keep_backup, s.update_concurrency as i32);
        let headers: Vec<HeaderItem> = st
            .draft_headers
            .iter()
            .map(|h| HeaderItem {
                website: h.website.as_str().into(),
                header: h.header.as_str().into(),
                value: h.value.as_str().into(),
            })
            .collect();
        if reload_fields {
            st.generation += 1;
        }
        let generation = st.generation;
        drop(st);
        if reload_fields {
            self.headers.set_vec(headers);
        }
        self.state(|s| {
            s.set_pref_location(location.into());
            s.set_pref_file_operation(operation);
            s.set_pref_terminal(terminal.into());
            s.set_pref_text_editor(editor.into());
            s.set_pref_keep_backup(keep_backup);
            s.set_pref_concurrency(concurrency);
            s.set_prefs_generation(generation);
        });
    }

    fn open_preferences(&self) {
        {
            let mut st = self.state.borrow_mut();
            st.draft_headers = st.settings.update_headers.clone();
        }
        self.push_prefs(true);
        self.state(|s| {
            s.set_prefs_scroll(0.0);
            s.set_prefs_open(true);
        });
        // Show what "detect" would pick (running `xdg-mime` can take a moment).
        background(
            || (launch::detect_terminal(), launch::detect_text_editor()),
            |gui, (terminal, editor)| {
                {
                    let mut st = gui.state.borrow_mut();
                    st.detected_terminal = terminal;
                    st.detected_editor = Some(editor);
                }
                gui.push_prefs(true);
            },
        );
    }

    fn close_preferences(&self) {
        self.state.borrow_mut().draft_headers.clear();
        self.state(|s| s.set_prefs_open(false));
    }

    fn choose_location(&self) {
        let current = self.state.borrow().settings.app_image_location.clone();
        std::thread::spawn(move || {
            let start = current.parent().map(Path::to_path_buf).unwrap_or(current);
            let folder = rfd::FileDialog::new()
                .set_title("AppImage Default Location")
                .set_directory(start)
                .pick_folder();
            if let Some(folder) = folder {
                post(move |gui| {
                    gui.state.borrow_mut().settings.app_image_location = folder;
                    gui.save_settings();
                    gui.push_prefs(false);
                    gui.load_list(None);
                });
            }
        });
    }

    fn set_file_operation(&self, index: i32) {
        self.state.borrow_mut().settings.file_operation = if index == 1 {
            FileOperation::Copy
        } else {
            FileOperation::Move
        };
        self.save_settings();
    }

    fn set_keep_backup(&self, value: bool) {
        self.state.borrow_mut().settings.keep_backup = value;
        self.save_settings();
    }

    fn set_concurrency(&self, value: i32) {
        self.state.borrow_mut().settings.update_concurrency = value.clamp(1, 10) as u32;
        self.save_settings();
    }

    /// Saves the terminal override; empty means "detect". It must be a program on `$PATH`
    /// (or an absolute path to one).
    fn save_terminal(&self, value: String) {
        let value = value.trim().to_string();
        if !value.is_empty() && launch::find_executable(&value).is_none() {
            return self.show_error(&format!("Terminal not found: {value}"));
        }
        self.state.borrow_mut().settings.terminal = (!value.is_empty()).then_some(value);
        self.save_settings();
        self.push_prefs(true);
    }

    /// Saves the text editor override; empty means "detect". A command line is checked by
    /// its program (Qt checked the whole line, so `kate -b` couldn't be saved), a `.desktop`
    /// name by whether it's installed.
    fn save_text_editor(&self, value: String) {
        let value = value.trim().to_string();
        let found = value.is_empty()
            || if value.ends_with(".desktop") {
                launch::applications_dirs()
                    .iter()
                    .any(|d| d.join(&value).exists())
            } else {
                value
                    .split_whitespace()
                    .next()
                    .and_then(launch::find_executable)
                    .is_some()
            };
        if !found {
            return self.show_error(&format!("Text editor not found: {value}"));
        }
        self.state.borrow_mut().settings.text_editor = (!value.is_empty()).then_some(value);
        self.save_settings();
        self.push_prefs(true);
    }

    fn add_header(&self) {
        self.state
            .borrow_mut()
            .draft_headers
            .push(UpdateHeader::default());
        self.push_prefs(true);
    }

    fn remove_header(&self, index: usize) {
        {
            let mut st = self.state.borrow_mut();
            if index < st.draft_headers.len() {
                st.draft_headers.remove(index);
            }
        }
        self.push_prefs(true);
    }

    fn edit_header(&self, index: usize, website: String, header: String, value: String) {
        // The rows keep their own text, so the model isn't rebuilt.
        if let Some(h) = self.state.borrow_mut().draft_headers.get_mut(index) {
            *h = UpdateHeader {
                website,
                header,
                value,
            };
        }
    }

    /// Saves the headers that have a website and a header name (as Qt did).
    fn save_headers(&self) {
        {
            let mut st = self.state.borrow_mut();
            let headers: Vec<UpdateHeader> = st
                .draft_headers
                .iter()
                .filter(|h| !h.website.is_empty() && !h.header.is_empty())
                .cloned()
                .collect();
            st.settings.update_headers = headers.clone();
            st.draft_headers = headers;
        }
        self.save_settings();
        self.push_prefs(true);
    }

    /// `registerSelf`: integrates the running BarryAppLauncher AppImage, then restarts it
    /// from its new location.
    fn register_self(self: &Rc<Self>) {
        let path = std::env::var_os("APPIMAGE")
            .map(PathBuf::from)
            .filter(|p| p.exists());
        let Some(path) = path else {
            return self.show_error("Unable to locate the running AppImage.");
        };
        if integration::integrated_desktop_path(&path).is_some() {
            return self.show_error("BarryAppLauncher is already registered in the desktop menu.");
        }
        let settings = self.state.borrow().settings.clone();
        self.busy_begin();
        background(
            move || integration::register(&path, &settings),
            |gui, result| {
                gui.busy_end();
                match result {
                    Ok(registration) => {
                        gui.show_errors(&registration.warnings);
                        let new_path = registration.appimage_path.to_string_lossy().into_owned();
                        match launch::spawn_detached(&new_path, &[]) {
                            Ok(()) => {
                                let _ = slint::quit_event_loop();
                            }
                            Err(e) => {
                                gui.show_error(&format!("Failed to restart BarryAppLauncher: {e}"))
                            }
                        }
                    }
                    Err(e) => gui.show_error(&e.0),
                }
            },
        );
    }

    fn set_theme(&self, index: i32) {
        self.state.borrow_mut().settings.theme = Theme::from_index(index);
        self.state(|s| s.set_theme(index));
        self.save_settings();
    }

    fn toggle_compact(&self) {
        let mut st = self.state.borrow_mut();
        st.settings.app_list_compact_view = !st.settings.app_list_compact_view;
        let compact = st.settings.app_list_compact_view;
        let saved = st.settings.save();
        drop(st);
        self.state(|s| s.set_compact(compact));
        if let Err(e) = saved {
            self.show_error(&format!("Failed to save settings: {e}"));
        }
    }

    // ----------------- AppInfo -----------------

    /// Pushes the current AppImage to the page. `reload_fields` also resets the editable text
    /// boxes and the filter rows (after loading an AppImage or applying a preset).
    fn push_app(&self, reload_fields: bool) {
        let mut st = self.state.borrow_mut();
        let Some(app) = st.current.as_ref() else {
            return;
        };
        let meta = &app.meta;
        let u = &meta.updater;
        let releases: Vec<ReleaseItem> = app
            .releases
            .iter()
            .map(|r| ReleaseItem {
                version: r.version.as_str().into(),
                is_new: r.is_new,
                selected: false,
            })
            .collect();
        let details = AppDetails {
            path: meta.path.to_string_lossy().as_ref().into(),
            name: meta.name.as_str().into(),
            version: meta.current_version().into(),
            comment: meta.comment.as_str().into(),
            has_icon: app.icon.is_some(),
            icon: app.icon.clone().unwrap_or_default(),
            executable: meta.executable,
            integration: match (&meta.desktop_file_path, meta.internal_integration) {
                (None, _) => 0,
                (Some(_), true) => 1,
                (Some(_), false) => 2,
            },
            kind: meta.kind as i32,
            checksum: meta.checksum.as_str().into(),
            desktop_path: meta
                .desktop_file_path
                .as_deref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
                .into(),
            categories: meta.categories.as_str().into(),
            update_type: u.kind.as_str().into(),
            url: u.url.as_str().into(),
            download_field: u.download_field.as_str().into(),
            download_pattern: u.download_pattern.as_str().into(),
            version_field: u.version_field.as_str().into(),
            version_pattern: u.version_pattern.as_str().into(),
            date_field: u.date_field.as_str().into(),
            dirty: app.dirty,
            has_new_release: app.releases.iter().any(|r| r.is_new),
            releases: ModelRc::new(VecModel::from(releases)),
        };
        let filters: Vec<FilterItem> = u
            .filters
            .iter()
            .map(|f| FilterItem {
                field: f.field.as_str().into(),
                pattern: f.pattern.as_str().into(),
            })
            .collect();
        if reload_fields {
            st.generation += 1;
        }
        let generation = st.generation;
        drop(st);
        if reload_fields {
            self.filters.set_vec(filters);
        }
        self.state(|s| {
            s.set_app(details);
            s.set_app_generation(generation);
        });
        self.push_app_progress();
    }

    /// Pushes only the update progress of the current AppImage.
    fn push_app_progress(&self) {
        let progress = self
            .state
            .borrow()
            .current
            .as_ref()
            .and_then(|c| c.progress);
        let (progress, indeterminate, text) = progress_view(progress);
        self.state(|s| {
            s.set_app_progress(progress);
            s.set_app_progress_indeterminate(indeterminate);
            s.set_app_progress_text(text.into());
        });
    }

    /// Shows a freshly read AppImage on the AppInfo page.
    fn set_current(&self, meta: AppImageMetadata, icon: Option<slint::Image>) {
        self.state.borrow_mut().current = Some(CurrentApp {
            meta,
            icon,
            dirty: false,
            releases: Vec::new(),
            progress: None,
        });
        self.push_app(true);
        self.state(|s| {
            s.set_info_scroll(0.0);
            s.set_page(Page::AppInfo);
        });
    }

    fn current_path(&self) -> Option<PathBuf> {
        self.state
            .borrow()
            .current
            .as_ref()
            .map(|c| c.meta.path.clone())
    }

    /// `loadAppImageMetadata`: reads the AppImage (mounting it if needed) and shows its page.
    fn open_app(self: &Rc<Self>, path: PathBuf) {
        let path = std::path::absolute(&path).unwrap_or(path);
        let icon_size = self.pixels(INFO_ICON_SIZE);
        self.busy_begin();
        background(
            move || {
                let mut mount = None;
                let result = read_metadata_with(&path, MetadataAction::Default, &mut mount);
                // Decode the icon while the AppImage is still mounted.
                result.map(|meta| {
                    let icon = icons::load(&meta.icon_path, icon_size);
                    (meta, icon)
                })
            },
            |gui, result| {
                gui.busy_end();
                let (meta, icon) = match result {
                    Ok(r) => r,
                    Err(e) => return gui.show_error(&e.0),
                };
                gui.show_errors(&meta.warnings);
                gui.set_current(meta, icon.and_then(icons::to_image));
            },
        );
    }

    /// Runs `work` on the current AppImage's path in the background with the page marked busy,
    /// then `done` with the result. Errors are shown.
    fn with_current_busy<T: Send + 'static>(
        self: &Rc<Self>,
        work: impl FnOnce(PathBuf) -> barryapplauncher::core::error::Result<T> + Send + 'static,
        done: impl FnOnce(&Rc<Gui>, PathBuf, T) + Send + 'static,
    ) {
        let Some(path) = self.current_path() else {
            return;
        };
        self.busy_begin();
        let work_path = path.clone();
        background(
            move || work(work_path),
            move |gui, result| {
                gui.busy_end();
                match result {
                    Ok(value) => done(gui, path, value),
                    Err(e) => gui.show_error(&e.0),
                }
            },
        );
    }

    fn launch(&self, terminal: bool) {
        let Some(path) = self.current_path() else {
            return;
        };
        let result = if terminal {
            let configured = self.state.borrow().settings.terminal.clone();
            launch::launch_in_terminal(configured.as_deref(), &path)
        } else {
            launch::spawn_detached(&path.to_string_lossy(), &[]).map_err(|_| {
                barryapplauncher::core::error::Error::new("Failed to launch appimage.")
            })
        };
        if let Err(e) = result {
            self.show_error(&e.0);
        }
    }

    fn register(self: &Rc<Self>) {
        let settings = self.state.borrow().settings.clone();
        self.with_current_busy(
            move |path| integration::register(&path, &settings),
            |gui, _, registration| {
                gui.show_errors(&registration.warnings);
                gui.open_app(registration.appimage_path);
                gui.load_list(None);
            },
        );
    }

    fn unregister(self: &Rc<Self>, delete: bool) {
        self.with_current_busy(
            move |path| integration::unregister(&path, delete),
            move |gui, path, ()| {
                gui.load_list(None);
                if delete {
                    gui.state.borrow_mut().current = None;
                    gui.state(|s| s.set_page(Page::AppList));
                } else {
                    gui.open_app(path);
                }
            },
        );
    }

    fn unlock(self: &Rc<Self>) {
        self.with_current_busy(
            |path| make_executable(&path),
            |gui, path, ()| gui.open_app(path),
        );
    }

    fn refresh_desktop_file(self: &Rc<Self>) {
        self.with_current_busy(
            |path| integration::refresh_desktop_file(&path, "", ""),
            |gui, path, ()| {
                gui.open_app(path);
                gui.load_list(None);
            },
        );
    }

    fn open_folder(&self, path: &str) {
        if let Err(e) = launch::open_containing_folder(Path::new(path)) {
            self.show_error(&e.0);
        }
    }

    fn edit_desktop_file(&self) {
        let st = self.state.borrow();
        let Some(desktop) = st
            .current
            .as_ref()
            .and_then(|c| c.meta.desktop_file_path.clone())
        else {
            return;
        };
        let editor = st.settings.text_editor.clone();
        drop(st);
        if let Err(e) = launch::launch_in_text_editor(editor.as_deref(), &desktop) {
            self.show_error(&e.0);
        }
    }

    // ----------------- AppInfo: updates -----------------

    /// `checkForUpdate`, using the update settings as currently edited.
    fn check_for_update(self: &Rc<Self>) {
        let st = self.state.borrow();
        let Some(app) = st.current.as_ref() else {
            return;
        };
        let path = app.meta.path.clone();
        let updater = app.meta.updater.clone();
        let (version, date) = (
            app.meta.update_current_version.clone(),
            app.meta.update_current_date.clone(),
        );
        let headers = st.settings.update_headers.clone();
        drop(st);
        if updater.kind.is_empty() {
            return;
        }
        self.busy_begin();
        background(
            move || fetch_releases(&updater, &version, &date, &headers),
            move |gui, fetched| {
                gui.busy_end();
                gui.show_errors(&fetched.errors);
                if let Some(app) = gui
                    .state
                    .borrow_mut()
                    .current
                    .as_mut()
                    .filter(|c| c.meta.path == path)
                {
                    app.releases = fetched.releases;
                }
                gui.push_app(false);
            },
        );
    }

    /// "Update": installs the first new release.
    fn update_latest(self: &Rc<Self>) {
        let index = self
            .state
            .borrow()
            .current
            .as_ref()
            .and_then(|c| c.releases.iter().position(|r| r.is_new));
        if let Some(index) = index {
            self.update_to(index);
        }
    }

    /// `updateAppImage` with one of the fetched releases.
    fn update_to(self: &Rc<Self>, index: usize) {
        let mut st = self.state.borrow_mut();
        if st.updating {
            return;
        }
        let keep_backup = st.settings.keep_backup;
        let Some(app) = st.current.as_mut() else {
            return;
        };
        let Some(release) = app.releases.get(index).cloned() else {
            return;
        };
        app.progress = None;
        let path = app.meta.path.clone();
        drop(st);
        self.set_updating(true);
        self.push_app(false);

        let progress_path = path.clone();
        background(
            move || {
                update_appimage(
                    &path,
                    &release.download,
                    &release.version,
                    &release.date,
                    keep_backup,
                    &mut throttled(move |state| {
                        let path = progress_path.clone();
                        post(move |gui| {
                            {
                                let mut st = gui.state.borrow_mut();
                                let current = st.current.as_mut().filter(|c| c.meta.path == path);
                                let Some(app) = current else {
                                    return;
                                };
                                app.progress = Some(state);
                            }
                            gui.push_app_progress();
                        });
                    }),
                )
                .map(|()| path)
            },
            |gui, result| {
                match result {
                    Ok(path) => {
                        gui.open_app(path);
                        gui.load_list(None);
                    }
                    Err(e) => gui.show_error(&e.0),
                }
                gui.set_updating(false);
            },
        );
    }

    // ----------------- AppInfo: editing update settings -----------------

    /// Applies an edit to the current update settings; marks them unsaved if it changed them.
    fn edit_updater(&self, reload_fields: bool, edit: impl FnOnce(&mut AppImageMetadata)) {
        {
            let mut st = self.state.borrow_mut();
            let Some(app) = st.current.as_mut() else {
                return;
            };
            let before = app.meta.updater.clone();
            edit(&mut app.meta);
            if app.meta.updater != before {
                app.dirty = true;
            }
        }
        self.push_app(reload_fields);
    }

    fn set_update_field(&self, key: &str, value: String) {
        self.edit_updater(false, |meta| {
            let u = &mut meta.updater;
            match key {
                "url" => u.url = value,
                "download-field" => u.download_field = value,
                "download-pattern" => u.download_pattern = value,
                "version-field" => u.version_field = value,
                "version-pattern" => u.version_pattern = value,
                "date-field" => u.date_field = value,
                _ => {}
            }
        });
    }

    fn set_update_type(&self, kind: String) {
        self.edit_updater(false, |meta| meta.updater.kind = kind);
    }

    fn add_filter(&self) {
        self.edit_updater(true, |meta| {
            meta.updater.filters.push(UpdaterFilter::default())
        });
    }

    fn remove_filter(&self, index: usize) {
        self.edit_updater(true, |meta| {
            if index < meta.updater.filters.len() {
                meta.updater.filters.remove(index);
            }
        });
    }

    fn set_filter(&self, index: usize, field: String, pattern: String) {
        // The rows keep their own text, so the filter model isn't rebuilt.
        self.edit_updater(false, |meta| {
            if let Some(f) = meta.updater.filters.get_mut(index) {
                f.field = field;
                f.pattern = pattern;
            }
        });
    }

    /// `saveUpdateSettings`; then carries on with the pending navigation, if one is waiting.
    fn save_update_settings(self: &Rc<Self>) {
        let st = self.state.borrow();
        let Some(app) = st.current.as_ref() else {
            return;
        };
        let Some(desktop) = app.meta.desktop_file_path.clone() else {
            return;
        };
        let settings = app.meta.updater.clone();
        let path = app.meta.path.clone();
        drop(st);
        self.busy_begin();
        background(
            move || integration::save_updater_settings(&desktop, &settings).map(|()| settings),
            move |gui, result| {
                gui.busy_end();
                match result {
                    Ok(saved) => {
                        if let Some(app) = gui
                            .state
                            .borrow_mut()
                            .current
                            .as_mut()
                            .filter(|c| c.meta.path == path)
                            && app.meta.updater == saved
                        {
                            app.dirty = false;
                        }
                        gui.push_app(false);
                        if gui.state(|s| s.get_unsaved_saving()).unwrap_or(false) {
                            gui.close_unsaved_dialog();
                            gui.perform_pending();
                        }
                    }
                    Err(e) => {
                        gui.state(|s| s.set_unsaved_saving(false));
                        gui.show_error(&e.0);
                    }
                }
            },
        );
    }

    // ----------------- AppInfo: presets -----------------

    fn open_preset(&self, index: usize) {
        let mut st = self.state.borrow_mut();
        let Some(preset) = st.presets.get(index).cloned() else {
            return;
        };
        let names = preset_placeholders(&preset.settings.url);
        let values = vec![String::new(); names.len()];
        st.preset_dialog = Some(PresetDialog {
            preset,
            names,
            values,
        });
        drop(st);
        self.push_preset();
    }

    fn push_preset(&self) {
        let st = self.state.borrow();
        let Some(dialog) = st.preset_dialog.as_ref() else {
            return;
        };
        let template = dialog.preset.settings.url.clone();
        let names: Vec<SharedString> = dialog.names.iter().map(|n| n.as_str().into()).collect();
        let (preview, valid) = (dialog.url(), dialog.valid());
        drop(st);
        self.state(|s| {
            s.set_preset_template(template.into());
            if s.get_preset_placeholders().row_count() != names.len() || !s.get_preset_open() {
                s.set_preset_placeholders(ModelRc::new(VecModel::from(names)));
            }
            s.set_preset_preview(preview.into());
            s.set_preset_valid(valid);
            s.set_preset_open(true);
        });
    }

    fn preset_value_edited(&self, index: usize, value: String) {
        if let Some(dialog) = self.state.borrow_mut().preset_dialog.as_mut()
            && let Some(v) = dialog.values.get_mut(index)
        {
            *v = value;
        }
        self.push_preset();
    }

    fn close_preset(&self) {
        self.state.borrow_mut().preset_dialog = None;
        self.state(|s| s.set_preset_open(false));
    }

    /// `UpdatePresetManager::applyPreset`: the preset's settings with the filled-in URL. The
    /// stored current version and date are cleared, so every release counts as new.
    fn apply_preset(&self) {
        let Some(dialog) = self.state.borrow_mut().preset_dialog.take() else {
            return;
        };
        if dialog.valid() {
            let url = dialog.url();
            self.edit_updater(true, |meta| {
                meta.updater = dialog.preset.settings.clone();
                meta.updater.url = url;
                meta.update_current_version.clear();
                meta.update_current_date.clear();
            });
        }
        self.close_preset();
    }

    // ----------------- Navigation with unsaved changes -----------------

    fn has_unsaved_changes(&self) -> bool {
        let on_info = self
            .ui
            .upgrade()
            .is_some_and(|ui| ui.global::<AppState>().get_page() == Page::AppInfo);
        on_info
            && self
                .state
                .borrow()
                .current
                .as_ref()
                .is_some_and(|c| c.dirty)
    }

    /// Goes to `target`, first asking about unsaved update settings.
    fn request(self: &Rc<Self>, target: Pending) {
        if self.has_unsaved_changes() {
            self.state.borrow_mut().pending = Some(target);
            self.state(|s| s.set_unsaved_open(true));
        } else {
            self.go(target);
        }
    }

    fn go(self: &Rc<Self>, target: Pending) {
        match target {
            Pending::Back => self.back_to_list(),
            Pending::Open(path) => self.open_app(path),
            Pending::Quit => {
                let _ = slint::quit_event_loop();
            }
        }
    }

    fn perform_pending(self: &Rc<Self>) {
        // The borrow must end first: an `if let` keeps it for its whole body.
        let target = self.state.borrow_mut().pending.take();
        if let Some(target) = target {
            // Discarded changes must not ask again (e.g. quitting).
            if let Some(app) = self.state.borrow_mut().current.as_mut() {
                app.dirty = false;
            }
            self.go(target);
        }
    }

    fn close_unsaved_dialog(&self) {
        self.state(|s| {
            s.set_unsaved_open(false);
            s.set_unsaved_saving(false);
        });
    }

    fn unsaved_choice(self: &Rc<Self>, choice: &str) {
        match choice {
            "save" => {
                self.state(|s| s.set_unsaved_saving(true));
                self.save_update_settings();
            }
            "discard" => {
                self.close_unsaved_dialog();
                self.perform_pending();
            }
            _ => {
                self.state.borrow_mut().pending = None;
                self.close_unsaved_dialog();
            }
        }
    }

    fn back_to_list(self: &Rc<Self>) {
        self.state(|s| s.set_page(Page::AppList));
        // The Qt list page reloaded on creation when it was empty.
        let st = self.state.borrow();
        let reload = st.apps.is_empty() && !st.loading_list;
        drop(st);
        if reload {
            self.load_list(None);
        }
    }

    fn open_file_dialog(&self) {
        std::thread::spawn(|| {
            let mut dialog = rfd::FileDialog::new()
                .set_title("Open AppImage")
                .add_filter("AppImage Files", &["AppImage", "appimage"])
                .add_filter("All Files", &["*"]);
            if let Some(home) = std::env::var_os("HOME") {
                dialog = dialog.set_directory(home);
            }
            if let Some(path) = dialog.pick_file() {
                post(move |gui| gui.request(Pending::Open(path)));
            }
        });
    }
}

/// Starts the GUI, opening `file` (an AppImage path from the command line) if given.
pub fn run(file: Option<String>) -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    // Matches the .desktop file name so Wayland compositors show our icon.
    slint::set_xdg_app_id("barryapplauncher")?;

    let rows = Rc::new(VecModel::default());
    let filters = Rc::new(VecModel::default());
    let headers = Rc::new(VecModel::default());
    let settings = Settings::load();
    let presets = default_presets();
    let s = ui.global::<AppState>();
    s.set_apps(ModelRc::from(rows.clone()));
    s.set_filters(ModelRc::from(filters.clone()));
    s.set_pref_headers(ModelRc::from(headers.clone()));
    let preset_names: Vec<SharedString> = presets.iter().map(|p| p.name.as_str().into()).collect();
    s.set_presets(ModelRc::new(VecModel::from(preset_names)));
    s.set_compact(settings.app_list_compact_view);
    s.set_theme(settings.theme.as_index());
    s.set_app_version(SharedString::from(env!("CARGO_PKG_VERSION")));

    let gui = Rc::new(Gui {
        ui: ui.as_weak(),
        state: RefCell::new(State {
            settings,
            presets,
            ..Default::default()
        }),
        rows,
        filters,
        headers,
    });
    GUI.with(|g| *g.borrow_mut() = Some(gui.clone()));

    s.on_reload_list(|| post(|g| g.load_list(None)));
    s.on_check_all_updates(|| post(|g| g.check_all_updates()));
    s.on_update_all(|| post(|g| g.update_all()));
    s.on_toggle_compact(|| post(|g| g.toggle_compact()));
    s.on_open_app(|path| {
        let path = PathBuf::from(path.as_str());
        post(move |g| g.open_app(path));
    });
    s.on_select_release(|path, index| {
        let path = path.to_string();
        post(move |g| g.select_release(&path, index.max(0) as usize));
    });
    s.on_open_file_dialog(|| post(|g| g.open_file_dialog()));
    s.on_back_to_list(|| post(|g| g.request(Pending::Back)));
    s.on_quit(|| post(|g| g.request(Pending::Quit)));

    s.on_launch(|terminal| post(move |g| g.launch(terminal)));
    s.on_check_for_update(|| post(|g| g.check_for_update()));
    s.on_update_latest(|| post(|g| g.update_latest()));
    s.on_update_to(|i| post(move |g| g.update_to(i.max(0) as usize)));
    s.on_register(|| post(|g| g.register()));
    s.on_unregister(|delete| post(move |g| g.unregister(delete)));
    s.on_unlock(|| post(|g| g.unlock()));
    s.on_open_folder(|path| {
        let path = path.to_string();
        post(move |g| g.open_folder(&path));
    });
    s.on_edit_desktop_file(|| post(|g| g.edit_desktop_file()));
    s.on_refresh_desktop_file(|| post(|g| g.refresh_desktop_file()));
    // Edits are applied right away (not posted), so they're in order with what's typed.
    let g = gui.clone();
    s.on_set_update_type(move |kind| g.set_update_type(kind.into()));
    let g = gui.clone();
    s.on_set_update_field(move |key, value| g.set_update_field(&key, value.into()));
    let g = gui.clone();
    s.on_set_filter(move |i, field, pattern| {
        g.set_filter(i.max(0) as usize, field.into(), pattern.into())
    });
    s.on_add_filter(|| post(|g| g.add_filter()));
    s.on_remove_filter(|i| post(move |g| g.remove_filter(i.max(0) as usize)));
    s.on_save_update_settings(|| post(|g| g.save_update_settings()));
    s.on_unsaved_choice(|choice| {
        let choice = choice.to_string();
        post(move |g| g.unsaved_choice(&choice));
    });
    s.on_open_preset(|i| post(move |g| g.open_preset(i.max(0) as usize)));
    let g = gui.clone();
    s.on_preset_value_edited(move |i, value| {
        g.preset_value_edited(i.max(0) as usize, value.into())
    });
    s.on_apply_preset(|| post(|g| g.apply_preset()));
    s.on_close_preset(|| post(|g| g.close_preset()));

    s.on_set_theme(|i| post(move |g| g.set_theme(i)));
    s.on_open_preferences(|| post(|g| g.open_preferences()));
    s.on_close_preferences(|| post(|g| g.close_preferences()));
    s.on_choose_location(|| post(|g| g.choose_location()));
    s.on_set_file_operation(|i| post(move |g| g.set_file_operation(i)));
    s.on_save_terminal(|v| {
        let v = v.to_string();
        post(move |g| g.save_terminal(v));
    });
    s.on_save_text_editor(|v| {
        let v = v.to_string();
        post(move |g| g.save_text_editor(v));
    });
    s.on_set_keep_backup(|v| post(move |g| g.set_keep_backup(v)));
    s.on_set_concurrency(|v| post(move |g| g.set_concurrency(v)));
    s.on_add_header(|| post(|g| g.add_header()));
    s.on_remove_header(|i| post(move |g| g.remove_header(i.max(0) as usize)));
    let g = gui.clone();
    s.on_edit_header(move |i, website, header, value| {
        g.edit_header(
            i.max(0) as usize,
            website.into(),
            header.into(),
            value.into(),
        )
    });
    s.on_save_headers(|| post(|g| g.save_headers()));
    s.on_register_self(|| post(|g| g.register_self()));

    // Closing the window asks about unsaved update settings, like File > Quit.
    let g = gui.clone();
    ui.window().on_close_requested(move || {
        if g.has_unsaved_changes() {
            post(|g| g.request(Pending::Quit));
            slint::CloseRequestResponse::KeepWindowShown
        } else {
            slint::CloseRequestResponse::HideWindow
        }
    });

    // Drag and drop: open the first dropped AppImage.
    ui.window().on_winit_window_event(|_, event| {
        if let winit::event::WindowEvent::ScaleFactorChanged { .. } = event {
            post(|g| g.scale_changed());
        }
        if let winit::event::WindowEvent::DroppedFile(path) = event
            && path.to_string_lossy().to_lowercase().ends_with(".appimage")
        {
            let path = path.clone();
            post(move |g| g.request(Pending::Open(path)));
        }
        EventResult::Propagate
    });

    gui.load_list(None);
    if let Some(file) = file {
        gui.open_app(PathBuf::from(file));
    }

    let result = ui.run();
    GUI.with(|g| g.borrow_mut().take());
    result
}
