//! Power requests.

use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED};

pub fn keep_display_awake(on: bool) {
    let flags = if on { ES_CONTINUOUS | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS };
    // SAFETY: plain Win32 call with valid flags; it only changes the calling thread's power request.
    let previous = unsafe { SetThreadExecutionState(flags) };
    if previous.0 == 0 {
        log::debug!("SetThreadExecutionState failed");
    }
}
