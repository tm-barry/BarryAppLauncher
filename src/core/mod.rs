//! UI-free logic shared by the CLI and the GUI. Nothing in here may import Slint.

#![allow(dead_code)] // Callers arrive with the CLI (Phase 2) and GUI (Phase 3).

pub mod appimage;
pub mod archive;
pub mod dates;
pub mod desktop;
pub mod error;
pub mod integration;
pub mod jsonpath;
pub mod launch;
pub mod pattern;
pub mod settings;
pub mod updater;
pub mod version;
