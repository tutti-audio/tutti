//! A window of the app's, for a plugin's window to go inside: one of X11 on Linux, one of Windows.
//! [`AppWindow::new`] returns `None` where this cannot make one.

use tutti_session::tutti_plugin_client::raw_window_handle::{
    HandleError, HasWindowHandle, RawWindowHandle, WindowHandle,
};

/// A handle as a window of the app gives it, or none, as one that is not there yet.
pub(crate) struct Handle(pub(crate) Option<RawWindowHandle>);

impl HasWindowHandle for Handle {
    #[allow(unsafe_code, reason = "a handle is borrowed from its number")]
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let handle = self.0.ok_or(HandleError::Unavailable)?;
        // SAFETY: the number is that of a window that outlives `self`, or of none, which the
        // cases that give one do not open into.
        Ok(unsafe { WindowHandle::borrow_raw(handle) })
    }
}

#[cfg(target_os = "linux")]
pub(crate) use x11::AppWindow;

#[cfg(target_os = "linux")]
mod x11 {
    use std::num::NonZeroU32;

    use tutti_session::tutti_plugin_client::raw_window_handle::{RawWindowHandle, XcbWindowHandle};
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, MapState, WindowClass};
    use x11rb::rust_connection::RustConnection;

    use super::Handle;

    pub(crate) struct AppWindow {
        connection: RustConnection,
        window: u32,
    }

    impl AppWindow {
        pub(crate) fn new() -> Option<Self> {
            let (connection, screen) = x11rb::connect(None).ok()?;
            let root = connection.setup().roots[screen].root;
            let window = connection.generate_id().expect("an id");
            let made = connection.create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                root,
                50,
                60,
                800,
                600,
                0,
                WindowClass::INPUT_OUTPUT,
                x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new(),
            );
            made.expect("asked").check().expect("a window");
            let mapped = connection.map_window(window);
            mapped.expect("asked").check().expect("a mapped window");
            Some(Self { connection, window })
        }

        pub(crate) fn handle(&self) -> Handle {
            let window = NonZeroU32::new(self.window).expect("a window");
            Handle(Some(RawWindowHandle::Xcb(XcbWindowHandle::new(window))))
        }

        /// Reads what came for the window, which nothing here answers.
        pub(crate) fn pump(&self) {
            while self
                .connection
                .poll_for_event()
                .expect("the display")
                .is_some()
            {}
        }

        /// The size of the window that is shown inside this one, if one is.
        pub(crate) fn inside(&self) -> Option<(u32, u32)> {
            let tree = self.connection.query_tree(self.window).expect("asked");
            let children = tree.reply().expect("the window's tree").children;
            children.into_iter().find_map(|child| {
                let shown = self.connection.get_window_attributes(child).ok()?;
                if shown.reply().ok()?.map_state == MapState::UNMAPPED {
                    return None;
                }
                let geometry = self.connection.get_geometry(child).ok()?.reply().ok()?;
                Some((geometry.width.into(), geometry.height.into()))
            })
        }
    }
}

#[cfg(windows)]
pub(crate) use win32::AppWindow;

#[cfg(windows)]
#[allow(unsafe_code, reason = "the system's windows")]
mod win32 {
    use std::num::NonZeroIsize;
    use std::ptr;

    use tutti_session::tutti_plugin_client::raw_window_handle::{
        RawWindowHandle, Win32WindowHandle,
    };
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GW_CHILD, GetClientRect, GetWindow, MSG,
        PM_REMOVE, PeekMessageW, TranslateMessage, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
        WS_VISIBLE,
    };

    use super::Handle;

    /// A window of the system's `STATIC` class, on the thread that makes it.
    pub(crate) struct AppWindow {
        window: HWND,
    }

    impl AppWindow {
        pub(crate) fn new() -> Option<Self> {
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            // SAFETY: a context of the system's; a class the system has, with a NUL-terminated
            // name, and no parent, menu or parameter.
            let window = unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                CreateWindowExW(
                    0,
                    class.as_ptr(),
                    ptr::null(),
                    WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VISIBLE,
                    50,
                    60,
                    800,
                    600,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null(),
                )
            };
            assert!(!window.is_null(), "no window");
            Some(Self { window })
        }

        pub(crate) fn handle(&self) -> Handle {
            let window = NonZeroIsize::new(self.window as isize).expect("a window");
            let handle = Win32WindowHandle::new(window);
            Handle(Some(RawWindowHandle::Win32(handle)))
        }

        /// Handles the messages of the thread that wait.
        pub(crate) fn pump(&self) {
            // SAFETY: `MSG` is a plain C struct, written before it is read.
            unsafe {
                let mut message: MSG = std::mem::zeroed();
                while PeekMessageW(&mut message, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }

        /// The size of the window inside this one, if one is there.
        pub(crate) fn inside(&self) -> Option<(u32, u32)> {
            // SAFETY: looks at windows, which the calls take from any process.
            unsafe {
                let child = GetWindow(self.window, GW_CHILD);
                if child.is_null() {
                    return None;
                }
                let mut rect: RECT = std::mem::zeroed();
                if GetClientRect(child, &mut rect) == 0 {
                    return None;
                }
                Some((rect.right.unsigned_abs(), rect.bottom.unsigned_abs()))
            }
        }
    }

    impl Drop for AppWindow {
        fn drop(&mut self) {
            // SAFETY: a window of this thread's, as `AppWindow` is not `Send`.
            unsafe { DestroyWindow(self.window) };
        }
    }
}

/// Elsewhere a plugin's window goes inside no other.
#[cfg(not(any(target_os = "linux", windows)))]
pub(crate) use none::AppWindow;

#[cfg(not(any(target_os = "linux", windows)))]
mod none {
    use super::Handle;

    pub(crate) struct AppWindow;

    impl AppWindow {
        pub(crate) fn new() -> Option<Self> {
            None
        }

        pub(crate) fn handle(&self) -> Handle {
            Handle(None)
        }

        pub(crate) fn pump(&self) {}

        pub(crate) fn inside(&self) -> Option<(u32, u32)> {
            None
        }
    }
}
