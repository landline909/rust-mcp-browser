#![cfg_attr(not(windows), allow(dead_code))]
//! 0.7.44: Space-window close semantics — a user close (`×` / Alt+F4 / WM_CLOSE) must never
//! destroy a Space by accident.
//!
//! * Agent task window (`origin = agent`): a user close **hides** the window and brings the
//!   main window back to the 「我的空间」 overview. The Space, its tabs, the page state and the
//!   AI task state are kept as they are; clicking the card shows the same window again.
//!   Programmatic destruction (`close_space_now` / `op=close` / `browser_task end` / quitting)
//!   still destroys the window: `close_space_now` pops the Space out of `AGENT_WINDOWS` before
//!   calling `Window::close()`, so the hook sees `space_alive == false` and lets the close
//!   through unchanged.
//! * Main window: while it is showing a Space (not the overview), a close goes back to the
//!   overview instead of quitting; only closing from the overview quits the browser.
//!
//! The Win32 part subclasses the top-level HWNDs (`WM_CLOSE` / `SC_CLOSE` before CEF's
//! `on_window_closing`, which cannot cancel). The decisions are pure functions, unit-tested on
//! every platform.

/// What the main window's close button (or Alt+F4 / WM_CLOSE) should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainCloseAction {
    /// Main window shows a Space: leave the close alone, bring up the overview instead.
    BackToOverview,
    /// Main window already shows 「我的空间」: this is the real "quit the browser".
    Quit,
}

/// Pure decision for the main window close (0.7.44).
pub fn main_close_action(overview_open: bool) -> MainCloseAction {
    if overview_open {
        MainCloseAction::Quit
    } else {
        MainCloseAction::BackToOverview
    }
}

/// What a close aimed at an Agent task window should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentCloseAction {
    /// User close: hide the window + show the overview, keep the Space/task/pages alive.
    HideAndOverview,
    /// Programmatic destruction (Space removal, task end, quitting): destroy the window.
    ReallyClose,
}

/// Pure decision for an Agent window close (0.7.44).
///
/// `space_alive`: the Space is still tracked in `AGENT_WINDOWS` (so this is a user close, not
/// `close_space_now` which removes the entry before closing the window).
/// `closing_for_destroy`: the app is quitting or an explicit destroy flag is set.
pub fn agent_window_close_decision(
    space_alive: bool,
    closing_for_destroy: bool,
) -> AgentCloseAction {
    if space_alive && !closing_for_destroy {
        AgentCloseAction::HideAndOverview
    } else {
        AgentCloseAction::ReallyClose
    }
}

#[cfg(windows)]
pub mod win {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, DefWindowProcW, GetWindowLongPtrW, IsWindow, SetWindowLongPtrW,
        GWLP_WNDPROC, WNDPROC,
    };

    pub const WM_CLOSE: u32 = 0x0010;
    pub const WM_QUERYENDSESSION: u32 = 0x0011;
    pub const WM_SYSCOMMAND: u32 = 0x0112;
    pub const WM_NCDESTROY: u32 = 0x0082;
    pub const SC_CLOSE: usize = 0xF060;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Kind {
        Main,
        Agent(u64),
    }

    struct Entry {
        hwnd: isize,
        prev: isize,
        kind: Kind,
    }

    /// HWND → previous WNDPROC + hook kind. Touched on the UI thread only (window creation /
    /// teardown and the WndProc itself); never held while calling out.
    static ENTRIES: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
    /// Set once the main window starts closing for real (CEF `on_window_closing`), so Agent
    /// windows being torn down with the app are not turned into "hide" again. Also set when
    /// Windows asks to end the session (shutdown/restart) — never block an OS shutdown.
    static QUITTING: AtomicBool = AtomicBool::new(false);
    /// Explicit "really close the main window" intent for programmatic closes (e.g. closing
    /// the last tab in the only Space), bypassing the "back to overview" rule.
    static FORCE_MAIN_CLOSE: AtomicBool = AtomicBool::new(false);

    /// Callbacks into `main.rs` (pure decision logic stays here; side effects are posted as
    /// CEF UI tasks by the caller).
    pub struct Callbacks {
        /// Is this Agent Space still tracked in `AGENT_WINDOWS`?
        pub agent_space_alive: fn(u64) -> bool,
        /// Is the main window currently showing the Space overview?
        pub main_overview_open: fn() -> bool,
        /// User closed an Agent task window (hide it + back to overview, posted task).
        pub on_agent_user_close: fn(u64),
        /// User closed the main window while a Space was shown (back to overview, posted task).
        pub on_main_back_to_overview: fn(),
    }

    static CALLBACKS: OnceLock<Callbacks> = OnceLock::new();

    /// Register the main.rs callbacks (idempotent).
    pub fn set_callbacks(cb: Callbacks) {
        let _ = CALLBACKS.set(cb);
    }

    type WndProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

    fn as_wndproc(ptr: isize) -> WNDPROC {
        if ptr == 0 {
            None
        } else {
            Some(unsafe { std::mem::transmute::<isize, WndProc>(ptr) })
        }
    }

    fn our_proc_isize() -> isize {
        hook_wnd_proc as WndProc as isize
    }

    fn prev_entry(hwnd: isize) -> Option<(isize, Kind)> {
        let guard = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .find(|e| e.hwnd == hwnd)
            .map(|e| (e.prev, e.kind))
    }

    fn install(hwnd: isize, kind: Kind) {
        if hwnd == 0 {
            return;
        }
        let h = hwnd as HWND;
        unsafe {
            let cur = GetWindowLongPtrW(h, GWLP_WNDPROC);
            if cur == our_proc_isize() {
                // Already hooked (e.g. re-created Agent window with the same HWND value):
                // just refresh the kind.
                let mut guard = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(e) = guard.iter_mut().find(|e| e.hwnd == hwnd) {
                    e.kind = kind;
                }
                return;
            }
            let prev = SetWindowLongPtrW(h, GWLP_WNDPROC, our_proc_isize());
            if prev != 0 {
                let mut guard = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
                guard.push(Entry { hwnd, prev, kind });
            }
        }
    }

    /// Subclass the main window (idempotent).
    pub fn hook_main(hwnd: isize) {
        install(hwnd, Kind::Main);
    }

    /// Subclass an Agent task window for `space_id` (idempotent).
    pub fn hook_agent(hwnd: isize, space_id: u64) {
        install(hwnd, Kind::Agent(space_id));
    }

    /// Detach our WNDPROC if the window still exists (called when the window is going away).
    pub fn unhook(hwnd: isize) {
        let entry = {
            let mut guard = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .iter()
                .position(|e| e.hwnd == hwnd)
                .map(|i| guard.remove(i))
        };
        if let Some(e) = entry {
            unsafe {
                let h = hwnd as HWND;
                if IsWindow(h) != 0 {
                    let cur = GetWindowLongPtrW(h, GWLP_WNDPROC);
                    if cur == our_proc_isize() {
                        SetWindowLongPtrW(h, GWLP_WNDPROC, e.prev);
                    }
                }
            }
        }
    }

    /// The app is really quitting: let every remaining WM_CLOSE through.
    pub fn set_quitting() {
        QUITTING.store(true, Ordering::Relaxed);
    }

    /// A programmatic main-window close that must quit even when not on the overview
    /// (e.g. the user closed the last tab of the only Space).
    pub fn allow_main_close() {
        FORCE_MAIN_CLOSE.store(true, Ordering::Relaxed);
    }

    unsafe extern "system" fn hook_wnd_proc(
        hwnd: HWND,
        umsg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let key = hwnd as isize;
        let Some((prev, kind)) = prev_entry(key) else {
            // Not ours any more: let Windows handle it.
            return DefWindowProcW(hwnd, umsg, wparam, lparam);
        };
        if umsg == WM_QUERYENDSESSION {
            // OS shutdown / restart: never intercept anything after this.
            QUITTING.store(true, Ordering::Relaxed);
        }
        if umsg == WM_NCDESTROY {
            unhook(key);
            return match as_wndproc(prev) {
                Some(proc_ptr) => CallWindowProcW(Some(proc_ptr), hwnd, umsg, wparam, lparam),
                None => DefWindowProcW(hwnd, umsg, wparam, lparam),
            };
        }
        let is_close = umsg == WM_CLOSE
            || (umsg == WM_SYSCOMMAND && (wparam & 0xFFF0) == SC_CLOSE);
        if is_close {
            if let Some(cb) = CALLBACKS.get() {
                match kind {
                    Kind::Agent(space_id) => {
                        let alive = (cb.agent_space_alive)(space_id);
                        if agent_window_close_decision(alive, QUITTING.load(Ordering::Relaxed))
                            == AgentCloseAction::HideAndOverview
                        {
                            (cb.on_agent_user_close)(space_id);
                            return 0;
                        }
                    }
                    Kind::Main => {
                        let overview = (cb.main_overview_open)();
                        if !FORCE_MAIN_CLOSE.load(Ordering::Relaxed)
                            && !QUITTING.load(Ordering::Relaxed)
                            && main_close_action(overview) == MainCloseAction::BackToOverview
                        {
                            (cb.on_main_back_to_overview)();
                            return 0;
                        }
                    }
                }
            }
        }
        match as_wndproc(prev) {
            Some(proc_ptr) => CallWindowProcW(Some(proc_ptr), hwnd, umsg, wparam, lparam),
            None => DefWindowProcW(hwnd, umsg, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_close_action_matrix() {
        // 0.7.44: a Space view's × goes back to the overview; only the overview's × quits.
        assert_eq!(main_close_action(false), MainCloseAction::BackToOverview);
        assert_eq!(main_close_action(true), MainCloseAction::Quit);
    }

    #[test]
    fn agent_window_close_decision_matrix() {
        // User close while the Space is alive -> hide the window, back to the overview.
        assert_eq!(
            agent_window_close_decision(true, false),
            AgentCloseAction::HideAndOverview
        );
        // Space already removed by close_space_now -> really destroy the window.
        assert_eq!(
            agent_window_close_decision(false, false),
            AgentCloseAction::ReallyClose
        );
        // App quitting / explicit destroy flag -> really destroy even if still tracked.
        assert_eq!(
            agent_window_close_decision(true, true),
            AgentCloseAction::ReallyClose
        );
        assert_eq!(
            agent_window_close_decision(false, true),
            AgentCloseAction::ReallyClose
        );
    }
}
