//! Linux-only shims for Windows-native shell features.
//!
//! The minimal Linux shell keeps the cross-platform CEF Views chrome, the control server
//! (`/control/*`) and the CDP/MCP bridge from `main.rs`; Win32 overlays are either replaced by
//! native X11 implementations (`bubble_linux.rs`) or stay no-ops here.

/// Caption bubble: the Win32 GDI module (`bubble.rs`, `#![cfg(windows)]`) is replaced by the
/// X11 + Cairo overlay in `bubble_linux.rs` (same public API).
pub mod bubble {
    #[allow(unused_imports)]
    pub use crate::bubble_linux::{
        hide, hide_action, hide_hint, init, measure, measure_px, show, show_action, show_hint,
    };
}
