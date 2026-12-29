//! Minimal hand-written Xlib bindings for the Linux shell (no extra crates).
//!
//! `libX11.so.6` (and optionally `libXext.so.6` for window shapes) is opened with `dlopen` at
//! first use, mirroring the RMFiles approach. Each thread gets its own `Display*` connection
//! (Xlib connections are not thread-safe), so the hover poller thread and the UI thread never
//! share a socket. All X errors are ignored: querying a window that CEF just destroyed must
//! never bring the browser down.

#![allow(non_snake_case)]
// The binding table exposes the full Xlib/overlay surface for parity with the Win32 modules;
// some entries are only used on specific call paths.
#![allow(dead_code)]

use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_long, c_uchar, c_uint, c_ulong, c_void, CString};
use std::ptr;
use std::sync::OnceLock;

pub type Display = c_void;
pub type Window = c_ulong;
pub type Atom = c_ulong;
pub type Drawable = c_ulong;
pub type Visual = c_void;

const RTLD_NOW: c_int = 2;
const XA_WINDOW: Atom = 33;
const BUTTON1_MASK: c_uint = 1 << 8;

const CW_BACK_PIXEL: c_ulong = 1 << 1;
const CW_OVERRIDE_REDIRECT: c_ulong = 1 << 9;

/// `XSetWindowAttributes` for the fields the overlay windows set. Layout is the LP64 Xlib one
/// (checked against the system `/usr/include/X11/Xlib.h` on x86_64 Linux).
#[repr(C)]
pub struct WindowAttrs {
    pub background_pixmap: c_ulong,
    pub background_pixel: c_ulong,
    pub border_pixmap: c_ulong,
    pub border_pixel: c_ulong,
    pub bit_gravity: c_int,
    pub win_gravity: c_int,
    pub backing_store: c_int,
    pub backing_planes: c_ulong,
    pub backing_pixel: c_ulong,
    pub save_under: c_int,
    pub event_mask: c_long,
    pub do_not_propagate_mask: c_long,
    pub override_redirect: c_int,
    pub colormap: c_ulong,
    pub cursor: c_ulong,
}

impl Default for WindowAttrs {
    fn default() -> Self {
        WindowAttrs {
            background_pixmap: 0,
            background_pixel: 0,
            border_pixmap: 0,
            border_pixel: 0,
            bit_gravity: 0,
            win_gravity: 0,
            backing_store: 0,
            backing_planes: 0,
            backing_pixel: 0,
            save_under: 0,
            event_mask: 0,
            do_not_propagate_mask: 0,
            override_redirect: 0,
            colormap: 0,
            cursor: 0,
        }
    }
}

extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

type FnOpenDisplay = unsafe extern "C" fn(*const c_char) -> *mut Display;
type FnDisplayOnly = unsafe extern "C" fn(*mut Display) -> c_ulong;
type FnIntOfDisplay = unsafe extern "C" fn(*mut Display) -> c_int;
type FnSizeOfDisplay = unsafe extern "C" fn(*mut Display, c_int) -> c_int;
type FnQueryPointer = unsafe extern "C" fn(
    *mut Display,
    Window,
    *mut Window,
    *mut Window,
    *mut c_int,
    *mut c_int,
    *mut c_int,
    *mut c_int,
    *mut c_uint,
) -> c_int;
type FnGetInputFocus = unsafe extern "C" fn(*mut Display, *mut Window, *mut c_int) -> c_int;
type FnQueryTree = unsafe extern "C" fn(
    *mut Display,
    Window,
    *mut Window,
    *mut Window,
    *mut *mut Window,
    *mut c_uint,
) -> c_int;
type FnFree = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnTranslateCoordinates = unsafe extern "C" fn(
    *mut Display,
    Window,
    Window,
    c_int,
    c_int,
    *mut c_int,
    *mut c_int,
    *mut Window,
) -> c_int;
type FnGetGeometry = unsafe extern "C" fn(
    *mut Display,
    Drawable,
    *mut Window,
    *mut c_int,
    *mut c_int,
    *mut c_uint,
    *mut c_uint,
    *mut c_uint,
    *mut c_uint,
) -> c_int;
type FnInternAtom = unsafe extern "C" fn(*mut Display, *const c_char, c_int) -> Atom;
type FnGetWindowProperty = unsafe extern "C" fn(
    *mut Display,
    Window,
    Atom,
    c_long,
    c_long,
    c_int,
    Atom,
    *mut Atom,
    *mut c_int,
    *mut c_ulong,
    *mut c_ulong,
    *mut *mut c_uchar,
) -> c_int;
type FnErrorHandler =
    unsafe extern "C" fn(Option<unsafe extern "C" fn(*mut Display, *mut c_void) -> c_int>) -> usize;
type FnSync = unsafe extern "C" fn(*mut Display, c_int) -> c_int;
type FnCreateWindow = unsafe extern "C" fn(
    *mut Display,
    Window,
    c_int,
    c_int,
    c_uint,
    c_uint,
    c_uint,
    c_int,
    c_uint,
    *mut Visual,
    c_ulong,
    *mut WindowAttrs,
) -> Window;
type FnMapRaised = unsafe extern "C" fn(*mut Display, Window);
type FnUnmap = unsafe extern "C" fn(*mut Display, Window);
type FnDestroyWindow = unsafe extern "C" fn(*mut Display, Window);
type FnMoveResize = unsafe extern "C" fn(*mut Display, Window, c_int, c_int, c_uint, c_uint);
type FnMove = unsafe extern "C" fn(*mut Display, Window, c_int, c_int);
type FnFlush = unsafe extern "C" fn(*mut Display) -> c_int;
type FnDefaultVisual = unsafe extern "C" fn(*mut Display, c_int) -> *mut Visual;

/// Function table of `libX11.so.6`. Public fields are used by the overlay (`bubble_linux`).
pub struct Xlib {
    pub open_display: FnOpenDisplay,
    pub default_root_window: FnDisplayOnly,
    pub default_screen: FnIntOfDisplay,
    pub display_width: FnSizeOfDisplay,
    pub display_height: FnSizeOfDisplay,
    pub default_visual: FnDefaultVisual,
    pub query_pointer: FnQueryPointer,
    pub get_input_focus: FnGetInputFocus,
    pub query_tree: FnQueryTree,
    pub free: FnFree,
    pub translate_coordinates: FnTranslateCoordinates,
    pub get_geometry: FnGetGeometry,
    pub intern_atom: FnInternAtom,
    pub get_window_property: FnGetWindowProperty,
    pub sync: FnSync,
    pub create_window: FnCreateWindow,
    pub map_raised: FnMapRaised,
    pub unmap_window: FnUnmap,
    pub destroy_window: FnDestroyWindow,
    pub move_resize_window: FnMoveResize,
    pub move_window: FnMove,
    pub flush: FnFlush,
}

/// Function table of `libXext.so.6` (window shapes; optional — overlays still show without it).
pub struct Xext {
    pub shape_combine_rectangles: unsafe extern "C" fn(
        *mut Display,
        Window,
        c_int,
        c_int,
        c_int,
        *mut XRectangle,
        c_int,
        c_int,
        c_int,
    ),
}

/// X11 `XRectangle` (16-bit fields, 8 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct XRectangle {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
}

unsafe fn sym<T>(handle: *mut c_void, name: &str) -> Option<T> {
    let c = CString::new(name).ok()?;
    let p = dlsym(handle, c.as_ptr());
    if p.is_null() {
        return None;
    }
    Some(std::mem::transmute_copy::<*mut c_void, T>(&p))
}

unsafe extern "C" fn ignore_x_error(_dpy: *mut Display, _ev: *mut c_void) -> c_int {
    0
}

static XLIB: OnceLock<Option<Xlib>> = OnceLock::new();
static XEXT: OnceLock<Option<Xext>> = OnceLock::new();

fn load_xlib() -> Option<Xlib> {
    unsafe {
        let h = dlopen(b"libX11.so.6\0".as_ptr() as *const c_char, RTLD_NOW);
        if h.is_null() {
            crate::dbg_ui!("[rmb-x11] dlopen libX11.so.6 failed");
            return None;
        }
        // Ignore protocol errors process-wide: a BadWindow on a just-destroyed CEF window must
        // not hit Xlib's default handler (which exits the process).
        if let Some(set_handler) = sym::<FnErrorHandler>(h, "XSetErrorHandler") {
            set_handler(Some(ignore_x_error));
        }
        let x = Xlib {
            open_display: sym(h, "XOpenDisplay")?,
            default_root_window: sym(h, "XDefaultRootWindow")?,
            default_screen: sym(h, "XDefaultScreen")?,
            display_width: sym(h, "XDisplayWidth")?,
            display_height: sym(h, "XDisplayHeight")?,
            default_visual: sym(h, "XDefaultVisual")?,
            query_pointer: sym(h, "XQueryPointer")?,
            get_input_focus: sym(h, "XGetInputFocus")?,
            query_tree: sym(h, "XQueryTree")?,
            free: sym(h, "XFree")?,
            translate_coordinates: sym(h, "XTranslateCoordinates")?,
            get_geometry: sym(h, "XGetGeometry")?,
            intern_atom: sym(h, "XInternAtom")?,
            get_window_property: sym(h, "XGetWindowProperty")?,
            sync: sym(h, "XSync")?,
            create_window: sym(h, "XCreateWindow")?,
            map_raised: sym(h, "XMapRaised")?,
            unmap_window: sym(h, "XUnmapWindow")?,
            destroy_window: sym(h, "XDestroyWindow")?,
            move_resize_window: sym(h, "XMoveResizeWindow")?,
            move_window: sym(h, "XMoveWindow")?,
            flush: sym(h, "XFlush")?,
            // Optional symbols are paired with a direct-output list below.
        };
        Some(x)
    }
}

pub fn lib() -> Option<&'static Xlib> {
    XLIB.get_or_init(load_xlib).as_ref()
}

pub fn xext() -> Option<&'static Xext> {
    XEXT
        .get_or_init(|| unsafe {
            let h = dlopen(b"libXext.so.6\0".as_ptr() as *const c_char, RTLD_NOW);
            if h.is_null() {
                return None;
            }
            Some(Xext {
                shape_combine_rectangles: sym(h, "XShapeCombineRectangles")?,
            })
        })
        .as_ref()
}

thread_local! {
    /// Per-thread Xlib connection (`Display*` as usize; never freed — threads are long-lived).
    static DPY: RefCell<Option<usize>> = const { RefCell::new(None) };
}

/// Run `f` with this thread's cached `Display*` (opened on first use; `None` when X is absent).
pub fn with_display<R>(f: impl FnOnce(*mut Display) -> R) -> Option<R> {
    let lib = lib()?;
    DPY.with(|cell| {
        let mut slot = cell.borrow_mut();
        let dpy = match *slot {
            Some(p) => p as *mut Display,
            None => {
                let p = unsafe { (lib.open_display)(ptr::null()) };
                if p.is_null() {
                    return None;
                }
                *slot = Some(p as usize);
                p
            }
        };
        Some(f(dpy))
    })
}

/// Raw root-window pointer position + left-button state in one round trip.
pub fn cursor_and_button() -> Option<(i32, i32, bool)> {
    let lib = lib()?;
    let dpy = with_display(|dpy| unsafe {
        let root = (lib.default_root_window)(dpy);
        let (mut root_ret, mut child_ret): (Window, Window) = (0, 0);
        let (mut rx, mut ry, mut wx, mut wy): (c_int, c_int, c_int, c_int) = (0, 0, 0, 0);
        let mut mask: c_uint = 0;
        if (lib.query_pointer)(
            dpy,
            root,
            &mut root_ret,
            &mut child_ret,
            &mut rx,
            &mut ry,
            &mut wx,
            &mut wy,
            &mut mask,
        ) == 0
        {
            return None;
        }
        Some((rx, ry, (mask & BUTTON1_MASK) != 0))
    })?;
    dpy
}

pub fn cursor_pos() -> Option<(i32, i32)> {
    cursor_and_button().map(|(x, y, _)| (x, y))
}

pub fn button_down() -> bool {
    cursor_and_button().map(|(_, _, b)| b).unwrap_or(false)
}

/// Absolute root position and outer size of an X11 window: `(x, y, width, height)`.
pub fn window_geometry(win: isize) -> Option<(i32, i32, i32, i32)> {
    if win <= 0 {
        return None;
    }
    let lib = lib()?;
    with_display(|dpy| unsafe {
        let root = (lib.default_root_window)(dpy);
        let mut dx: c_int = 0;
        let mut dy: c_int = 0;
        let mut child: Window = 0;
        if (lib.translate_coordinates)(
            dpy,
            win as Window,
            root,
            0,
            0,
            &mut dx,
            &mut dy,
            &mut child,
        ) == 0
        {
            return None;
        }
        let mut root_ret: Window = 0;
        let (mut gx, mut gy): (c_int, c_int) = (0, 0);
        let (mut w, mut h, mut bw, mut depth): (c_uint, c_uint, c_uint, c_uint) = (0, 0, 0, 0);
        if (lib.get_geometry)(
            dpy,
            win as Drawable,
            &mut root_ret,
            &mut gx,
            &mut gy,
            &mut w,
            &mut h,
            &mut bw,
            &mut depth,
        ) == 0
        {
            return None;
        }
        if w == 0 || h == 0 {
            return None;
        }
        Some((dx, dy, w as i32, h as i32))
    })?
}

/// Size of the default screen in pixels.
pub fn screen_size() -> Option<(i32, i32)> {
    let lib = lib()?;
    with_display(|dpy| unsafe {
        let screen = (lib.default_screen)(dpy);
        Some((
            (lib.display_width)(dpy, screen),
            (lib.display_height)(dpy, screen),
        ))
    })?
}

/// X11 window id of the active window, or 0 when the desktop has no focus owner at all
/// (bare Xvfb without a window manager: focus is `PointerRoot`/`None`). `_NET_ACTIVE_WINDOW`
/// is preferred; without an EWMH window manager the input focus is resolved to its top-level
/// ancestor instead.
pub fn foreground_window() -> isize {
    let Some(lib) = lib() else { return 0 };
    let fg = with_display(|dpy| unsafe {
        let root = (lib.default_root_window)(dpy);
        let atom = (lib.intern_atom)(dpy, b"_NET_ACTIVE_WINDOW\0".as_ptr() as *const c_char, 0);
        if atom != 0 {
            let mut actual_type: Atom = 0;
            let mut actual_format: c_int = 0;
            let mut nitems: c_ulong = 0;
            let mut bytes_after: c_ulong = 0;
            let mut prop: *mut c_uchar = ptr::null_mut();
            let r = (lib.get_window_property)(
                dpy,
                root,
                atom,
                0,
                1,
                0,
                XA_WINDOW,
                &mut actual_type,
                &mut actual_format,
                &mut nitems,
                &mut bytes_after,
                &mut prop,
            );
            if r == 0 && !prop.is_null() {
                let val = if actual_format == 32 && nitems >= 1 {
                    *(prop as *const c_ulong)
                } else {
                    0
                };
                (lib.free)(prop as *mut c_void);
                if val != 0 {
                    return val as isize;
                }
            }
        }
        let mut focus: Window = 0;
        let mut revert: c_int = 0;
        (lib.get_input_focus)(dpy, &mut focus, &mut revert);
        if focus <= 1 {
            // None (0) / PointerRoot (1): no managed focus owner.
            return 0;
        }
        let mut w = focus;
        for _ in 0..32 {
            let mut r: Window = 0;
            let mut parent: Window = 0;
            let mut children: *mut Window = ptr::null_mut();
            let mut n: c_uint = 0;
            if (lib.query_tree)(dpy, w, &mut r, &mut parent, &mut children, &mut n) == 0 {
                break;
            }
            if !children.is_null() {
                (lib.free)(children as *mut c_void);
            }
            if parent == 0 || parent == root {
                break;
            }
            w = parent;
        }
        w as isize
    });
    fg.unwrap_or(0)
}

/// Create an override-redirect top-level window (never managed, never focused) on `dpy`;
/// mapped nowhere until `map_raised`. `w`/`h` are pixels. Create, shape, map and paint must
/// all use the same `Display*` so the X server sees the requests in order on one socket.
pub fn create_overlay_window_on(
    dpy: *mut Display,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Option<Window> {
    let lib = lib()?;
    unsafe {
        let root = (lib.default_root_window)(dpy);
        let mut attrs = WindowAttrs {
            background_pixel: 0x20_21_24, // dark card: avoids a white flash before the first paint
            override_redirect: 1,
            ..Default::default()
        };
        let win = (lib.create_window)(
            dpy,
            root,
            x,
            y,
            w.max(1) as c_uint,
            h.max(1) as c_uint,
            0,
            0, // CopyFromParent depth
            1, // InputOutput
            ptr::null_mut(),
            CW_BACK_PIXEL | CW_OVERRIDE_REDIRECT,
            &mut attrs,
        );
        if win == 0 {
            return None;
        }
        Some(win)
    }
}

/// Default visual of the screen (needed by cairo's Xlib surface).
pub fn default_visual(dpy: *mut Display) -> *mut Visual {
    let Some(lib) = lib() else { return ptr::null_mut() };
    unsafe {
        let screen = (lib.default_screen)(dpy);
        (lib.default_visual)(dpy, screen)
    }
}

pub fn map_raised(dpy: *mut Display, win: Window) {
    if let Some(lib) = lib() {
        unsafe { (lib.map_raised)(dpy, win) }
    }
}

pub fn unmap_window(dpy: *mut Display, win: Window) {
    if let Some(lib) = lib() {
        unsafe { (lib.unmap_window)(dpy, win) }
    }
}

pub fn move_window(dpy: *mut Display, win: Window, x: i32, y: i32) {
    if let Some(lib) = lib() {
        unsafe { (lib.move_window)(dpy, win, x, y) }
    }
}

pub fn move_resize_window(dpy: *mut Display, win: Window, x: i32, y: i32, w: i32, h: i32) {
    if let Some(lib) = lib() {
        unsafe { (lib.move_resize_window)(dpy, win, x, y, w.max(1) as c_uint, h.max(1) as c_uint) }
    }
}

pub fn destroy_window(dpy: *mut Display, win: Window) {
    if let Some(lib) = lib() {
        unsafe { (lib.destroy_window)(dpy, win) }
    }
}

pub fn flush(dpy: *mut Display) {
    if let Some(lib) = lib() {
        unsafe {
            (lib.flush)(dpy);
        }
    }
}

pub fn sync(dpy: *mut Display) {
    if let Some(lib) = lib() {
        unsafe {
            (lib.sync)(dpy, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_attrs_layout_is_lp64_xlib() {
        // Matches `sizeof(XSetWindowAttributes)` / field offsets from the system Xlib.h.
        assert_eq!(std::mem::size_of::<WindowAttrs>(), 112);
        assert_eq!(std::mem::offset_of!(WindowAttrs, bit_gravity), 32);
        assert_eq!(std::mem::offset_of!(WindowAttrs, event_mask), 72);
        assert_eq!(std::mem::offset_of!(WindowAttrs, override_redirect), 88);
        assert_eq!(std::mem::offset_of!(WindowAttrs, cursor), 104);
    }
}
