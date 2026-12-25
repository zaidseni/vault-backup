//! Keeps Windows from sleeping while an operation runs.
//!
//! A system-required power request (the same thing a media player or a
//! download holds) is created once and set while at least one scan,
//! session, job or file operation is registered in `ops`, then cleared.
//! The display may still turn off; only sleep is held back. `powercfg
//! /requests` lists it under SYSTEM with the reason below. The
//! `keep_awake` setting turns the whole thing off.

use std::sync::Mutex;

use tauri::Manager;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Power::{PowerClearRequest, PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest};
use windows_sys::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};

/// DIAGNOSTIC_REASON_VERSION, the only version there is.
const POWER_REQUEST_CONTEXT_VERSION: u32 = 0;

const REASON: &str = "Vault Backup is copying or scanning";

struct PowerState {
    /// The request handle as an integer, so the state can live in a static.
    handle: isize,
    holding: bool,
}

static STATE: Mutex<PowerState> = Mutex::new(PowerState { handle: 0, holding: false });

/// Hold or release the request. Idempotent; a failure to create the
/// request is logged once and the app carries on without it.
pub fn hold(active: bool) {
    let Ok(mut st) = STATE.lock() else { return };
    if st.holding == active {
        return;
    }
    if st.handle == 0 {
        if !active {
            return;
        }
        let mut reason: Vec<u16> = REASON.encode_utf16().chain(std::iter::once(0)).collect();
        let ctx = REASON_CONTEXT { Version: POWER_REQUEST_CONTEXT_VERSION, Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING, Reason: REASON_CONTEXT_0 { SimpleReasonString: reason.as_mut_ptr() } };
        // SAFETY: ctx points at a valid, NUL-terminated UTF-16 string for the
        // duration of the call; Windows copies the reason.
        let h: HANDLE = unsafe { PowerCreateRequest(&ctx) };
        if h.is_null() || h as isize == -1 {
            eprintln!("keep-awake: PowerCreateRequest failed ({})", std::io::Error::last_os_error());
            return;
        }
        st.handle = h as isize;
    }
    let h = st.handle as HANDLE;
    // SAFETY: h is a live power request handle created above.
    let ok = unsafe { if active { PowerSetRequest(h, PowerRequestSystemRequired) } else { PowerClearRequest(h, PowerRequestSystemRequired) } };
    if ok == 0 {
        eprintln!("keep-awake: could not {} the power request ({})", if active { "set" } else { "clear" }, std::io::Error::last_os_error());
        return;
    }
    st.holding = active;
}

/// Whether the request is currently held.
#[cfg(test)]
pub fn holding() -> bool {
    STATE.lock().map(|s| s.holding).unwrap_or(false)
}

/// Called whenever the set of running operations changes: hold while any
/// runs and the setting allows it, release otherwise. A computer that is to
/// be turned off at the end is always held until then.
pub fn sync(app: &tauri::AppHandle, any_running: bool) {
    if crate::finish::holding() {
        hold(true);
        return;
    }
    if !any_running {
        hold(false);
        return;
    }
    let enabled = app
        .try_state::<crate::AppState>()
        .and_then(|s| s.db.conn().ok())
        .and_then(|c| crate::schedule::settings(&c).ok())
        .map(|s| s.keep_awake)
        .unwrap_or(true);
    hold(enabled);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hold_and_release_round_trip() {
        hold(true);
        assert!(holding(), "a system-required request can be held without privileges");
        hold(true); // idempotent
        assert!(holding());
        hold(false);
        assert!(!holding());
        hold(false);
        assert!(!holding());
    }
}
