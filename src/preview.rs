//! Puts the show in the small monitor that Windows draws in its Screen Saver Settings.

use std::time::Duration;
use std::{process, ptr, thread};

use eframe::Frame;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, GetClientRect, GetWindowLongPtrW, IsWindow, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOZORDER, SetParent,
    SetWindowLongPtrW, SetWindowPos, WS_CHILD, WS_POPUP,
};

/// Ends the program once the window with the number `parent` is gone, which also stops the frames.
pub fn end_with(parent: isize) {
    thread::spawn(move || {
        // SAFETY: Windows checks the window number itself.
        while unsafe { IsWindow(parent as HWND) } != 0 {
            thread::sleep(Duration::from_millis(500));
        }
        process::exit(0);
    });
}

/// Moves the program's window into the window with the number `parent`.
///
/// Called for every frame, because the window library resets the style when it first shows the window.
pub fn attach(frame: &Frame, parent: isize) {
    let Ok(RawWindowHandle::Win32(ours)) = frame.window_handle().map(|handle| handle.as_raw()) else { return };
    let (ours, parent) = (ours.hwnd.get() as HWND, parent as HWND);
    // SAFETY: Windows checks both window numbers itself, and `size` outlives the calls.
    unsafe {
        let style = GetWindowLongPtrW(ours, GWL_STYLE);
        if style & WS_CHILD as isize == 0 {
            let mut size = RECT::default();
            GetClientRect(parent, &mut size);
            SetWindowLongPtrW(ours, GWL_STYLE, style & !(WS_POPUP as isize) | WS_CHILD as isize);
            SetParent(ours, parent);
            let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED;
            SetWindowPos(ours, ptr::null_mut(), 0, 0, size.right, size.bottom, flags);
        }
    }
}
