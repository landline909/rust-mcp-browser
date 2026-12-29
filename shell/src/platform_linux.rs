//! Linux-only stubs for Windows-native shell features.
//!
//! The minimal Linux shell keeps the cross-platform CEF Views chrome, the control server
//! (`/control/*`) and the CDP/MCP bridge from `main.rs`; the Win32 overlay windows are
//! replaced by no-ops here so the crate builds and the browser window can start on X11.

/// No-op stand-in for the Win32 click-through caption bubble (`bubble.rs`, `#![cfg(windows)]`).
pub mod bubble {
    pub fn init(_parent: isize) {}
    pub fn measure(_label: &str) -> (i32, i32) {
        (0, 0)
    }
    pub fn show(_x: i32, _y: i32, _label: &str) {}
    pub fn hide() {}
    pub fn show_hint(_x: i32, _y: i32, _label: &str) {}
    pub fn hide_hint() {}
    pub fn measure_px(_label: &str) -> (i32, i32) {
        (0, 0)
    }
    pub fn show_action(_x: i32, _y: i32, _label: &str, _bounds: Option<(i32, i32, i32, i32)>) {}
    pub fn hide_action() {}
}
