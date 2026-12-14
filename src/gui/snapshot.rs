//! Offscreen screenshots of the GUI, for checking layouts without opening a window.
//!
//!     BAL_SNAPSHOT_DIR=/some/dir cargo test --bin barryapplauncher snapshots -- --ignored
//!
//! The README screenshots (dark theme, default window size), one test at a time since the
//! platform can only be set once per process:
//!
//!     BAL_SCREENSHOT_DIR=assets/images cargo test --bin barryapplauncher readme_screenshots -- --ignored
//!
//! Reads the registered AppImages (read-only) from `~/Applications` and the desktop menu.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, ModelRc, PhysicalSize, VecModel};

use barryapplauncher::core::integration::registered_list;
use barryapplauncher::core::settings::Settings;
use barryapplauncher::core::updater::Release;
use barryapplauncher::core::updater::install::UpdateState;

use super::*;

struct Offscreen(Rc<MinimalSoftwareWindow>);

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn save(window: &MinimalSoftwareWindow, path: &Path) {
    let size = window.size();
    let (w, h) = (size.width as usize, size.height as usize);
    // Let animations and layouts settle.
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        let mut buffer = vec![PremultipliedRgbaColor::default(); w * h];
        window.draw_if_needed(|renderer| {
            renderer.render(&mut buffer, w);
        });
        let mut img = image::RgbaImage::new(w as u32, h as u32);
        for (px, c) in img.pixels_mut().zip(&buffer) {
            *px = image::Rgba([c.red, c.green, c.blue, 255]);
        }
        img.save(path).unwrap();
    }
}

fn release(version: &str, is_new: bool, is_latest: bool) -> Release {
    Release {
        version: version.into(),
        is_new,
        is_latest,
        ..Default::default()
    }
}

/// The offscreen window and a `Gui` holding the AppImages registered in `~/Applications`.
fn setup(width: u32, height: u32) -> (Rc<MinimalSoftwareWindow>, AppWindow, Rc<Gui>) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
    window.set_size(PhysicalSize::new(width, height));

    let ui = AppWindow::new().unwrap();
    let rows = Rc::new(VecModel::default());
    let s = ui.global::<AppState>();
    s.set_apps(ModelRc::from(rows.clone()));
    s.set_app_version("1.0.0-beta.1".into());
    let settings = Settings {
        app_image_location: std::env::home_dir().unwrap().join("Applications"),
        ..Default::default()
    };
    let apps: Vec<ListedApp> = registered_list(&settings.app_image_location)
        .into_iter()
        .map(|meta| {
            let mut images = icons::load_sizes(&meta.icon_path, &[48, 32])
                .unwrap_or_default()
                .into_iter()
                .map(icons::to_image);
            let icon = Some(CachedIcon {
                modified: None,
                sizes: (48, 32),
                normal: images.next().flatten(),
                compact: images.next().flatten(),
            });
            ListedApp {
                meta,
                icon,
                releases: Vec::new(),
                selected: None,
                progress: None,
            }
        })
        .collect();
    let gui = Rc::new(Gui {
        ui: ui.as_weak(),
        state: RefCell::new(State {
            settings,
            apps,
            presets: default_presets(),
            ..Default::default()
        }),
        rows,
        filters: Rc::new(VecModel::default()),
        headers: Rc::new(VecModel::default()),
    });
    s.set_pref_headers(ModelRc::from(gui.headers.clone()));
    s.set_filters(ModelRc::from(gui.filters.clone()));
    gui.rebuild_rows();
    (window, ui, gui)
}

#[test]
#[ignore]
fn snapshots() {
    let Some(dir) = std::env::var_os("BAL_SNAPSHOT_DIR") else {
        panic!("set BAL_SNAPSHOT_DIR");
    };
    let dir = Path::new(&dir);
    let (window, ui, gui) = setup(540, 680);
    let s = ui.global::<AppState>();
    ui.show().unwrap();
    save(&window, &dir.join("01-list.png"));

    s.set_compact(true);
    save(&window, &dir.join("02-list-compact.png"));
    s.set_compact(false);

    // Pretend an update check found releases for the first three apps.
    {
        let mut st = gui.state.borrow_mut();
        for (i, app) in st.apps.iter_mut().take(3).enumerate() {
            app.releases = vec![
                release("v9.9.9", true, true),
                release("v9.9.8", true, false),
            ];
            app.selected = (i != 2).then_some(0);
        }
    }
    gui.rebuild_rows();
    save(&window, &dir.join("03-updates-available.png"));
    s.set_theme(2);
    save(&window, &dir.join("03d-updates-available-dark.png"));
    s.set_theme(0);

    {
        let mut st = gui.state.borrow_mut();
        let mb = 1024 * 1024;
        st.apps[0].progress = Some(UpdateState::Downloading {
            received: 14 * mb,
            total: Some(23 * mb),
        });
        st.apps[1].progress = Some(UpdateState::Extracting);
    }
    gui.rebuild_rows();
    s.set_updating(true);
    save(&window, &dir.join("04-updating.png"));
    s.set_updating(false);

    gui.show_error("API Error (403): Request failed with status 403: API rate limit exceeded");
    gui.show_error("Failed to open file: /home/user/Applications/gone.appimage");
    save(&window, &dir.join("05-error.png"));
    s.set_message_text("".into());

    s.set_loading_list(true);
    save(&window, &dir.join("06-loading.png"));
    s.set_loading_list(false);

    gui.state.borrow_mut().apps.clear();
    gui.rebuild_rows();
    save(&window, &dir.join("07-empty.png"));

    // ----- Preferences (made-up headers; nothing is saved) -----
    {
        let mut st = gui.state.borrow_mut();
        st.detected_terminal = Some("/usr/bin/konsole".into());
        st.detected_editor = Some("kate -b".into());
        st.draft_headers = vec![
            UpdateHeader {
                website: "api.github.com".into(),
                header: "Authorization".into(),
                value: "token secret".into(),
            },
            UpdateHeader::default(),
        ];
    }
    gui.push_prefs(true);
    s.set_prefs_open(true);
    save(&window, &dir.join("09-preferences.png"));
    window.set_size(PhysicalSize::new(540, 1100));
    save(&window, &dir.join("09b-preferences-tall.png"));
    s.set_prefs_open(false);

    // ----- AppInfo -----
    s.set_loading_app(false);
    window.set_size(PhysicalSize::new(540, 1500));
    let home = std::env::home_dir().unwrap();
    let show = |path: &Path| {
        let mut mount = None;
        let meta = read_metadata_with(path, MetadataAction::Default, &mut mount).unwrap();
        let icon = icons::load(&meta.icon_path, 96).and_then(icons::to_image);
        gui.set_current(meta, icon);
    };

    // Integrated JSON app, edited (unsaved), with releases fetched.
    show(&home.join("Applications/xemu.appimage"));
    gui.set_update_field("version-pattern", "v(.*)".into());
    gui.add_filter();
    gui.set_filter(0, "prerelease".into(), "false".into());
    if let Some(app) = gui.state.borrow_mut().current.as_mut() {
        app.releases = vec![
            release("v0.8.141", true, true),
            release("v0.8.140", false, false),
        ];
    }
    gui.push_app(false);
    save(&window, &dir.join("10-info-json-dirty.png"));
    s.set_theme(2);
    save(&window, &dir.join("10d-info-dark.png"));
    s.set_page(Page::AppList);
    save(&window, &dir.join("01d-list-dark.png"));
    s.set_page(Page::AppInfo);
    s.set_theme(1);
    save(&window, &dir.join("10l-info-light.png"));
    s.set_theme(0);

    gui.set_update_type("static".into());
    save(&window, &dir.join("11-info-static.png"));

    gui.state.borrow_mut().pending = Some(Pending::Back);
    s.set_unsaved_open(true);
    window.set_size(PhysicalSize::new(540, 680));
    save(&window, &dir.join("12-unsaved-dialog.png"));
    s.set_unsaved_open(false);

    gui.open_preset(0);
    gui.preset_value_edited(0, "xemu-project".into());
    save(&window, &dir.join("13-preset-dialog.png"));
    gui.preset_value_edited(1, "xemu".into());
    gui.apply_preset();
    window.set_size(PhysicalSize::new(540, 1500));
    save(&window, &dir.join("14-preset-applied.png"));

    if let Some(path) = std::env::var_os("BAL_SNAPSHOT_NOT_INTEGRATED") {
        show(Path::new(&path));
        save(&window, &dir.join("15-info-not-integrated.png"));
    }
    if let Some(path) = std::env::var_os("BAL_SNAPSHOT_LOCKED") {
        show(Path::new(&path));
        save(&window, &dir.join("16-info-locked.png"));
    }
}

/// The README's screenshots (`assets/images/barryapplauncher-*.png`).
#[test]
#[ignore]
fn readme_screenshots() {
    let Some(dir) = std::env::var_os("BAL_SCREENSHOT_DIR") else {
        panic!("set BAL_SCREENSHOT_DIR");
    };
    let dir = Path::new(&dir);
    let shot = |name: &str| dir.join(format!("barryapplauncher-{name}.png"));
    let (window, ui, gui) = setup(540, 680);
    let s = ui.global::<AppState>();
    s.set_theme(2);
    ui.show().unwrap();
    s.set_compact(true);
    save(&window, &shot("main"));
    s.set_compact(false);

    let home = std::env::home_dir().unwrap();
    let show = |name: &str| {
        let path = home.join(format!("Applications/{name}.appimage"));
        let mut mount = None;
        let meta = read_metadata_with(&path, MetadataAction::Default, &mut mount).unwrap();
        let icon = icons::load(&meta.icon_path, 96).and_then(icons::to_image);
        gui.set_current(meta, icon);
    };
    let scroll = |y: f32| s.set_info_scroll(-y);

    show("barryfileman");
    save(&window, &shot("appinfo"));

    scroll(SCROLL_JSON);
    save(&window, &shot("appinfo-update-json"));

    // Static settings shown as configured (in memory only; nothing is saved).
    if let Some(app) = gui.state.borrow_mut().current.as_mut() {
        let u = &mut app.meta.updater;
        u.kind = "static".into();
        u.url = "https://lmstudio.ai/download/latest/linux/x64".into();
        u.version_field = "url".into();
        u.version_pattern = "LM-Studio-(.*)-x64.AppImage".into();
        u.date_field = "last-modified".into();
        u.filters.clear();
    }
    gui.push_app(true);
    scroll(SCROLL_STATIC);
    save(&window, &shot("appinfo-update-static"));

    // Preferences, with made-up header values (the value is masked anyway).
    s.set_page(Page::AppList);
    {
        let mut st = gui.state.borrow_mut();
        st.settings.terminal = Some("/usr/bin/konsole".into());
        st.settings.text_editor = Some("kate -b".into());
        st.draft_headers = vec![UpdateHeader {
            website: "api.github.com".into(),
            header: "Authorization".into(),
            value: "token example-token-value".into(),
        }];
    }
    gui.push_prefs(true);
    s.set_prefs_open(true);
    s.set_prefs_scroll(0.0);
    save(&window, &shot("preferences-general"));
    s.set_prefs_scroll(-SCROLL_PREFS);
    save(&window, &shot("preferences-updater"));
}

/// Scroll offsets (logical px) for the screenshots above.
const SCROLL_JSON: f32 = 650.0;
const SCROLL_STATIC: f32 = 520.0;
const SCROLL_PREFS: f32 = 400.0;
