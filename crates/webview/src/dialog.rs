use std::sync::{Arc, Mutex, mpsc};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNA, ShowWindowAsync};

use crate::transport::UiRequest;

/// Whether the app lock covers the app, and the dialog windows it has to hide.
pub(crate) static COVER: Mutex<(bool, Vec<isize>)> = Mutex::new((false, Vec::new()));

pub(crate) fn is_covered() -> bool {
    COVER.lock().is_ok_and(|cover| cover.0)
}

/// Hides every dialog window while the app is locked and shows it again afterwards, with what
/// was typed in it. A dialog that opens meanwhile waits hidden.
pub fn set_covered(covered: bool) {
    let windows = {
        let Ok(mut cover) = COVER.lock() else {
            return;
        };
        if cover.0 == covered {
            return;
        }
        cover.0 = covered;
        cover.1.clone()
    };
    let show = if covered { SW_HIDE } else { SW_SHOWNA };
    for window in windows {
        // Posted to the thread of the window, which may be busy.
        // SAFETY: a handle that is gone only makes the call fail.
        let _ = unsafe { ShowWindowAsync(HWND(window as *mut core::ffi::c_void), show) };
    }
}

pub const NEW_WINDOW_KIND: &str = "newWindow";

/// `Hosted` serves `page_html` at `page_url` for an app dialog; `Call` loads Teams on the web itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogMode {
    Hosted,
    Call,
}

#[derive(Debug, Clone)]
pub struct DialogSpec {
    pub mode: DialogMode,
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub background: u32,
    pub owner: Option<isize>,
    pub page_url: String,
    pub page_html: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogEvent {
    Message(String),
    Closed,
}

#[derive(Debug)]
pub(crate) enum DialogCommand {
    Post(String),
    Resize {
        width: Option<u32>,
        height: Option<u32>,
    },
    Close,
}

#[derive(Clone)]
pub struct DialogHandle {
    pub(crate) id: u64,
    pub(crate) requests: mpsc::Sender<UiRequest>,
    pub(crate) waker: Arc<dyn Fn() + Send + Sync>,
}

impl DialogHandle {
    pub fn post(&self, json: String) {
        self.send(DialogCommand::Post(json));
    }

    pub fn resize(&self, width: Option<u32>, height: Option<u32>) {
        self.send(DialogCommand::Resize { width, height });
    }

    pub fn close(&self) {
        self.send(DialogCommand::Close);
    }

    fn send(&self, command: DialogCommand) {
        let request = UiRequest::Dialog {
            id: self.id,
            command,
        };
        if self.requests.send(request).is_ok() {
            (self.waker)();
        }
    }
}
