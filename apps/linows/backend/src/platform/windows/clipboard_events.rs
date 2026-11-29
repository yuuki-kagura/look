//! Clipboard change notifications.
//!
//! `WM_CLIPBOARDUPDATE` arrives at a window registered with
//! `AddClipboardFormatListener`, so the history thread can sleep until the
//! clipboard actually changes instead of waking twice a second for the whole
//! session. A message-only window keeps the listener out of the taskbar and
//! out of the window list.
//!
//! Every notification carries no data: the reader looks at what is on the
//! clipboard now, so a dropped notification (a full channel while the monitor
//! is busy) costs nothing.

use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, Sender, channel};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG,
    RegisterClassW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLIPBOARDUPDATE, WNDCLASSW,
};
use windows::core::w;

static CHANGES: OnceLock<Sender<()>> = OnceLock::new();

/// A receiver that fires once per clipboard change, or `None` when the
/// listener could not be started - the caller keeps its timer in that case.
///
/// Called on the thread that will read the clipboard, so a registration
/// failure is known before the poll gives up its interval.
pub fn changes() -> Option<Receiver<()>> {
    let (tx, rx) = channel();
    if CHANGES.set(tx).is_err() {
        // A second listener would have nothing to do: the first one already
        // sends every change.
        return None;
    }

    // SAFETY: the window is created before any message is pumped for it, and
    // the pump below is the only caller of `GetMessageW` for this thread.
    let window = unsafe { create_listener() }?;
    // `HWND` wraps a raw pointer and is not `Send`; the handle only ever needs
    // to be valid on the thread that pumps its messages, so it travels as an
    // address.
    let address = window.0 as isize;
    std::thread::Builder::new()
        .name("look-clipboard-events".into())
        .spawn(move || unsafe { pump(HWND(address as *mut _)) })
        .ok()?;

    Some(rx)
}

unsafe extern "system" fn on_message(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_CLIPBOARDUPDATE
        && let Some(changes) = CHANGES.get()
    {
        // The reader takes whatever is on the clipboard now, so a notification
        // dropped on a full channel is not a lost change.
        let _ = changes.send(());
    }
    // SAFETY: the arguments are the ones Windows passed in, untouched.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

unsafe fn create_listener() -> Option<HWND> {
    // SAFETY: `None` asks for this module, which is where the window
    // procedure lives.
    let instance = unsafe { GetModuleHandleW(None) }.ok()?;

    let class = WNDCLASSW {
        lpfnWndProc: Some(on_message),
        hInstance: instance.into(),
        lpszClassName: w!("LookClipboardListener"),
        ..Default::default()
    };
    // Registered once per process: a second attempt reports that the class
    // already exists, which is not a failure here.
    // SAFETY: `class` outlives the call and holds a valid procedure pointer.
    let _ = unsafe { RegisterClassW(&class) };

    // SAFETY: the class is registered above, and a message-only parent keeps
    // the window off screen.
    let window = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("LookClipboardListener"),
            w!(""),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        )
    }
    .ok()?;

    // SAFETY: `window` was just created on this thread.
    unsafe { AddClipboardFormatListener(window) }.ok()?;
    Some(window)
}

unsafe fn pump(window: HWND) {
    let mut message = MSG::default();
    // SAFETY: the loop owns this thread's message queue; every call passes the
    // message `GetMessageW` filled in.
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        let _ = RemoveClipboardFormatListener(window);
    }
}
