//! Automatic display HDR/SDR switching bridge (mirrors `mpv`'s `hypr-dynamic-hdr.lua`).
//!
//! Works alongside native Wayland `wp_color_management_v1` so compositors that require an
//! explicit display-mode toggle (such as Hyprland Panel EDR in windowed mode) switch into HDR
//! only while real HDR content is playing and the window holds focus, and always return to SDR
//! on SDR content, focus loss, session close, or app exit — while respecting manual user locks.

#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdrToggleAction {
    AutoOn,
    AutoOff,
}

impl HdrToggleAction {
    pub fn as_arg(self) -> &'static str {
        match self {
            Self::AutoOn => "auto-on",
            Self::AutoOff => "auto-off",
        }
    }
}

/// Pure state machine deciding when to invoke `hdr-toggle auto-on` / `auto-off`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HdrDisplayState {
    active_session: bool,
    content_hdr: bool,
    window_focused: bool,
    engaged_by_us: bool,
}

impl HdrDisplayState {
    fn sync(&mut self) -> Option<HdrToggleAction> {
        let want = self.active_session && self.content_hdr && self.window_focused;
        if want && !self.engaged_by_us {
            self.engaged_by_us = true;
            Some(HdrToggleAction::AutoOn)
        } else if !want && self.engaged_by_us {
            self.engaged_by_us = false;
            Some(HdrToggleAction::AutoOff)
        } else {
            None
        }
    }

    pub fn set_session(&mut self, active: bool, content_hdr: bool) -> Option<HdrToggleAction> {
        self.active_session = active;
        self.content_hdr = if active { content_hdr } else { false };
        self.sync()
    }

    pub fn set_content_hdr(&mut self, content_hdr: bool) -> Option<HdrToggleAction> {
        self.content_hdr = content_hdr;
        self.sync()
    }

    pub fn set_focused(&mut self, focused: bool) -> Option<HdrToggleAction> {
        self.window_focused = focused;
        self.sync()
    }

    pub fn shutdown(&mut self) -> Option<HdrToggleAction> {
        self.active_session = false;
        self.content_hdr = false;
        self.sync()
    }

    #[cfg(test)]
    pub fn engaged(&self) -> bool {
        self.engaged_by_us
    }
}

/// Thread-safe bridge held in `AppState`.
#[derive(Default)]
pub struct HdrDisplayBridge {
    state: Mutex<HdrDisplayState>,
}

impl HdrDisplayBridge {
    pub fn set_session(&self, active: bool, content_hdr: bool) {
        let action = self.state.lock().unwrap().set_session(active, content_hdr);
        if let Some(a) = action {
            dispatch(a);
        }
    }

    pub fn set_content_hdr(&self, content_hdr: bool) {
        let action = self.state.lock().unwrap().set_content_hdr(content_hdr);
        if let Some(a) = action {
            dispatch(a);
        }
    }

    pub fn set_focused(&self, focused: bool) {
        let action = self.state.lock().unwrap().set_focused(focused);
        if let Some(a) = action {
            dispatch(a);
        }
    }

    /// Blocking-safe cleanup on app exit: spawns detached `auto-off` if we engaged HDR.
    pub fn shutdown(&self) {
        let action = self.state.lock().unwrap().shutdown();
        if let Some(a) = action {
            dispatch(a);
        }
    }
}

#[cfg(target_os = "linux")]
fn find_hdr_toggle() -> Option<PathBuf> {
    if let Some(home) = dirs::home_dir() {
        let local = home.join(".local/bin/hdr-toggle");
        if is_executable(&local) {
            return Some(local);
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join("hdr-toggle");
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn is_executable(p: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn dispatch(action: HdrToggleAction) {
    let Some(bin) = find_hdr_toggle() else {
        return;
    };
    crate::logs::log("app", &format!("hdr_display: {} {}", bin.display(), action.as_arg()));
    // Spawn detached so UI/shutdown never blocks and `auto-off` completes even on exit.
    let mut cmd = std::process::Command::new(&bin);
    cmd.arg(action.as_arg())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => {
            crate::logs::log("app", &format!("hdr_display spawn failed: {e}"));
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn dispatch(_action: HdrToggleAction) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engages_only_when_active_hdr_and_focused() {
        let mut s = HdrDisplayState::default();
        // Focus before playback does nothing.
        assert_eq!(s.set_focused(true), None);
        // SDR session never enables HDR.
        assert_eq!(s.set_session(true, false), None);
        assert!(!s.engaged());
        // Upgrading content to HDR while focused engages HDR once.
        assert_eq!(s.set_content_hdr(true), Some(HdrToggleAction::AutoOn));
        assert!(s.engaged());
        // Repeated HDR notifications do not spam.
        assert_eq!(s.set_content_hdr(true), None);
        // Losing focus releases HDR.
        assert_eq!(s.set_focused(false), Some(HdrToggleAction::AutoOff));
        assert!(!s.engaged());
        // Regaining focus re-engages HDR.
        assert_eq!(s.set_focused(true), Some(HdrToggleAction::AutoOn));
        // Switching to SDR releases HDR.
        assert_eq!(s.set_content_hdr(false), Some(HdrToggleAction::AutoOff));
        assert!(!s.engaged());
    }

    #[test]
    fn never_calls_auto_off_if_we_did_not_engage_hdr() {
        let mut s = HdrDisplayState::default();
        // SDR film closed or unfocused must never interfere with manual SUPER+SHIFT+H.
        assert_eq!(s.set_focused(true), None);
        assert_eq!(s.set_session(true, false), None);
        assert_eq!(s.set_focused(false), None);
        assert_eq!(s.set_session(false, false), None);
        assert_eq!(s.shutdown(), None);
    }

    #[test]
    fn shutdown_and_session_close_release_engaged_hdr() {
        let mut s = HdrDisplayState::default();
        assert_eq!(s.set_session(true, true), None); // unfocused yet
        assert_eq!(s.set_focused(true), Some(HdrToggleAction::AutoOn));
        assert_eq!(s.set_session(false, false), Some(HdrToggleAction::AutoOff));
        assert_eq!(s.shutdown(), None);

        assert_eq!(s.set_session(true, true), Some(HdrToggleAction::AutoOn));
        assert_eq!(s.shutdown(), Some(HdrToggleAction::AutoOff));
        assert!(!s.engaged());
    }
}
