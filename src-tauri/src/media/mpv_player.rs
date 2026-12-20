//! Embedded `libmpv` video player backend for Linux Wayland HDR/SDR playback.
//!
//! Dynamically loads `libmpv.so.2` at runtime (`dlopen`) and renders directly into a
//! 10-bit/FP16 Wayland `wl_subsurface` managed by `wayland_hdr`, eliminating FFmpeg
//! remuxing/transcoding while enabling native `wp_color_management_v1` HDR10/HLG output
//! and automatic HDR/SDR switching.
//!
//! When `libmpv.so.2` is absent, on X11/macOS/Windows, or for Dolby Vision Profile 5 streams
//! without an HDR10 base layer (`dv_no_base`), Smart Subtitles transparently uses the MSE backend.

use crate::media::{
    hdr_display::HdrDisplayBridge,
    probe::Probe,
};
use crate::types::AudioTrack;
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoBackend {
    Mpv,
    Mse,
}

/// Chooses the playback backend for a probed media file.
/// Dolby Vision Profile 5 (`dv_no_base`) has no HDR10 base layer and requires `libplacebo`
/// reshaping, which `vo=libmpv` (OpenGL) does not support; those streams fall back to MSE.
pub fn select_video_backend(mpv_ok: bool, probe: &Probe) -> VideoBackend {
    if mpv_ok && !probe.video.dv_no_base {
        VideoBackend::Mpv
    } else {
        VideoBackend::Mse
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub visible: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PlayerAction {
    Play,
    Pause,
    Seek { at: f64 },
    SetRate { rate: f64 },
    SetVolume { volume: f64 },
    SetMute { muted: bool },
    SetAudio { index: u32 },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativePlayerState {
    pub session_id: String,
    pub abs_time: f64,
    pub buffered_end: f64,
    pub playing: bool,
    pub buffering: bool,
    pub seeking: bool,
    pub rate: f64,
    pub volume: f64,
    pub muted: bool,
    pub hdr_mode: &'static str,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MpvTrackEntry {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(rename = "ff-index")]
    pub ff_index: Option<u32>,
}

/// Maps an `ffprobe` stream index (`AudioTrack.index`) to mpv's 1-based audio track `aid`.
pub fn resolve_mpv_aid(tracks: &[MpvTrackEntry], probe_audio: &[AudioTrack], ff_index: u32) -> Option<i64> {
    if let Some(t) = tracks
        .iter()
        .find(|t| t.kind == "audio" && t.ff_index == Some(ff_index))
    {
        return Some(t.id);
    }
    probe_audio
        .iter()
        .position(|a| a.index == ff_index)
        .map(|pos| (pos + 1) as i64)
}

/// Checks whether the native Linux Wayland + `libmpv.so.2` backend is available.
pub fn probe_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        linux::probe_available()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Thread-safe handle stored in `AppState` owning at most one active native player session.
#[derive(Default)]
pub struct NativePlayerManager {
    pub active: AtomicBool,
    #[cfg(target_os = "linux")]
    inner: Mutex<Option<linux::MpvInstance>>,
    #[cfg(not(target_os = "linux"))]
    _phantom: Mutex<()>,
}

impl NativePlayerManager {
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub async fn open(
        &self,
        app: &tauri::AppHandle,
        hdr_display: &Arc<HdrDisplayBridge>,
        session_id: String,
        src: String,
        start_at: f64,
        audio_index: u32,
        probe: Probe,
        rect: PlayerRect,
    ) -> anyhow::Result<()> {
        #[cfg(target_os = "linux")]
        {
            self.close(app, hdr_display);
            let inst = linux::MpvInstance::start(
                app.clone(),
                hdr_display.clone(),
                session_id,
                src,
                start_at,
                audio_index,
                probe,
                rect,
            )
            .await?;
            *self.inner.lock().unwrap() = Some(inst);
            self.active.store(true, Ordering::Relaxed);
            crate::theme::set_native_video_transparent(app, true);
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (app, hdr_display, session_id, src, start_at, audio_index, probe, rect);
            anyhow::bail!("Нативный libmpv-бэкенд поддерживается только на Linux Wayland")
        }
    }

    pub fn set_rect(&self, app: &tauri::AppHandle, rect: PlayerRect) {
        #[cfg(target_os = "linux")]
        {
            let guard = self.inner.lock().unwrap();
            if let Some(inst) = guard.as_ref() {
                inst.set_rect(app, rect);
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (app, rect);
        }
    }

    pub fn command(&self, action: PlayerAction) {
        #[cfg(target_os = "linux")]
        {
            let guard = self.inner.lock().unwrap();
            if let Some(inst) = guard.as_ref() {
                inst.send_action(action);
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = action;
        }
    }

    pub fn close(&self, app: &tauri::AppHandle, hdr_display: &Arc<HdrDisplayBridge>) {
        let was_active = self.active.swap(false, Ordering::Relaxed);
        #[cfg(target_os = "linux")]
        {
            let old = self.inner.lock().unwrap().take();
            if let Some(inst) = old {
                inst.stop();
            }
        }
        hdr_display.set_session(false, false);
        if was_active {
            crate::theme::set_native_video_transparent(app, false);
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::media::wayland_hdr::{
        linux::{extract_host_handles, is_wayland_env, HostWaylandHandles, WaylandHdrSurface},
        resolve_hdr_target_peak, HdrMetadata, HdrTransfer,
    };
    use anyhow::{anyhow, Result};
    use gtk::prelude::WidgetExt;
    use libloading::Library;
    use std::collections::VecDeque;
    use std::ffi::{c_char, c_double, c_int, c_void, CStr, CString};
    use std::ptr;
    use std::sync::{Condvar, OnceLock};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};
    use tauri::{Emitter, Manager};

    // ─── libmpv C ABI (verified against mpv v0.41.0 headers) ────────────────

    #[repr(C)]
    struct MpvHandle {
        _private: [u8; 0],
    }
    #[repr(C)]
    struct MpvRenderContext {
        _private: [u8; 0],
    }

    const MPV_FORMAT_STRING: c_int = 1;
    const MPV_FORMAT_FLAG: c_int = 3;
    const MPV_FORMAT_INT64: c_int = 4;
    const MPV_FORMAT_DOUBLE: c_int = 5;

    const MPV_EVENT_NONE: c_int = 0;
    const MPV_EVENT_SHUTDOWN: c_int = 1;
    const MPV_EVENT_LOG_MESSAGE: c_int = 2;
    const MPV_EVENT_END_FILE: c_int = 7;
    const MPV_EVENT_FILE_LOADED: c_int = 8;
    const MPV_EVENT_PLAYBACK_RESTART: c_int = 21;
    const MPV_EVENT_PROPERTY_CHANGE: c_int = 22;

    const MPV_END_FILE_REASON_ERROR: c_int = 4;

    const MPV_RENDER_PARAM_INVALID: c_int = 0;
    const MPV_RENDER_PARAM_API_TYPE: c_int = 1;
    const MPV_RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
    const MPV_RENDER_PARAM_OPENGL_FBO: c_int = 3;
    const MPV_RENDER_PARAM_FLIP_Y: c_int = 4;
    const MPV_RENDER_PARAM_DEPTH: c_int = 5;
    const MPV_RENDER_PARAM_WL_DISPLAY: c_int = 9;
    const MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;
    const MPV_RENDER_PARAM_SKIP_RENDERING: c_int = 13;

    const MPV_RENDER_UPDATE_FRAME: u64 = 1 << 0;

    #[repr(C)]
    struct MpvEvent {
        event_id: c_int,
        error: c_int,
        reply_userdata: u64,
        data: *mut c_void,
    }

    #[repr(C)]
    struct MpvEventProperty {
        name: *const c_char,
        format: c_int,
        data: *mut c_void,
    }

    #[repr(C)]
    struct MpvEventLogMessage {
        prefix: *const c_char,
        level: *const c_char,
        text: *const c_char,
        log_level: c_int,
    }

    #[repr(C)]
    struct MpvEventEndFile {
        reason: c_int,
        error: c_int,
        playlist_entry_id: i64,
        playlist_insert_id: i64,
        playlist_insert_num_entries: c_int,
    }

    #[repr(C)]
    struct MpvRenderParam {
        kind: c_int,
        data: *mut c_void,
    }

    #[repr(C)]
    struct MpvOpenglInitParams {
        get_proc_address: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
        get_proc_address_ctx: *mut c_void,
    }

    #[repr(C)]
    struct MpvOpenglFbo {
        fbo: c_int,
        w: c_int,
        h: c_int,
        internal_format: c_int,
    }

    struct MpvLib {
        _lib: Library,
        create: unsafe extern "C" fn() -> *mut MpvHandle,
        initialize: unsafe extern "C" fn(*mut MpvHandle) -> c_int,
        terminate_destroy: unsafe extern "C" fn(*mut MpvHandle),
        set_option_string: unsafe extern "C" fn(*mut MpvHandle, *const c_char, *const c_char) -> c_int,
        set_property_string: unsafe extern "C" fn(*mut MpvHandle, *const c_char, *const c_char) -> c_int,
        set_property: unsafe extern "C" fn(*mut MpvHandle, *const c_char, c_int, *mut c_void) -> c_int,
        get_property_string: unsafe extern "C" fn(*mut MpvHandle, *const c_char) -> *mut c_char,
        observe_property: unsafe extern "C" fn(*mut MpvHandle, u64, *const c_char, c_int) -> c_int,
        command: unsafe extern "C" fn(*mut MpvHandle, *const *const c_char) -> c_int,
        command_async: unsafe extern "C" fn(*mut MpvHandle, u64, *const *const c_char) -> c_int,
        wait_event: unsafe extern "C" fn(*mut MpvHandle, c_double) -> *mut MpvEvent,
        set_wakeup_callback: unsafe extern "C" fn(*mut MpvHandle, Option<unsafe extern "C" fn(*mut c_void)>, *mut c_void),
        request_log_messages: unsafe extern "C" fn(*mut MpvHandle, *const c_char) -> c_int,
        error_string: unsafe extern "C" fn(c_int) -> *const c_char,
        free: unsafe extern "C" fn(*mut c_void),
        render_context_create: unsafe extern "C" fn(*mut *mut MpvRenderContext, *mut MpvHandle, *mut MpvRenderParam) -> c_int,
        render_context_set_update_callback: unsafe extern "C" fn(*mut MpvRenderContext, Option<unsafe extern "C" fn(*mut c_void)>, *mut c_void),
        render_context_update: unsafe extern "C" fn(*mut MpvRenderContext) -> u64,
        render_context_render: unsafe extern "C" fn(*mut MpvRenderContext, *mut MpvRenderParam) -> c_int,
        render_context_report_swap: unsafe extern "C" fn(*mut MpvRenderContext),
        render_context_free: unsafe extern "C" fn(*mut MpvRenderContext),
    }
    unsafe impl Send for MpvLib {}
    unsafe impl Sync for MpvLib {}

    fn mpv_lib() -> Result<&'static MpvLib> {
        static CELL: OnceLock<Result<MpvLib, String>> = OnceLock::new();
        CELL.get_or_init(|| unsafe {
            let lib = Library::new("libmpv.so.2")
                .or_else(|_| Library::new("libmpv.so"))
                .map_err(|e| format!("libmpv.so.2: {e}"))?;
            macro_rules! sym {
                ($name:literal) => {
                    *lib.get($name).map_err(|e| format!("{}: {e}", String::from_utf8_lossy($name)))?
                };
            }
            Ok(MpvLib {
                create: sym!(b"mpv_create\0"),
                initialize: sym!(b"mpv_initialize\0"),
                terminate_destroy: sym!(b"mpv_terminate_destroy\0"),
                set_option_string: sym!(b"mpv_set_option_string\0"),
                set_property_string: sym!(b"mpv_set_property_string\0"),
                set_property: sym!(b"mpv_set_property\0"),
                get_property_string: sym!(b"mpv_get_property_string\0"),
                observe_property: sym!(b"mpv_observe_property\0"),
                command: sym!(b"mpv_command\0"),
                command_async: sym!(b"mpv_command_async\0"),
                wait_event: sym!(b"mpv_wait_event\0"),
                set_wakeup_callback: sym!(b"mpv_set_wakeup_callback\0"),
                request_log_messages: sym!(b"mpv_request_log_messages\0"),
                error_string: sym!(b"mpv_error_string\0"),
                free: sym!(b"mpv_free\0"),
                render_context_create: sym!(b"mpv_render_context_create\0"),
                render_context_set_update_callback: sym!(b"mpv_render_context_set_update_callback\0"),
                render_context_update: sym!(b"mpv_render_context_update\0"),
                render_context_render: sym!(b"mpv_render_context_render\0"),
                render_context_report_swap: sym!(b"mpv_render_context_report_swap\0"),
                render_context_free: sym!(b"mpv_render_context_free\0"),
                _lib: lib,
            })
        })
        .as_ref()
        .map_err(|e| anyhow!("{e}"))
    }

    pub fn probe_available() -> bool {
        is_wayland_env() && mpv_lib().is_ok()
    }

    // ─── Observed Property Userdata IDs ─────────────────────────────────────

    const PROP_TIME_POS: u64 = 1;
    const PROP_CACHE_TIME: u64 = 2;
    const PROP_PAUSE: u64 = 3;
    const PROP_PAUSED_FOR_CACHE: u64 = 4;
    const PROP_SEEKING: u64 = 5;
    const PROP_CORE_IDLE: u64 = 6;
    const PROP_SPEED: u64 = 7;
    const PROP_VOLUME: u64 = 8;
    const PROP_MUTE: u64 = 9;
    const PROP_GAMMA: u64 = 10;
    const PROP_SIG_PEAK: u64 = 11;
    const PROP_MAX_LUMA: u64 = 12;
    const PROP_MIN_LUMA: u64 = 13;
    const PROP_MAX_CLL: u64 = 14;
    const PROP_MAX_FALL: u64 = 15;

    enum ControlMsg {
        Action(PlayerAction),
        SetRect { rect: PlayerRect, scale: i32 },
        Stop,
    }

    #[derive(Default)]
    struct WakeState {
        commands: VecDeque<ControlMsg>,
        mpv_events: bool,
        render_ready: bool,
        stopped: bool,
    }

    struct WakeupHub {
        mu: Mutex<WakeState>,
        cv: Condvar,
    }

    impl WakeupHub {
        fn new() -> Arc<Self> {
            Arc::new(Self { mu: Mutex::new(WakeState::default()), cv: Condvar::new() })
        }
        fn push(&self, msg: ControlMsg) {
            let mut s = self.mu.lock().unwrap();
            if matches!(msg, ControlMsg::Stop) {
                s.stopped = true;
            }
            s.commands.push_back(msg);
            self.cv.notify_one();
        }
        fn signal_events(&self) {
            let mut s = self.mu.lock().unwrap();
            s.mpv_events = true;
            self.cv.notify_one();
        }
        fn signal_render(&self) {
            let mut s = self.mu.lock().unwrap();
            s.render_ready = true;
            self.cv.notify_one();
        }
    }

    unsafe extern "C" fn on_mpv_wakeup(ctx: *mut c_void) {
        if !ctx.is_null() {
            (*(ctx as *const WakeupHub)).signal_events();
        }
    }

    unsafe extern "C" fn on_mpv_render_update(ctx: *mut c_void) {
        if !ctx.is_null() {
            (*(ctx as *const WakeupHub)).signal_render();
        }
    }

    unsafe extern "C" fn get_proc_address(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
        if ctx.is_null() || name.is_null() {
            return ptr::null_mut();
        }
        (*(ctx as *const WaylandHdrSurface)).get_gl_proc_address(name)
    }

    pub struct MpvInstance {
        hub: Arc<WakeupHub>,
        thread: Option<JoinHandle<()>>,
    }

    impl MpvInstance {
        pub async fn start(
            app: tauri::AppHandle,
            hdr_display: Arc<HdrDisplayBridge>,
            session_id: String,
            src: String,
            start_at: f64,
            audio_index: u32,
            probe: Probe,
            rect: PlayerRect,
        ) -> Result<Self> {
            let lib = mpv_lib()?;

            // Extract GTK3 Wayland display & parent wl_surface on the GTK main thread.
            let (tx_host, rx_host) = tokio::sync::oneshot::channel::<Result<HostWaylandHandles>>();
            let app_main = app.clone();
            app.run_on_main_thread(move || {
                let res = app_main
                    .get_webview_window("main")
                    .ok_or_else(|| anyhow!("main window not found"))
                    .and_then(|w| w.gtk_window().map_err(|e| anyhow!("gtk_window: {e}")))
                    .and_then(|gtk_win| extract_host_handles(&gtk_win));
                let _ = tx_host.send(res);
            })
            .map_err(|e| anyhow!("run_on_main_thread: {e}"))?;
            let host = rx_host.await.map_err(|_| anyhow!("GTK main thread dropped"))??;

            let hub = WakeupHub::new();
            let hub_bg = hub.clone();
            let (tx_ready, rx_ready) = tokio::sync::oneshot::channel::<Result<()>>();

            let thread = std::thread::Builder::new()
                .name("smartsubs-mpv".into())
                .spawn(move || {
                    run_worker(
                        lib,
                        app,
                        hdr_display,
                        host,
                        hub_bg,
                        session_id,
                        src,
                        start_at,
                        audio_index,
                        probe,
                        rect,
                        tx_ready,
                    );
                })
                .map_err(|e| anyhow!("spawn mpv thread: {e}"))?;

            match rx_ready.await {
                Ok(Ok(())) => Ok(Self { hub, thread: Some(thread) }),
                Ok(Err(e)) => {
                    let _ = thread.join();
                    Err(e)
                }
                Err(_) => {
                    let _ = thread.join();
                    Err(anyhow!("mpv worker exited before ready"))
                }
            }
        }

        pub fn set_rect(&self, app: &tauri::AppHandle, rect: PlayerRect) {
            let scale = app
                .get_webview_window("main")
                .and_then(|w| w.scale_factor().ok())
                .map(|s| s.round().max(1.0) as i32)
                .unwrap_or(1);
            self.hub.push(ControlMsg::SetRect { rect, scale });
        }

        pub fn send_action(&self, action: PlayerAction) {
            self.hub.push(ControlMsg::Action(action));
        }

        pub fn stop(mut self) {
            self.hub.push(ControlMsg::Stop);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    fn queue_parent_redraw(app: &tauri::AppHandle) {
        let app_c = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Some(w) = app_c.get_webview_window("main") {
                if let Ok(gtk_win) = w.gtk_window() {
                    gtk_win.queue_draw();
                }
            }
        });
    }

    unsafe fn set_opt(lib: &MpvLib, mpv: *mut MpvHandle, name: &str, val: &str) {
        if let (Ok(k), Ok(v)) = (CString::new(name), CString::new(val)) {
            let rc = (lib.set_option_string)(mpv, k.as_ptr(), v.as_ptr());
            if rc < 0 {
                let err = CStr::from_ptr((lib.error_string)(rc)).to_string_lossy();
                crate::logs::log("app", &format!("mpv option {name}={val} failed: {err}"));
            }
        }
    }

    unsafe fn set_prop_str(lib: &MpvLib, mpv: *mut MpvHandle, name: &str, val: &str) {
        if let (Ok(k), Ok(v)) = (CString::new(name), CString::new(val)) {
            let _ = (lib.set_property_string)(mpv, k.as_ptr(), v.as_ptr());
        }
    }

    unsafe fn set_prop_flag(lib: &MpvLib, mpv: *mut MpvHandle, name: &str, val: bool) {
        if let Ok(k) = CString::new(name) {
            let mut flag: c_int = if val { 1 } else { 0 };
            let _ = (lib.set_property)(mpv, k.as_ptr(), MPV_FORMAT_FLAG, (&mut flag as *mut c_int).cast());
        }
    }

    unsafe fn set_prop_f64(lib: &MpvLib, mpv: *mut MpvHandle, name: &str, mut val: f64) {
        if let Ok(k) = CString::new(name) {
            let _ = (lib.set_property)(mpv, k.as_ptr(), MPV_FORMAT_DOUBLE, (&mut val as *mut f64).cast());
        }
    }

    unsafe fn set_prop_i64(lib: &MpvLib, mpv: *mut MpvHandle, name: &str, mut val: i64) {
        if let Ok(k) = CString::new(name) {
            let _ = (lib.set_property)(mpv, k.as_ptr(), MPV_FORMAT_INT64, (&mut val as *mut i64).cast());
        }
    }

    unsafe fn observe(lib: &MpvLib, mpv: *mut MpvHandle, id: u64, name: &str, fmt: c_int) {
        if let Ok(k) = CString::new(name) {
            let _ = (lib.observe_property)(mpv, id, k.as_ptr(), fmt);
        }
    }

    unsafe fn mpv_cmd_async(lib: &MpvLib, mpv: *mut MpvHandle, args: &[&str]) {
        let cargs: Vec<CString> = args.iter().filter_map(|s| CString::new(*s).ok()).collect();
        if cargs.len() != args.len() {
            return;
        }
        let mut ptrs: Vec<*const c_char> = cargs.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(ptr::null());
        let _ = (lib.command_async)(mpv, 0, ptrs.as_ptr());
    }

    unsafe fn mpv_cmd_sync(lib: &MpvLib, mpv: *mut MpvHandle, args: &[&str]) -> c_int {
        let cargs: Vec<CString> = args.iter().filter_map(|s| CString::new(*s).ok()).collect();
        if cargs.len() != args.len() {
            return -1;
        }
        let mut ptrs: Vec<*const c_char> = cargs.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(ptr::null());
        (lib.command)(mpv, ptrs.as_ptr())
    }

    #[allow(clippy::too_many_arguments)]
    fn run_worker(
        lib: &'static MpvLib,
        app: tauri::AppHandle,
        hdr_display: Arc<HdrDisplayBridge>,
        host: HostWaylandHandles,
        hub: Arc<WakeupHub>,
        session_id: String,
        src: String,
        start_at: f64,
        audio_index: u32,
        probe: Probe,
        rect: PlayerRect,
        tx_ready: tokio::sync::oneshot::Sender<Result<()>>,
    ) {
        let init_x = rect.x.round() as i32;
        let init_y = rect.y.round() as i32;
        let init_w = if rect.visible { rect.width.round().max(0.0) as i32 } else { 0 };
        let init_h = if rect.visible { rect.height.round().max(0.0) as i32 } else { 0 };

        let mut surface = match WaylandHdrSurface::new(host, init_x, init_y, init_w, init_h) {
            Ok(s) => s,
            Err(e) => {
                let _ = tx_ready.send(Err(e));
                return;
            }
        };
        queue_parent_redraw(&app);

        // libmpv strictly requires LC_NUMERIC="C"; GTK3 initializes locale from the environment.
        unsafe {
            libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr());
        }

        let mpv = unsafe { (lib.create)() };
        if mpv.is_null() {
            let _ = tx_ready.send(Err(anyhow!("mpv_create returned null")));
            return;
        }

        let initial_transfer = HdrTransfer::from_ffprobe_transfer(&probe.video.color_transfer);
        let initial_peak = resolve_hdr_target_peak(surface.compositor_hdr_peak, initial_transfer);
        let mut desired_audio_ff_index = audio_index;

        unsafe {
            set_opt(lib, mpv, "vo", "libmpv");
            set_opt(lib, mpv, "config", "no");
            set_opt(lib, mpv, "load-scripts", "no");
            set_opt(lib, mpv, "hwdec", "no");
            set_opt(lib, mpv, "fbo-format", "auto");
            set_opt(lib, mpv, "dither-depth", "auto");
            set_opt(lib, mpv, "scale", "spline36");
            set_opt(lib, mpv, "dscale", "mitchell");
            set_opt(lib, mpv, "cscale", "bilinear");
            set_opt(lib, mpv, "audio-pitch-correction", "yes");
            set_opt(lib, mpv, "audio-channels", "auto-safe");
            set_opt(lib, mpv, "keep-open", "yes");
            set_opt(lib, mpv, "sid", "no");
            set_opt(lib, mpv, "osd-level", "0");
            set_opt(lib, mpv, "osc", "no");
            set_opt(lib, mpv, "ytdl", "no");
            set_opt(lib, mpv, "cache", "yes");
            set_opt(lib, mpv, "demuxer-max-bytes", "64MiB");
            set_opt(lib, mpv, "demuxer-max-back-bytes", "32MiB");
            set_opt(lib, mpv, "video-timing-offset", "0");
            set_opt(lib, mpv, "hdr-compute-peak", "no");
            if start_at.is_finite() && start_at > 0.1 {
                set_opt(lib, mpv, "start", &format!("{start_at:.3}"));
            }
            if let Some(aid) = resolve_mpv_aid(&[], &probe.audio, desired_audio_ff_index) {
                set_opt(lib, mpv, "aid", &aid.to_string());
            }
            apply_mpv_color_props(lib, mpv, initial_transfer, initial_peak);
            let _ = (lib.request_log_messages)(mpv, c"error".as_ptr());

            let rc = (lib.initialize)(mpv);
            if rc < 0 {
                let err = CStr::from_ptr((lib.error_string)(rc)).to_string_lossy().into_owned();
                (lib.terminate_destroy)(mpv);
                let _ = tx_ready.send(Err(anyhow!("mpv_initialize: {err}")));
                return;
            }
        }

        // Create OpenGL render context bound to our Wayland EGL surface.
        let mut gl_init = MpvOpenglInitParams {
            get_proc_address,
            get_proc_address_ctx: (&surface as *const WaylandHdrSurface) as *mut c_void,
        };
        let api_type = c"opengl";
        let mut create_params = [
            MpvRenderParam { kind: MPV_RENDER_PARAM_API_TYPE, data: api_type.as_ptr() as *mut c_void },
            MpvRenderParam { kind: MPV_RENDER_PARAM_OPENGL_INIT_PARAMS, data: (&mut gl_init as *mut MpvOpenglInitParams).cast() },
            MpvRenderParam { kind: MPV_RENDER_PARAM_WL_DISPLAY, data: surface.wl_display_ptr() },
            MpvRenderParam { kind: MPV_RENDER_PARAM_INVALID, data: ptr::null_mut() },
        ];
        let mut rctx: *mut MpvRenderContext = ptr::null_mut();
        let rc = unsafe { (lib.render_context_create)(&mut rctx, mpv, create_params.as_mut_ptr()) };
        if rc < 0 || rctx.is_null() {
            let err = unsafe { CStr::from_ptr((lib.error_string)(rc)).to_string_lossy().into_owned() };
            unsafe { (lib.terminate_destroy)(mpv) };
            let _ = tx_ready.send(Err(anyhow!("mpv_render_context_create: {err}")));
            return;
        }

        let hub_raw = Arc::as_ptr(&hub) as *mut c_void;
        unsafe {
            (lib.set_wakeup_callback)(mpv, Some(on_mpv_wakeup), hub_raw);
            (lib.render_context_set_update_callback)(rctx, Some(on_mpv_render_update), hub_raw);

            observe(lib, mpv, PROP_TIME_POS, "time-pos", MPV_FORMAT_DOUBLE);
            observe(lib, mpv, PROP_CACHE_TIME, "demuxer-cache-time", MPV_FORMAT_DOUBLE);
            observe(lib, mpv, PROP_PAUSE, "pause", MPV_FORMAT_FLAG);
            observe(lib, mpv, PROP_PAUSED_FOR_CACHE, "paused-for-cache", MPV_FORMAT_FLAG);
            observe(lib, mpv, PROP_SEEKING, "seeking", MPV_FORMAT_FLAG);
            observe(lib, mpv, PROP_CORE_IDLE, "core-idle", MPV_FORMAT_FLAG);
            observe(lib, mpv, PROP_SPEED, "speed", MPV_FORMAT_DOUBLE);
            observe(lib, mpv, PROP_VOLUME, "volume", MPV_FORMAT_DOUBLE);
            observe(lib, mpv, PROP_MUTE, "mute", MPV_FORMAT_FLAG);
            observe(lib, mpv, PROP_GAMMA, "video-params/gamma", MPV_FORMAT_STRING);
            observe(lib, mpv, PROP_SIG_PEAK, "video-params/sig-peak", MPV_FORMAT_DOUBLE);
            observe(lib, mpv, PROP_MAX_LUMA, "video-params/max-luma", MPV_FORMAT_DOUBLE);
            observe(lib, mpv, PROP_MIN_LUMA, "video-params/min-luma", MPV_FORMAT_DOUBLE);
            observe(lib, mpv, PROP_MAX_CLL, "video-params/max-cll", MPV_FORMAT_DOUBLE);
            observe(lib, mpv, PROP_MAX_FALL, "video-params/max-fall", MPV_FORMAT_DOUBLE);
        }

        // Apply initial HDR/SDR color management before first frame arrives.
        let mut applied_meta = HdrMetadata { transfer: initial_transfer, ..Default::default() };
        let mut applied_peak = initial_peak;
        surface.apply_hdr_metadata(applied_meta);
        hdr_display.set_session(true, initial_transfer.is_hdr());

        let media_input = crate::media::input(&src);
        let load_rc = unsafe { mpv_cmd_sync(lib, mpv, &["loadfile", &media_input, "replace"]) };
        if load_rc < 0 {
            let err = unsafe { CStr::from_ptr((lib.error_string)(load_rc)).to_string_lossy().into_owned() };
            unsafe {
                (lib.render_context_set_update_callback)(rctx, None, ptr::null_mut());
                (lib.set_wakeup_callback)(mpv, None, ptr::null_mut());
                (lib.render_context_free)(rctx);
                (lib.terminate_destroy)(mpv);
            }
            hdr_display.set_session(false, false);
            let _ = tx_ready.send(Err(anyhow!("mpv loadfile: {err}")));
            return;
        }

        crate::logs::log(
            "app",
            &format!(
                "mpv_player: opened session={} config={} initial_hdr={} peak={}",
                session_id,
                surface.config_label,
                initial_transfer.as_str(),
                initial_peak
            ),
        );
        let _ = tx_ready.send(Ok(()));

        // Live playback & HDR tracking state.
        let mut abs_time = if start_at.is_finite() { start_at.max(0.0) } else { 0.0 };
        let mut buffered_end = abs_time;
        let mut paused = false;
        let mut paused_for_cache = true;
        let mut seeking = false;
        let mut core_idle = true;
        let mut rate = 1.0_f64;
        let mut volume = 1.0_f64;
        let mut muted = false;

        let mut obs_gamma: Option<String> = None;
        let mut obs_sig_peak: Option<f64> = None;
        let mut obs_min_luma: Option<f64> = None;
        let mut obs_max_luma: Option<f64> = None;
        let mut obs_max_cll: Option<f64> = None;
        let mut obs_max_fall: Option<f64> = None;
        let mut tracks: Vec<MpvTrackEntry> = Vec::new();
        let mut hdr_dirty = false;
        let mut needs_redraw = true;
        let mut state_dirty = true;
        let mut urgent_emit = true;
        let mut last_emit = Instant::now() - Duration::from_secs(1);

        'main: loop {
            let (msgs, had_events, had_render) = {
                let mut st = hub.mu.lock().unwrap();
                if st.commands.is_empty() && !st.mpv_events && !st.render_ready && !st.stopped && !needs_redraw {
                    let (guard, _) = hub.cv.wait_timeout(st, Duration::from_millis(16)).unwrap();
                    st = guard;
                }
                let cmds: Vec<ControlMsg> = st.commands.drain(..).collect();
                let ev = std::mem::take(&mut st.mpv_events);
                let rnd = std::mem::take(&mut st.render_ready);
                (cmds, ev, rnd)
            };

            // 1. Apply UI control messages.
            for msg in msgs {
                match msg {
                    ControlMsg::Stop => break 'main,
                    ControlMsg::SetRect { rect, scale } => {
                        let x = rect.x.round() as i32;
                        let y = rect.y.round() as i32;
                        let w = rect.width.round().max(0.0) as i32;
                        let h = rect.height.round().max(0.0) as i32;
                        let need_parent = surface.set_geometry(x, y, w, h, rect.visible, scale);
                        if need_parent {
                            queue_parent_redraw(&app);
                        }
                        if surface.is_mapped() {
                            needs_redraw = true;
                        }
                    }
                    ControlMsg::Action(act) => unsafe {
                        match act {
                            PlayerAction::Play => set_prop_flag(lib, mpv, "pause", false),
                            PlayerAction::Pause => set_prop_flag(lib, mpv, "pause", true),
                            PlayerAction::Seek { at } => {
                                if at.is_finite() {
                                    let target = at.max(0.0);
                                    abs_time = target;
                                    seeking = true;
                                    urgent_emit = true;
                                    mpv_cmd_async(lib, mpv, &["seek", &format!("{target:.3}"), "absolute", "exact"]);
                                }
                            }
                            PlayerAction::SetRate { rate: r } => {
                                let clamped = r.clamp(0.5, 2.0);
                                set_prop_f64(lib, mpv, "speed", clamped);
                            }
                            PlayerAction::SetVolume { volume: v } => {
                                let clamped = v.clamp(0.0, 1.0);
                                set_prop_f64(lib, mpv, "volume", clamped * 100.0);
                                set_prop_flag(lib, mpv, "mute", false);
                            }
                            PlayerAction::SetMute { muted: m } => {
                                set_prop_flag(lib, mpv, "mute", m);
                            }
                            PlayerAction::SetAudio { index } => {
                                desired_audio_ff_index = index;
                                if let Some(aid) = resolve_mpv_aid(&tracks, &probe.audio, index) {
                                    set_prop_i64(lib, mpv, "aid", aid);
                                }
                            }
                        }
                    },
                }
            }

            // 2. Drain mpv event queue.
            if had_events {
                loop {
                    let ev_ptr = unsafe { (lib.wait_event)(mpv, 0.0) };
                    if ev_ptr.is_null() {
                        break;
                    }
                    let ev = unsafe { &*ev_ptr };
                    match ev.event_id {
                        MPV_EVENT_NONE => break,
                        MPV_EVENT_SHUTDOWN => break 'main,
                        MPV_EVENT_LOG_MESSAGE => unsafe {
                            if !ev.data.is_null() {
                                let msg = &*(ev.data as *const MpvEventLogMessage);
                                let prefix = if msg.prefix.is_null() { "" } else { CStr::from_ptr(msg.prefix).to_str().unwrap_or("") };
                                let level = if msg.level.is_null() { "" } else { CStr::from_ptr(msg.level).to_str().unwrap_or("") };
                                let text = if msg.text.is_null() { "" } else { CStr::from_ptr(msg.text).to_str().unwrap_or("").trim() };
                                if !text.is_empty() {
                                    crate::logs::log("app", &format!("mpv [{level}] {prefix}: {text}"));
                                }
                            }
                        },
                        MPV_EVENT_FILE_LOADED => unsafe {
                            // Refresh track-list and align audio track by ff-index.
                            let raw = (lib.get_property_string)(mpv, c"track-list".as_ptr());
                            if !raw.is_null() {
                                if let Ok(s) = CStr::from_ptr(raw).to_str() {
                                    if let Ok(parsed) = serde_json::from_str::<Vec<MpvTrackEntry>>(s) {
                                        tracks = parsed;
                                        if let Some(aid) = resolve_mpv_aid(&tracks, &probe.audio, desired_audio_ff_index) {
                                            set_prop_i64(lib, mpv, "aid", aid);
                                        }
                                    }
                                }
                                (lib.free)(raw.cast());
                            }
                            paused_for_cache = false;
                            urgent_emit = true;
                            needs_redraw = true;
                        },
                        MPV_EVENT_PLAYBACK_RESTART => {
                            seeking = false;
                            urgent_emit = true;
                            needs_redraw = true;
                        }
                        MPV_EVENT_END_FILE => unsafe {
                            if !ev.data.is_null() {
                                let ef = &*(ev.data as *const MpvEventEndFile);
                                if ef.reason == MPV_END_FILE_REASON_ERROR {
                                    let err = CStr::from_ptr((lib.error_string)(ef.error)).to_string_lossy();
                                    crate::logs::log("app", &format!("mpv end-file error: {err}"));
                                    let _ = app.emit(
                                        "player:error",
                                        serde_json::json!({ "message": format!("Ошибка воспроизведения (mpv): {err}") }),
                                    );
                                }
                            }
                        },
                        MPV_EVENT_PROPERTY_CHANGE => unsafe {
                            if !ev.data.is_null() {
                                let prop = &*(ev.data as *const MpvEventProperty);
                                match ev.reply_userdata {
                                    PROP_TIME_POS if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() => {
                                        let v = *(prop.data as *const f64);
                                        if v.is_finite() {
                                            abs_time = v.max(0.0);
                                            state_dirty = true;
                                        }
                                    }
                                    PROP_CACHE_TIME if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() => {
                                        let v = *(prop.data as *const f64);
                                        if v.is_finite() {
                                            buffered_end = v.max(abs_time);
                                            state_dirty = true;
                                        }
                                    }
                                    PROP_PAUSE if prop.format == MPV_FORMAT_FLAG && !prop.data.is_null() => {
                                        paused = *(prop.data as *const c_int) != 0;
                                        urgent_emit = true;
                                    }
                                    PROP_PAUSED_FOR_CACHE if prop.format == MPV_FORMAT_FLAG && !prop.data.is_null() => {
                                        paused_for_cache = *(prop.data as *const c_int) != 0;
                                        urgent_emit = true;
                                    }
                                    PROP_SEEKING if prop.format == MPV_FORMAT_FLAG && !prop.data.is_null() => {
                                        seeking = *(prop.data as *const c_int) != 0;
                                        urgent_emit = true;
                                    }
                                    PROP_CORE_IDLE if prop.format == MPV_FORMAT_FLAG && !prop.data.is_null() => {
                                        core_idle = *(prop.data as *const c_int) != 0;
                                        urgent_emit = true;
                                    }
                                    PROP_SPEED if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() => {
                                        let v = *(prop.data as *const f64);
                                        if v.is_finite() {
                                            rate = v;
                                            urgent_emit = true;
                                        }
                                    }
                                    PROP_VOLUME if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() => {
                                        let v = *(prop.data as *const f64);
                                        if v.is_finite() {
                                            volume = (v / 100.0).clamp(0.0, 1.0);
                                            urgent_emit = true;
                                        }
                                    }
                                    PROP_MUTE if prop.format == MPV_FORMAT_FLAG && !prop.data.is_null() => {
                                        muted = *(prop.data as *const c_int) != 0;
                                        urgent_emit = true;
                                    }
                                    PROP_GAMMA => {
                                        obs_gamma = if prop.format == MPV_FORMAT_STRING && !prop.data.is_null() {
                                            let p = *(prop.data as *const *const c_char);
                                            if p.is_null() { None } else { CStr::from_ptr(p).to_str().ok().map(str::to_string) }
                                        } else {
                                            None
                                        };
                                        hdr_dirty = true;
                                    }
                                    PROP_SIG_PEAK => {
                                        obs_sig_peak = read_opt_f64(prop);
                                        hdr_dirty = true;
                                    }
                                    PROP_MAX_LUMA => {
                                        obs_max_luma = read_opt_f64(prop);
                                        hdr_dirty = true;
                                    }
                                    PROP_MIN_LUMA => {
                                        obs_min_luma = read_opt_f64(prop);
                                        hdr_dirty = true;
                                    }
                                    PROP_MAX_CLL => {
                                        obs_max_cll = read_opt_f64(prop);
                                        hdr_dirty = true;
                                    }
                                    PROP_MAX_FALL => {
                                        obs_max_fall = read_opt_f64(prop);
                                        hdr_dirty = true;
                                    }
                                    _ => {}
                                }
                            }
                        },
                        _ => {}
                    }
                }
            }

            // 3. Poll Wayland color-management feedback (e.g. monitor switched to HDR -> peak 1600).
            if surface.poll_events() {
                hdr_dirty = true;
            }

            // 4. Sync HDR/SDR state across libmpv, wp_color_management_v1, and HdrDisplayBridge.
            if hdr_dirty {
                hdr_dirty = false;
                let transfer = if obs_gamma.is_some() || obs_sig_peak.is_some() {
                    HdrTransfer::from_mpv_params(obs_gamma.as_deref(), obs_sig_peak)
                } else {
                    initial_transfer
                };
                let next_meta = HdrMetadata {
                    transfer,
                    min_luma: obs_min_luma,
                    max_luma: obs_max_luma,
                    max_cll: obs_max_cll,
                    max_fall: obs_max_fall,
                };
                let next_peak = resolve_hdr_target_peak(surface.compositor_hdr_peak, transfer);
                if next_meta != applied_meta || (transfer.is_hdr() && next_peak != applied_peak) {
                    unsafe { apply_mpv_color_props(lib, mpv, transfer, next_peak) };
                    surface.apply_hdr_metadata(next_meta);
                    hdr_display.set_content_hdr(transfer.is_hdr());
                    applied_meta = next_meta;
                    applied_peak = next_peak;
                    needs_redraw = true;
                    urgent_emit = true;
                }
            }

            // 5. Render video frame into Wayland EGL subsurface.
            if had_render || needs_redraw {
                let flags = unsafe { (lib.render_context_update)(rctx) };
                if (flags & MPV_RENDER_UPDATE_FRAME) != 0 || needs_redraw {
                    needs_redraw = false;
                    if surface.is_mapped() {
                        let (w, h) = surface.physical_size();
                        let mut fbo = MpvOpenglFbo {
                            fbo: 0,
                            w,
                            h,
                            internal_format: surface.gl_internal_format,
                        };
                        let mut flip_y: c_int = 1;
                        let mut depth: c_int = surface.bit_depth;
                        let mut block: c_int = 0;
                        let mut rparams = [
                            MpvRenderParam { kind: MPV_RENDER_PARAM_OPENGL_FBO, data: (&mut fbo as *mut MpvOpenglFbo).cast() },
                            MpvRenderParam { kind: MPV_RENDER_PARAM_FLIP_Y, data: (&mut flip_y as *mut c_int).cast() },
                            MpvRenderParam { kind: MPV_RENDER_PARAM_DEPTH, data: (&mut depth as *mut c_int).cast() },
                            MpvRenderParam { kind: MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME, data: (&mut block as *mut c_int).cast() },
                            MpvRenderParam { kind: MPV_RENDER_PARAM_INVALID, data: ptr::null_mut() },
                        ];
                        unsafe {
                            let _ = (lib.render_context_render)(rctx, rparams.as_mut_ptr());
                            surface.swap_buffers();
                            (lib.render_context_report_swap)(rctx);
                        }
                    } else {
                        // Hidden/unmapped: keep mpv A/V clock advancing without drawing.
                        let mut skip: c_int = 1;
                        let mut block: c_int = 0;
                        let mut rparams = [
                            MpvRenderParam { kind: MPV_RENDER_PARAM_SKIP_RENDERING, data: (&mut skip as *mut c_int).cast() },
                            MpvRenderParam { kind: MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME, data: (&mut block as *mut c_int).cast() },
                            MpvRenderParam { kind: MPV_RENDER_PARAM_INVALID, data: ptr::null_mut() },
                        ];
                        unsafe {
                            let _ = (lib.render_context_render)(rctx, rparams.as_mut_ptr());
                        }
                    }
                }
            }

            // 6. Emit throttled state updates to React UI.
            if urgent_emit || (state_dirty && last_emit.elapsed() >= Duration::from_millis(80)) {
                urgent_emit = false;
                state_dirty = false;
                last_emit = Instant::now();
                let playing = !paused && !core_idle;
                let buffering = paused_for_cache || seeking || (!paused && core_idle);
                let _ = app.emit(
                    "player:state",
                    NativePlayerState {
                        session_id: session_id.clone(),
                        abs_time,
                        buffered_end: buffered_end.max(abs_time),
                        playing,
                        buffering,
                        seeking,
                        rate,
                        volume,
                        muted,
                        hdr_mode: applied_meta.transfer.as_str(),
                    },
                );
            }
        }

        // Clean teardown: detach callbacks and free render context while EGL context is still current.
        unsafe {
            (lib.render_context_set_update_callback)(rctx, None, ptr::null_mut());
            (lib.set_wakeup_callback)(mpv, None, ptr::null_mut());
            (lib.render_context_free)(rctx);
            (lib.terminate_destroy)(mpv);
        }
        drop(surface);
        queue_parent_redraw(&app);
        hdr_display.set_session(false, false);
        crate::logs::log("app", &format!("mpv_player: closed session={session_id}"));
    }

    unsafe fn read_opt_f64(prop: &MpvEventProperty) -> Option<f64> {
        if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() {
            let v = *(prop.data as *const f64);
            if v.is_finite() { Some(v) } else { None }
        } else {
            None
        }
    }

    unsafe fn apply_mpv_color_props(lib: &MpvLib, mpv: *mut MpvHandle, transfer: HdrTransfer, peak: u32) {
        match transfer {
            HdrTransfer::Pq => {
                set_prop_str(lib, mpv, "target-prim", "bt.2020");
                set_prop_str(lib, mpv, "target-trc", "pq");
                set_prop_str(lib, mpv, "target-peak", &peak.to_string());
                set_prop_str(lib, mpv, "hdr-compute-peak", "no");
            }
            HdrTransfer::Hlg => {
                set_prop_str(lib, mpv, "target-prim", "bt.2020");
                set_prop_str(lib, mpv, "target-trc", "hlg");
                set_prop_str(lib, mpv, "target-peak", &peak.to_string());
                set_prop_str(lib, mpv, "hdr-compute-peak", "no");
            }
            HdrTransfer::Sdr => {
                set_prop_str(lib, mpv, "target-prim", "auto");
                set_prop_str(lib, mpv, "target-trc", "auto");
                set_prop_str(lib, mpv, "target-peak", "auto");
            }
        }
    }
    #[cfg(test)]
    pub(super) fn live_mpv_render_smoke_test() -> Result<()> {
        let lib = mpv_lib()?;
        unsafe {
            libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr());
        }
        crate::media::wayland_hdr::linux::with_live_surface_for_test(|surface| {
            let mpv = unsafe { (lib.create)() };
            if mpv.is_null() {
                return Err(anyhow!("mpv_create returned null"));
            }
            unsafe {
                set_opt(lib, mpv, "vo", "libmpv");
                set_opt(lib, mpv, "config", "no");
                set_opt(lib, mpv, "load-scripts", "no");
                set_opt(lib, mpv, "hwdec", "no");
                set_opt(lib, mpv, "fbo-format", "auto");
                set_opt(lib, mpv, "hdr-compute-peak", "no");
                apply_mpv_color_props(lib, mpv, HdrTransfer::Pq, 1600);
                let rc = (lib.initialize)(mpv);
                if rc < 0 {
                    let err = CStr::from_ptr((lib.error_string)(rc)).to_string_lossy().into_owned();
                    (lib.terminate_destroy)(mpv);
                    return Err(anyhow!("mpv_initialize: {err}"));
                }
            }
            let mut gl_init = MpvOpenglInitParams {
                get_proc_address,
                get_proc_address_ctx: (surface as *const WaylandHdrSurface) as *mut c_void,
            };
            let api_type = c"opengl";
            let mut create_params = [
                MpvRenderParam { kind: MPV_RENDER_PARAM_API_TYPE, data: api_type.as_ptr() as *mut c_void },
                MpvRenderParam { kind: MPV_RENDER_PARAM_OPENGL_INIT_PARAMS, data: (&mut gl_init as *mut MpvOpenglInitParams).cast() },
                MpvRenderParam { kind: MPV_RENDER_PARAM_WL_DISPLAY, data: surface.wl_display_ptr() },
                MpvRenderParam { kind: MPV_RENDER_PARAM_INVALID, data: ptr::null_mut() },
            ];
            let mut rctx: *mut MpvRenderContext = ptr::null_mut();
            let rc = unsafe { (lib.render_context_create)(&mut rctx, mpv, create_params.as_mut_ptr()) };
            if rc < 0 || rctx.is_null() {
                let err = unsafe { CStr::from_ptr((lib.error_string)(rc)).to_string_lossy().into_owned() };
                unsafe { (lib.terminate_destroy)(mpv) };
                return Err(anyhow!("mpv_render_context_create: {err}"));
            }
            let (w, h) = surface.physical_size();
            let mut fbo = MpvOpenglFbo { fbo: 0, w, h, internal_format: surface.gl_internal_format };
            let mut flip_y: c_int = 1;
            let mut depth: c_int = surface.bit_depth;
            let mut block: c_int = 0;
            let mut rparams = [
                MpvRenderParam { kind: MPV_RENDER_PARAM_OPENGL_FBO, data: (&mut fbo as *mut MpvOpenglFbo).cast() },
                MpvRenderParam { kind: MPV_RENDER_PARAM_FLIP_Y, data: (&mut flip_y as *mut c_int).cast() },
                MpvRenderParam { kind: MPV_RENDER_PARAM_DEPTH, data: (&mut depth as *mut c_int).cast() },
                MpvRenderParam { kind: MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME, data: (&mut block as *mut c_int).cast() },
                MpvRenderParam { kind: MPV_RENDER_PARAM_INVALID, data: ptr::null_mut() },
            ];
            let rrc = unsafe { (lib.render_context_render)(rctx, rparams.as_mut_ptr()) };
            assert!(rrc >= 0, "mpv_render_context_render failed: {rrc}");
            surface.swap_buffers();
            unsafe {
                (lib.render_context_report_swap)(rctx);
                apply_mpv_color_props(lib, mpv, HdrTransfer::Sdr, 100);
                (lib.render_context_free)(rctx);
                (lib.terminate_destroy)(mpv);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::probe::VideoInfo;

    fn make_probe(hdr: bool, dv_no_base: bool) -> Probe {
        Probe {
            duration: 120.0,
            video: VideoInfo {
                index: 0,
                codec: "hevc".into(),
                pix_fmt: if hdr { "yuv420p10le".into() } else { "yuv420p".into() },
                width: 3840,
                color_transfer: if hdr { "smpte2084".into() } else { "bt709".into() },
                hdr,
                dv_no_base,
            },
            audio: vec![
                AudioTrack { index: 1, codec: "ac3".into(), lang: Some("rus".into()), title: None, channels: 6 },
                AudioTrack { index: 3, codec: "eac3".into(), lang: Some("eng".into()), title: None, channels: 6 },
            ],
        }
    }

    #[test]
    fn backend_selection_uses_mpv_for_hdr_and_sdr_except_dv_profile5() {
        assert_eq!(select_video_backend(true, &make_probe(true, false)), VideoBackend::Mpv);
        assert_eq!(select_video_backend(true, &make_probe(false, false)), VideoBackend::Mpv);
        assert_eq!(select_video_backend(true, &make_probe(true, true)), VideoBackend::Mse);
        assert_eq!(select_video_backend(false, &make_probe(true, false)), VideoBackend::Mse);
        assert_eq!(select_video_backend(false, &make_probe(false, false)), VideoBackend::Mse);
    }

    #[test]
    fn audio_track_mapping_matches_ff_index_then_falls_back_to_position() {
        let p = make_probe(true, false);
        let tracks = vec![
            MpvTrackEntry { id: 1, kind: "video".into(), ff_index: Some(0) },
            MpvTrackEntry { id: 1, kind: "audio".into(), ff_index: Some(1) },
            MpvTrackEntry { id: 2, kind: "audio".into(), ff_index: Some(3) },
        ];
        assert_eq!(resolve_mpv_aid(&tracks, &p.audio, 3), Some(2));
        assert_eq!(resolve_mpv_aid(&tracks, &p.audio, 1), Some(1));
        // Before file loads (empty track-list), falls back to 1-based position in probe.audio.
        assert_eq!(resolve_mpv_aid(&[], &p.audio, 3), Some(2));
        assert_eq!(resolve_mpv_aid(&[], &p.audio, 99), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn live_libmpv_opengl_hdr_render_context_smoke() {
        if !probe_available() {
            return;
        }
        linux::live_mpv_render_smoke_test().expect("live libmpv OpenGL HDR render context smoke test");
    }
}
