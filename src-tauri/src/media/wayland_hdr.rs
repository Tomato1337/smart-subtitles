//! Native Linux Wayland video subsurface with 10-bit/FP16 EGL and `wp_color_management_v1`.
//!
//! Creates a desynchronized `wl_subsurface` placed strictly below the Tauri/GTK3 WebView's
//! `wl_surface` with an empty input region so all pointer/hover/keyboard events pass through
//! to the React UI transparently rendered on top.
//!
//! All Wayland, EGL, GL, and GDK-Wayland symbols are loaded dynamically at runtime via
//! `libloading` so Linux builds need zero extra compile-time `-devel` packages.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdrTransfer {
    Sdr,
    Pq,
    Hlg,
}

impl HdrTransfer {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sdr => "sdr",
            Self::Pq => "pq",
            Self::Hlg => "hlg",
        }
    }

    pub fn is_hdr(self) -> bool {
        !matches!(self, Self::Sdr)
    }

    pub fn from_ffprobe_transfer(ct: &str) -> Self {
        match ct {
            "smpte2084" => Self::Pq,
            "arib-std-b67" => Self::Hlg,
            _ => Self::Sdr,
        }
    }

    pub fn from_mpv_params(gamma: Option<&str>, sig_peak: Option<f64>) -> Self {
        match gamma.map(|g| g.to_ascii_lowercase()).as_deref() {
            Some("pq") => return Self::Pq,
            Some("hlg") => return Self::Hlg,
            _ => {}
        }
        if sig_peak.is_some_and(|p| p > 1.05) {
            Self::Pq
        } else {
            Self::Sdr
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdrMetadata {
    pub transfer: HdrTransfer,
    /// Minimum mastering luminance in cd/m² (nits), e.g. 0.005.
    pub min_luma: Option<f64>,
    /// Maximum mastering luminance in cd/m² (nits), e.g. 1000.0 or 4000.0.
    pub max_luma: Option<f64>,
    /// Maximum Content Light Level (MaxCLL) in nits.
    pub max_cll: Option<f64>,
    /// Maximum Frame-Average Light Level (MaxFALL) in nits.
    pub max_fall: Option<f64>,
}

impl Default for HdrMetadata {
    fn default() -> Self {
        Self {
            transfer: HdrTransfer::Sdr,
            min_luma: None,
            max_luma: None,
            max_cll: None,
            max_fall: None,
        }
    }
}

/// Protocol-safe values for `wp_image_description_creator_params_v1` that strictly obey the
/// Wayland `color-management-v1` validation invariants (preventing `invalid_luminance` errors).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SanitizedHdrLuminance {
    /// Minimum mastering luminance * 10000 (cd/m² * 10000).
    pub min_lum_10k: u32,
    /// Maximum mastering luminance (cd/m²).
    pub max_lum: u32,
    pub max_cll: Option<u32>,
    pub max_fall: Option<u32>,
}

/// Sanitizes mastering luminance, MaxCLL, and MaxFALL against `color-management-v1` rules:
/// - `max_lum > min_lum`
/// - `min_lum < max_cll <= max_lum`
/// - `min_lum < max_fall <= max_lum` and `max_fall <= max_cll` (when both are set).
pub fn sanitize_hdr_luminance(meta: HdrMetadata) -> SanitizedHdrLuminance {
    let min_nits = meta
        .min_luma
        .filter(|v| v.is_finite() && *v >= 0.0 && *v < 10.0)
        .unwrap_or(0.005);
    let min_lum_10k = (min_nits * 10_000.0).round().clamp(1.0, 50_000.0) as u32;

    let mut max_lum = meta
        .max_luma
        .filter(|v| v.is_finite() && *v >= 100.0 && *v <= 10_000.0)
        .unwrap_or(1000.0)
        .round() as u32;

    let min_whole_ceil = (min_lum_10k / 10_000) + 1;
    if max_lum <= min_whole_ceil {
        max_lum = 1000;
    }

    let max_cll = meta
        .max_cll
        .filter(|v| v.is_finite() && *v > min_nits && *v <= 10_000.0)
        .map(|v| v.round() as u32)
        .filter(|&c| c > min_whole_ceil && c <= max_lum);

    let max_fall = meta
        .max_fall
        .filter(|v| v.is_finite() && *v > min_nits && *v <= 10_000.0)
        .map(|v| v.round() as u32)
        .filter(|&f| f > min_whole_ceil && f <= max_lum)
        .filter(|&f| max_cll.is_none_or(|c| f <= c));

    SanitizedHdrLuminance { min_lum_10k, max_lum, max_cll, max_fall }
}

/// Computes `mpv` `target-peak` in nits from compositor feedback peak (if HDR-capable) or safe default.
pub fn resolve_hdr_target_peak(compositor_peak: Option<u32>, transfer: HdrTransfer) -> u32 {
    if let Some(p) = compositor_peak.filter(|&p| (300..=10_000).contains(&p)) {
        return p;
    }
    match transfer {
        HdrTransfer::Hlg => 1000,
        // Default 1600 preserves full highlight headroom on XDR/high-peak panels while the display
        // bridge transitions from SDR (100 nits) to HDR.
        _ => 1600,
    }
}

#[cfg(target_os = "linux")]
pub mod linux {
    use super::*;
    use anyhow::{anyhow, Result};
    use glib::object::{ObjectExt, ObjectType};
    use gtk::prelude::*;
    use libloading::Library;
    use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
    use std::ptr;
    use std::sync::OnceLock;

    // ─── Wayland C ABI ──────────────────────────────────────────────────────

    #[repr(C)]
    pub struct WlDisplay {
        _private: [u8; 0],
    }
    #[repr(C)]
    pub struct WlProxy {
        _private: [u8; 0],
    }
    #[repr(C)]
    pub struct WlEventQueue {
        _private: [u8; 0],
    }
    #[repr(C)]
    pub struct WlEglWindow {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct WlMessage {
        name: *const c_char,
        signature: *const c_char,
        types: *const *const WlInterface,
    }
    unsafe impl Sync for WlMessage {}

    #[repr(C)]
    pub struct WlInterface {
        pub(super) name: *const c_char,
        version: c_int,
        method_count: c_int,
        methods: *const WlMessage,
        event_count: c_int,
        events: *const WlMessage,
    }
    unsafe impl Sync for WlInterface {}

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub union WlArgument {
        pub i: i32,
        pub u: u32,
        pub f: i32,
        pub s: *const c_char,
        pub o: *mut c_void,
        pub n: u32,
        pub a: *mut c_void,
        pub h: i32,
    }

    const WL_MARSHAL_FLAG_DESTROY: u32 = 1;

    // Core Wayland opcodes (verified against /usr/include/wayland-client-protocol.h)
    const WL_DISPLAY_GET_REGISTRY: u32 = 1;
    const WL_REGISTRY_BIND: u32 = 0;
    const WL_COMPOSITOR_CREATE_SURFACE: u32 = 0;
    const WL_COMPOSITOR_CREATE_REGION: u32 = 1;
    const WL_SURFACE_DESTROY: u32 = 0;
    const WL_SURFACE_ATTACH: u32 = 1;
    const WL_SURFACE_SET_INPUT_REGION: u32 = 5;
    const WL_SURFACE_COMMIT: u32 = 6;
    const WL_SURFACE_SET_BUFFER_SCALE: u32 = 8;
    const WL_REGION_DESTROY: u32 = 0;
    const WL_SUBCOMPOSITOR_DESTROY: u32 = 0;
    const WL_SUBCOMPOSITOR_GET_SUBSURFACE: u32 = 1;
    const WL_SUBSURFACE_DESTROY: u32 = 0;
    const WL_SUBSURFACE_SET_POSITION: u32 = 1;
    const WL_SUBSURFACE_PLACE_BELOW: u32 = 3;
    const WL_SUBSURFACE_SET_DESYNC: u32 = 5;

    // wp_viewporter / wp_viewport opcodes (verified against viewporter.xml)
    const WP_VIEWPORTER_DESTROY: u32 = 0;
    const WP_VIEWPORTER_GET_VIEWPORT: u32 = 1;
    const WP_VIEWPORT_DESTROY: u32 = 0;
    const WP_VIEWPORT_SET_DESTINATION: u32 = 2;

    // wp_color_management_v1 opcodes & enums (verified against color-management-v1.xml)
    const WP_CM_DESTROY: u32 = 0;
    const WP_CM_GET_SURFACE: u32 = 2;
    const WP_CM_GET_SURFACE_FEEDBACK: u32 = 3;
    const WP_CM_CREATE_PARAMETRIC_CREATOR: u32 = 5;

    const WP_CM_SURFACE_DESTROY: u32 = 0;
    const WP_CM_SURFACE_SET_IMAGE_DESCRIPTION: u32 = 1;
    const WP_CM_SURFACE_UNSET_IMAGE_DESCRIPTION: u32 = 2;

    const WP_CM_FEEDBACK_DESTROY: u32 = 0;
    const WP_CM_FEEDBACK_GET_PREFERRED_PARAMETRIC: u32 = 2;

    const WP_CM_PARAMS_CREATE: u32 = 0;
    const WP_CM_PARAMS_SET_TF_NAMED: u32 = 1;
    const WP_CM_PARAMS_SET_PRIMARIES_NAMED: u32 = 3;
    const WP_CM_PARAMS_SET_MASTERING_LUMINANCE: u32 = 7;
    const WP_CM_PARAMS_SET_MAX_CLL: u32 = 8;
    const WP_CM_PARAMS_SET_MAX_FALL: u32 = 9;

    const WP_IMG_DESC_DESTROY: u32 = 0;
    const WP_IMG_DESC_GET_INFORMATION: u32 = 1;

    const WP_CM_INTENT_PERCEPTUAL: u32 = 0;
    const WP_CM_FEATURE_PARAMETRIC: u32 = 1;
    const WP_CM_FEATURE_SET_MASTERING_DISPLAY_PRIMARIES: u32 = 5;
    const WP_CM_PRIMARIES_BT2020: u32 = 6;
    const WP_CM_TF_ST2084_PQ: u32 = 11;
    const WP_CM_TF_HLG: u32 = 13;

    // ─── EGL / GL constants ─────────────────────────────────────────────────

    type EglDisplay = *mut c_void;
    type EglConfig = *mut c_void;
    type EglContext = *mut c_void;
    type EglSurface = *mut c_void;
    type EglInt = i32;
    type EglEnum = u32;
    type EglBoolean = u32;

    const EGL_FALSE: EglBoolean = 0;
    const EGL_NO_DISPLAY: EglDisplay = ptr::null_mut();
    const EGL_NO_CONTEXT: EglContext = ptr::null_mut();
    const EGL_NO_SURFACE: EglSurface = ptr::null_mut();
    const EGL_NONE: EglInt = 0x3038;
    const EGL_ALPHA_SIZE: EglInt = 0x3021;
    const EGL_BLUE_SIZE: EglInt = 0x3022;
    const EGL_GREEN_SIZE: EglInt = 0x3023;
    const EGL_RED_SIZE: EglInt = 0x3024;
    const EGL_SURFACE_TYPE: EglInt = 0x3033;
    const EGL_WINDOW_BIT: EglInt = 0x0004;
    const EGL_RENDERABLE_TYPE: EglInt = 0x3040;
    const EGL_OPENGL_BIT: EglInt = 0x0008;
    const EGL_OPENGL_ES2_BIT: EglInt = 0x0004;
    const EGL_OPENGL_API: EglEnum = 0x30A2;
    const EGL_OPENGL_ES_API: EglEnum = 0x30A0;
    const EGL_CONTEXT_MAJOR_VERSION: EglInt = 0x3098;
    const EGL_CONTEXT_MINOR_VERSION: EglInt = 0x30FB;
    const EGL_CONTEXT_OPENGL_PROFILE_MASK: EglInt = 0x30FD;
    const EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT: EglInt = 0x00000001;
    const EGL_COLOR_COMPONENT_TYPE_EXT: EglInt = 0x3339;
    const EGL_COLOR_COMPONENT_TYPE_FIXED_EXT: EglInt = 0x333A;
    const EGL_COLOR_COMPONENT_TYPE_FLOAT_EXT: EglInt = 0x333B;
    const EGL_PLATFORM_WAYLAND_KHR: EglEnum = 0x31D8;

    pub const GL_RGBA8: c_int = 0x8058;
    pub const GL_RGB10_A2: c_int = 0x8059;
    pub const GL_RGBA16F: c_int = 0x881A;
    const GL_COLOR_BUFFER_BIT: c_uint = 0x0000_4000;

    // ─── Dynamically Loaded Libraries ───────────────────────────────────────

    struct GdkWaylandFns {
        _lib: Library,
        display_get_wl_display: unsafe extern "C" fn(*mut c_void) -> *mut WlDisplay,
        window_get_wl_surface: unsafe extern "C" fn(*mut c_void) -> *mut WlProxy,
    }
    unsafe impl Send for GdkWaylandFns {}
    unsafe impl Sync for GdkWaylandFns {}

    fn gdk_wayland_fns() -> Result<&'static GdkWaylandFns> {
        static CELL: OnceLock<Result<GdkWaylandFns, String>> = OnceLock::new();
        CELL.get_or_init(|| unsafe {
            let lib = Library::new("libgdk-3.so.0").map_err(|e| format!("libgdk-3.so.0: {e}"))?;
            let display_get_wl_display = *lib
                .get::<unsafe extern "C" fn(*mut c_void) -> *mut WlDisplay>(b"gdk_wayland_display_get_wl_display\0")
                .map_err(|e| format!("gdk_wayland_display_get_wl_display: {e}"))?;
            let window_get_wl_surface = *lib
                .get::<unsafe extern "C" fn(*mut c_void) -> *mut WlProxy>(b"gdk_wayland_window_get_wl_surface\0")
                .map_err(|e| format!("gdk_wayland_window_get_wl_surface: {e}"))?;
            Ok(GdkWaylandFns { _lib: lib, display_get_wl_display, window_get_wl_surface })
        })
        .as_ref()
        .map_err(|e| anyhow!("{e}"))
    }

    struct WaylandLibs {
        _wl_client: Library,
        _wl_egl: Library,
        _egl: Library,
        gl: Option<Library>,
        // libwayland-client
        wl_display_create_queue: unsafe extern "C" fn(*mut WlDisplay) -> *mut WlEventQueue,
        wl_event_queue_destroy: unsafe extern "C" fn(*mut WlEventQueue),
        wl_display_roundtrip_queue: unsafe extern "C" fn(*mut WlDisplay, *mut WlEventQueue) -> c_int,
        wl_display_dispatch_queue_pending: unsafe extern "C" fn(*mut WlDisplay, *mut WlEventQueue) -> c_int,
        wl_display_flush: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
        wl_proxy_create_wrapper: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        wl_proxy_wrapper_destroy: unsafe extern "C" fn(*mut c_void),
        wl_proxy_set_queue: unsafe extern "C" fn(*mut WlProxy, *mut WlEventQueue),
        wl_proxy_add_listener: unsafe extern "C" fn(*mut WlProxy, *const *const c_void, *mut c_void) -> c_int,
        wl_proxy_destroy: unsafe extern "C" fn(*mut WlProxy),
        wl_proxy_get_version: unsafe extern "C" fn(*mut WlProxy) -> u32,
        wl_proxy_marshal_array_flags: unsafe extern "C" fn(
            *mut WlProxy,
            u32,
            *const WlInterface,
            u32,
            u32,
            *mut WlArgument,
        ) -> *mut WlProxy,
        // Core interfaces from libwayland-client
        wl_registry_interface: *const WlInterface,
        wl_compositor_interface: *const WlInterface,
        wl_surface_interface: *const WlInterface,
        wl_region_interface: *const WlInterface,
        wl_subcompositor_interface: *const WlInterface,
        wl_subsurface_interface: *const WlInterface,
        wl_output_interface: *const WlInterface,
        // libwayland-egl
        wl_egl_window_create: unsafe extern "C" fn(*mut WlProxy, c_int, c_int) -> *mut WlEglWindow,
        wl_egl_window_destroy: unsafe extern "C" fn(*mut WlEglWindow),
        wl_egl_window_resize: unsafe extern "C" fn(*mut WlEglWindow, c_int, c_int, c_int, c_int),
        // libEGL
        egl_get_display: unsafe extern "C" fn(*mut c_void) -> EglDisplay,
        egl_get_platform_display: Option<unsafe extern "C" fn(EglEnum, *mut c_void, *const isize) -> EglDisplay>,
        egl_initialize: unsafe extern "C" fn(EglDisplay, *mut EglInt, *mut EglInt) -> EglBoolean,
        egl_bind_api: unsafe extern "C" fn(EglEnum) -> EglBoolean,
        egl_choose_config: unsafe extern "C" fn(EglDisplay, *const EglInt, *mut EglConfig, EglInt, *mut EglInt) -> EglBoolean,
        egl_create_context: unsafe extern "C" fn(EglDisplay, EglConfig, EglContext, *const EglInt) -> EglContext,
        egl_destroy_context: unsafe extern "C" fn(EglDisplay, EglContext) -> EglBoolean,
        egl_create_window_surface: unsafe extern "C" fn(EglDisplay, EglConfig, *mut c_void, *const EglInt) -> EglSurface,
        egl_destroy_surface: unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBoolean,
        egl_make_current: unsafe extern "C" fn(EglDisplay, EglSurface, EglSurface, EglContext) -> EglBoolean,
        egl_swap_buffers: unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBoolean,
        egl_swap_interval: unsafe extern "C" fn(EglDisplay, EglInt) -> EglBoolean,
        egl_get_proc_address: unsafe extern "C" fn(*const c_char) -> *mut c_void,
        egl_get_error: unsafe extern "C" fn() -> EglInt,
    }
    unsafe impl Send for WaylandLibs {}
    unsafe impl Sync for WaylandLibs {}

    fn libs() -> Result<&'static WaylandLibs> {
        static CELL: OnceLock<Result<WaylandLibs, String>> = OnceLock::new();
        CELL.get_or_init(|| unsafe {
            let wl_client = Library::new("libwayland-client.so.0")
                .map_err(|e| format!("libwayland-client.so.0: {e}"))?;
            let wl_egl = Library::new("libwayland-egl.so.1")
                .map_err(|e| format!("libwayland-egl.so.1: {e}"))?;
            let egl = Library::new("libEGL.so.1")
                .map_err(|e| format!("libEGL.so.1: {e}"))?;
            let gl = Library::new("libGL.so.1")
                .or_else(|_| Library::new("libOpenGL.so.0"))
                .ok();

            macro_rules! sym {
                ($lib:expr, $name:literal, $ty:ty) => {
                    *$lib.get::<$ty>($name).map_err(|e| format!("{}: {e}", String::from_utf8_lossy($name)))?
                };
            }
            // In libloading, `Symbol<*const WlInterface>` holds the raw dlsym address directly
            // (reinterpreting the symbol address as `*const WlInterface`, not dereferencing it).
            macro_rules! iface {
                ($lib:expr, $name:literal) => {
                    *$lib
                        .get::<*const WlInterface>($name)
                        .map_err(|e| format!("{}: {e}", String::from_utf8_lossy($name)))?
                };
            }

            Ok(WaylandLibs {
                wl_display_create_queue: sym!(wl_client, b"wl_display_create_queue\0", _),
                wl_event_queue_destroy: sym!(wl_client, b"wl_event_queue_destroy\0", _),
                wl_display_roundtrip_queue: sym!(wl_client, b"wl_display_roundtrip_queue\0", _),
                wl_display_dispatch_queue_pending: sym!(wl_client, b"wl_display_dispatch_queue_pending\0", _),
                wl_display_flush: sym!(wl_client, b"wl_display_flush\0", _),
                wl_proxy_create_wrapper: sym!(wl_client, b"wl_proxy_create_wrapper\0", _),
                wl_proxy_wrapper_destroy: sym!(wl_client, b"wl_proxy_wrapper_destroy\0", _),
                wl_proxy_set_queue: sym!(wl_client, b"wl_proxy_set_queue\0", _),
                wl_proxy_add_listener: sym!(wl_client, b"wl_proxy_add_listener\0", _),
                wl_proxy_destroy: sym!(wl_client, b"wl_proxy_destroy\0", _),
                wl_proxy_get_version: sym!(wl_client, b"wl_proxy_get_version\0", _),
                wl_proxy_marshal_array_flags: sym!(wl_client, b"wl_proxy_marshal_array_flags\0", _),
                wl_registry_interface: iface!(wl_client, b"wl_registry_interface\0"),
                wl_compositor_interface: iface!(wl_client, b"wl_compositor_interface\0"),
                wl_surface_interface: iface!(wl_client, b"wl_surface_interface\0"),
                wl_region_interface: iface!(wl_client, b"wl_region_interface\0"),
                wl_subcompositor_interface: iface!(wl_client, b"wl_subcompositor_interface\0"),
                wl_subsurface_interface: iface!(wl_client, b"wl_subsurface_interface\0"),
                wl_output_interface: iface!(wl_client, b"wl_output_interface\0"),
                wl_egl_window_create: sym!(wl_egl, b"wl_egl_window_create\0", _),
                wl_egl_window_destroy: sym!(wl_egl, b"wl_egl_window_destroy\0", _),
                wl_egl_window_resize: sym!(wl_egl, b"wl_egl_window_resize\0", _),
                egl_get_display: sym!(egl, b"eglGetDisplay\0", _),
                egl_get_platform_display: egl.get(b"eglGetPlatformDisplay\0").ok().map(|s| *s),
                egl_initialize: sym!(egl, b"eglInitialize\0", _),
                egl_bind_api: sym!(egl, b"eglBindAPI\0", _),
                egl_choose_config: sym!(egl, b"eglChooseConfig\0", _),
                egl_create_context: sym!(egl, b"eglCreateContext\0", _),
                egl_destroy_context: sym!(egl, b"eglDestroyContext\0", _),
                egl_create_window_surface: sym!(egl, b"eglCreateWindowSurface\0", _),
                egl_destroy_surface: sym!(egl, b"eglDestroySurface\0", _),
                egl_make_current: sym!(egl, b"eglMakeCurrent\0", _),
                egl_swap_buffers: sym!(egl, b"eglSwapBuffers\0", _),
                egl_swap_interval: sym!(egl, b"eglSwapInterval\0", _),
                egl_get_proc_address: sym!(egl, b"eglGetProcAddress\0", _),
                egl_get_error: sym!(egl, b"eglGetError\0", _),
                _wl_client: wl_client,
                _wl_egl: wl_egl,
                _egl: egl,
                gl,
            })
        })
        .as_ref()
        .map_err(|e| anyhow!("{e}"))
    }

    // ─── Custom Wayland Protocol Interface Tables (wp_viewporter & wp_color_management_v1) ───

    struct ExtensionInterfaces {
        wp_viewporter: *const WlInterface,
        wp_viewport: *const WlInterface,
        wp_color_manager_v1: *const WlInterface,
        wp_color_management_surface_v1: *const WlInterface,
        wp_color_management_surface_feedback_v1: *const WlInterface,
        wp_image_description_creator_params_v1: *const WlInterface,
        wp_image_description_v1: *const WlInterface,
        wp_image_description_info_v1: *const WlInterface,
    }
    unsafe impl Send for ExtensionInterfaces {}
    unsafe impl Sync for ExtensionInterfaces {}

    fn ext_ifaces(l: &'static WaylandLibs) -> &'static ExtensionInterfaces {
        static CELL: OnceLock<ExtensionInterfaces> = OnceLock::new();
        CELL.get_or_init(|| {
            let null_types: &'static [*const WlInterface] = Box::leak(Box::new([ptr::null(); 8]));

            // --- wp_viewporter / wp_viewport ---
            let wp_viewport_reqs: &'static [WlMessage] = Box::leak(Box::new([
                WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"set_source".as_ptr(), signature: c"ffff".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"set_destination".as_ptr(), signature: c"ii".as_ptr(), types: null_types.as_ptr() },
            ]));
            let wp_viewport: *const WlInterface = Box::leak(Box::new(WlInterface {
                name: c"wp_viewport".as_ptr(),
                version: 1,
                method_count: wp_viewport_reqs.len() as c_int,
                methods: wp_viewport_reqs.as_ptr(),
                event_count: 0,
                events: ptr::null(),
            }));
            let vp_get_types: &'static [*const WlInterface] = Box::leak(Box::new([wp_viewport, l.wl_surface_interface]));
            let wp_viewporter_reqs: &'static [WlMessage] = Box::leak(Box::new([
                WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"get_viewport".as_ptr(), signature: c"no".as_ptr(), types: vp_get_types.as_ptr() },
            ]));
            let wp_viewporter: *const WlInterface = Box::leak(Box::new(WlInterface {
                name: c"wp_viewporter".as_ptr(),
                version: 1,
                method_count: wp_viewporter_reqs.len() as c_int,
                methods: wp_viewporter_reqs.as_ptr(),
                event_count: 0,
                events: ptr::null(),
            }));

            // --- wp_color_management_v1 ---
            let info_events: &'static [WlMessage] = Box::leak(Box::new([
                WlMessage { name: c"done".as_ptr(), signature: c"".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"icc_file".as_ptr(), signature: c"hu".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"primaries".as_ptr(), signature: c"iiiiiiii".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"primaries_named".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"tf_power".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"tf_named".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"luminances".as_ptr(), signature: c"uuu".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"target_primaries".as_ptr(), signature: c"iiiiiiii".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"target_luminance".as_ptr(), signature: c"uu".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"target_max_cll".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"target_max_fall".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
            ]));
            let wp_img_info: *const WlInterface = Box::leak(Box::new(WlInterface {
                name: c"wp_image_description_info_v1".as_ptr(),
                version: 1,
                method_count: 0,
                methods: ptr::null(),
                event_count: info_events.len() as c_int,
                events: info_events.as_ptr(),
            }));

            let img_desc_info_types: &'static [*const WlInterface] = Box::leak(Box::new([wp_img_info]));
            let img_desc_reqs: &'static [WlMessage] = Box::leak(Box::new([
                WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"get_information".as_ptr(), signature: c"n".as_ptr(), types: img_desc_info_types.as_ptr() },
            ]));
            let img_desc_events: &'static [WlMessage] = Box::leak(Box::new([
                WlMessage { name: c"failed".as_ptr(), signature: c"us".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"ready".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
            ]));
            let wp_img_desc: *const WlInterface = Box::leak(Box::new(WlInterface {
                name: c"wp_image_description_v1".as_ptr(),
                version: 1,
                method_count: img_desc_reqs.len() as c_int,
                methods: img_desc_reqs.as_ptr(),
                event_count: img_desc_events.len() as c_int,
                events: img_desc_events.as_ptr(),
            }));

            let img_desc_new_types: &'static [*const WlInterface] = Box::leak(Box::new([wp_img_desc]));
            let img_desc_ou_types: &'static [*const WlInterface] = Box::leak(Box::new([wp_img_desc, ptr::null()]));

            let params_reqs: &'static [WlMessage] = Box::leak(Box::new([
                WlMessage { name: c"create".as_ptr(), signature: c"n".as_ptr(), types: img_desc_new_types.as_ptr() },
                WlMessage { name: c"set_tf_named".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"set_tf_power".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"set_primaries_named".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"set_primaries".as_ptr(), signature: c"iiiiiiii".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"set_luminances".as_ptr(), signature: c"uuu".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"set_mastering_display_primaries".as_ptr(), signature: c"iiiiiiii".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"set_mastering_luminance".as_ptr(), signature: c"uu".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"set_max_cll".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"set_max_fall".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
            ]));
            let wp_params: *const WlInterface = Box::leak(Box::new(WlInterface {
                name: c"wp_image_description_creator_params_v1".as_ptr(),
                version: 1,
                method_count: params_reqs.len() as c_int,
                methods: params_reqs.as_ptr(),
                event_count: 0,
                events: ptr::null(),
            }));

            let icc_reqs: &'static [WlMessage] = Box::leak(Box::new([
                WlMessage { name: c"create".as_ptr(), signature: c"n".as_ptr(), types: img_desc_new_types.as_ptr() },
                WlMessage { name: c"set_icc_file".as_ptr(), signature: c"huu".as_ptr(), types: null_types.as_ptr() },
            ]));
            let wp_icc: *const WlInterface = Box::leak(Box::new(WlInterface {
                name: c"wp_image_description_creator_icc_v1".as_ptr(),
                version: 1,
                method_count: icc_reqs.len() as c_int,
                methods: icc_reqs.as_ptr(),
                event_count: 0,
                events: ptr::null(),
            }));

            let cm_output_reqs: &'static [WlMessage] = Box::leak(Box::new([
                WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"get_image_description".as_ptr(), signature: c"n".as_ptr(), types: img_desc_new_types.as_ptr() },
            ]));
            let cm_output_events: &'static [WlMessage] = Box::leak(Box::new([
                WlMessage { name: c"image_description_changed".as_ptr(), signature: c"".as_ptr(), types: null_types.as_ptr() },
            ]));
            let wp_cm_output: *const WlInterface = Box::leak(Box::new(WlInterface {
                name: c"wp_color_management_output_v1".as_ptr(),
                version: 1,
                method_count: cm_output_reqs.len() as c_int,
                methods: cm_output_reqs.as_ptr(),
                event_count: cm_output_events.len() as c_int,
                events: cm_output_events.as_ptr(),
            }));

            let cm_surf_reqs: &'static [WlMessage] = Box::leak(Box::new([
                WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"set_image_description".as_ptr(), signature: c"ou".as_ptr(), types: img_desc_ou_types.as_ptr() },
                WlMessage { name: c"unset_image_description".as_ptr(), signature: c"".as_ptr(), types: null_types.as_ptr() },
            ]));
            let wp_cm_surface: *const WlInterface = Box::leak(Box::new(WlInterface {
                name: c"wp_color_management_surface_v1".as_ptr(),
                version: 1,
                method_count: cm_surf_reqs.len() as c_int,
                methods: cm_surf_reqs.as_ptr(),
                event_count: 0,
                events: ptr::null(),
            }));

            let cm_fb_reqs: &'static [WlMessage] = Box::leak(Box::new([
                WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"get_preferred".as_ptr(), signature: c"n".as_ptr(), types: img_desc_new_types.as_ptr() },
                WlMessage { name: c"get_preferred_parametric".as_ptr(), signature: c"n".as_ptr(), types: img_desc_new_types.as_ptr() },
            ]));
            let cm_fb_events: &'static [WlMessage] = Box::leak(Box::new([
                WlMessage { name: c"preferred_changed".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
            ]));
            let wp_cm_feedback: *const WlInterface = Box::leak(Box::new(WlInterface {
                name: c"wp_color_management_surface_feedback_v1".as_ptr(),
                version: 1,
                method_count: cm_fb_reqs.len() as c_int,
                methods: cm_fb_reqs.as_ptr(),
                event_count: cm_fb_events.len() as c_int,
                events: cm_fb_events.as_ptr(),
            }));

            let cm_get_out_types: &'static [*const WlInterface] = Box::leak(Box::new([wp_cm_output, l.wl_output_interface]));
            let cm_get_surf_types: &'static [*const WlInterface] = Box::leak(Box::new([wp_cm_surface, l.wl_surface_interface]));
            let cm_get_fb_types: &'static [*const WlInterface] = Box::leak(Box::new([wp_cm_feedback, l.wl_surface_interface]));
            let cm_icc_types: &'static [*const WlInterface] = Box::leak(Box::new([wp_icc]));
            let cm_params_types: &'static [*const WlInterface] = Box::leak(Box::new([wp_params]));
            let cm_reqs: &'static [WlMessage] = Box::leak(Box::new([
                WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"get_output".as_ptr(), signature: c"no".as_ptr(), types: cm_get_out_types.as_ptr() },
                WlMessage { name: c"get_surface".as_ptr(), signature: c"no".as_ptr(), types: cm_get_surf_types.as_ptr() },
                WlMessage { name: c"get_surface_feedback".as_ptr(), signature: c"no".as_ptr(), types: cm_get_fb_types.as_ptr() },
                WlMessage { name: c"create_icc_creator".as_ptr(), signature: c"n".as_ptr(), types: cm_icc_types.as_ptr() },
                WlMessage { name: c"create_parametric_creator".as_ptr(), signature: c"n".as_ptr(), types: cm_params_types.as_ptr() },
                WlMessage { name: c"create_windows_scrgb".as_ptr(), signature: c"n".as_ptr(), types: img_desc_new_types.as_ptr() },
            ]));
            let cm_events: &'static [WlMessage] = Box::leak(Box::new([
                WlMessage { name: c"supported_intent".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"supported_feature".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"supported_tf_named".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"supported_primaries_named".as_ptr(), signature: c"u".as_ptr(), types: null_types.as_ptr() },
                WlMessage { name: c"done".as_ptr(), signature: c"".as_ptr(), types: null_types.as_ptr() },
            ]));
            let wp_cm: *const WlInterface = Box::leak(Box::new(WlInterface {
                name: c"wp_color_manager_v1".as_ptr(),
                version: 1,
                method_count: cm_reqs.len() as c_int,
                methods: cm_reqs.as_ptr(),
                event_count: cm_events.len() as c_int,
                events: cm_events.as_ptr(),
            }));

            ExtensionInterfaces {
                wp_viewporter,
                wp_viewport,
                wp_color_manager_v1: wp_cm,
                wp_color_management_surface_v1: wp_cm_surface,
                wp_color_management_surface_feedback_v1: wp_cm_feedback,
                wp_image_description_creator_params_v1: wp_params,
                wp_image_description_v1: wp_img_desc,
                wp_image_description_info_v1: wp_img_info,
            }
        })
    }

    // ─── GTK Wayland Host Extraction (GTK main thread only) ─────────────────

    #[derive(Clone, Copy)]
    pub struct HostWaylandHandles {
        pub wl_display: usize,
        pub parent_wl_surface: usize,
        pub offset_x: i32,
        pub offset_y: i32,
        pub scale_factor: i32,
    }

    /// Checks whether the current process is running under Wayland (fast check for startup).
    pub fn is_wayland_env() -> bool {
        if let Ok(b) = std::env::var("GDK_BACKEND") {
            if b.eq_ignore_ascii_case("x11") {
                return false;
            }
        }
        std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
    }

    /// Extracts GTK3's Wayland display and parent surface handles. Must run on the GTK main thread.
    pub fn extract_host_handles(gtk_win: &gtk::ApplicationWindow) -> Result<HostWaylandHandles> {
        let gdk_win = gtk_win.window().ok_or_else(|| anyhow!("GTK window not realized"))?;
        let gdk_display = gdk_win.display();
        if gdk_display.type_().name() != "GdkWaylandDisplay" {
            return Err(anyhow!("GDK backend is {}, not Wayland", gdk_display.type_().name()));
        }
        let gdk_fns = gdk_wayland_fns()?;
        let dpy_ptr: *mut c_void = gdk_display.as_ptr() as *mut c_void;
        let win_ptr: *mut c_void = gdk_win.as_ptr() as *mut c_void;
        let wl_display = unsafe { (gdk_fns.display_get_wl_display)(dpy_ptr) };
        let parent_wl_surface = unsafe { (gdk_fns.window_get_wl_surface)(win_ptr) };
        if wl_display.is_null() || parent_wl_surface.is_null() {
            return Err(anyhow!("gdk_wayland returned null wl_display or wl_surface"));
        }
        let (offset_x, offset_y) = gtk_win
            .child()
            .and_then(|c| c.translate_coordinates(gtk_win, 0, 0))
            .unwrap_or((0, 0));
        let scale_factor = gtk_win.scale_factor().max(1);
        Ok(HostWaylandHandles {
            wl_display: wl_display as usize,
            parent_wl_surface: parent_wl_surface as usize,
            offset_x,
            offset_y,
            scale_factor,
        })
    }

    // ─── Wayland Listener States ────────────────────────────────────────────

    #[derive(Default)]
    struct RegistryState {
        compositor: Option<(u32, u32)>,
        subcompositor: Option<(u32, u32)>,
        viewporter: Option<(u32, u32)>,
        color_manager: Option<(u32, u32)>,
    }

    #[repr(C)]
    struct WlRegistryListener {
        global: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32, *const c_char, u32),
        global_remove: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32),
    }

    unsafe extern "C" fn on_registry_global(
        data: *mut c_void,
        _reg: *mut WlProxy,
        name: u32,
        interface: *const c_char,
        version: u32,
    ) {
        let st = &mut *(data as *mut RegistryState);
        let Ok(iface) = CStr::from_ptr(interface).to_str() else { return };
        match iface {
            "wl_compositor" => st.compositor = Some((name, version)),
            "wl_subcompositor" => st.subcompositor = Some((name, version)),
            "wp_viewporter" => st.viewporter = Some((name, version)),
            "wp_color_manager_v1" => st.color_manager = Some((name, version)),
            _ => {}
        }
    }

    unsafe extern "C" fn on_registry_global_remove(_: *mut c_void, _: *mut WlProxy, _: u32) {}

    #[derive(Default, Clone)]
    pub struct ColorManagerCaps {
        pub perceptual: bool,
        pub parametric: bool,
        pub mastering_primaries: bool,
        pub tf_pq: bool,
        pub tf_hlg: bool,
        pub prim_bt2020: bool,
    }

    #[repr(C)]
    struct ColorManagerListener {
        supported_intent: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32),
        supported_feature: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32),
        supported_tf_named: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32),
        supported_primaries_named: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32),
        done: unsafe extern "C" fn(*mut c_void, *mut WlProxy),
    }

    unsafe extern "C" fn on_cm_intent(data: *mut c_void, _: *mut WlProxy, intent: u32) {
        let caps = &mut *(data as *mut ColorManagerCaps);
        if intent == WP_CM_INTENT_PERCEPTUAL {
            caps.perceptual = true;
        }
    }
    unsafe extern "C" fn on_cm_feature(data: *mut c_void, _: *mut WlProxy, feat: u32) {
        let caps = &mut *(data as *mut ColorManagerCaps);
        match feat {
            WP_CM_FEATURE_PARAMETRIC => caps.parametric = true,
            WP_CM_FEATURE_SET_MASTERING_DISPLAY_PRIMARIES => caps.mastering_primaries = true,
            _ => {}
        }
    }
    unsafe extern "C" fn on_cm_tf(data: *mut c_void, _: *mut WlProxy, tf: u32) {
        let caps = &mut *(data as *mut ColorManagerCaps);
        match tf {
            WP_CM_TF_ST2084_PQ => caps.tf_pq = true,
            WP_CM_TF_HLG => caps.tf_hlg = true,
            _ => {}
        }
    }
    unsafe extern "C" fn on_cm_prim(data: *mut c_void, _: *mut WlProxy, prim: u32) {
        let caps = &mut *(data as *mut ColorManagerCaps);
        if prim == WP_CM_PRIMARIES_BT2020 {
            caps.prim_bt2020 = true;
        }
    }
    unsafe extern "C" fn on_cm_done(_: *mut c_void, _: *mut WlProxy) {}

    #[derive(Default)]
    struct ImageDescWait {
        ready: bool,
        failed: bool,
    }

    #[repr(C)]
    struct ImageDescListener {
        failed: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32, *const c_char),
        ready: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32),
    }

    unsafe extern "C" fn on_img_desc_failed(data: *mut c_void, _: *mut WlProxy, cause: u32, msg: *const c_char) {
        let w = &mut *(data as *mut ImageDescWait);
        w.failed = true;
        let text = if msg.is_null() { "" } else { CStr::from_ptr(msg).to_str().unwrap_or("") };
        crate::logs::log("app", &format!("wayland_hdr: wp_image_description_v1 failed cause={cause} msg={text}"));
    }
    unsafe extern "C" fn on_img_desc_ready(data: *mut c_void, _: *mut WlProxy, _identity: u32) {
        let w = &mut *(data as *mut ImageDescWait);
        w.ready = true;
    }

    #[derive(Default)]
    struct FeedbackState {
        changed: bool,
    }

    #[repr(C)]
    struct FeedbackListener {
        preferred_changed: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32),
    }

    unsafe extern "C" fn on_feedback_preferred_changed(data: *mut c_void, _: *mut WlProxy, _identity: u32) {
        let st = &mut *(data as *mut FeedbackState);
        st.changed = true;
    }

    #[derive(Default)]
    struct ImageInfoState {
        done: bool,
        target_max_lum: Option<u32>,
        primary_max_lum: Option<u32>,
    }

    #[repr(C)]
    struct ImageInfoListener {
        done: unsafe extern "C" fn(*mut c_void, *mut WlProxy),
        icc_file: unsafe extern "C" fn(*mut c_void, *mut WlProxy, i32, u32),
        primaries: unsafe extern "C" fn(*mut c_void, *mut WlProxy, i32, i32, i32, i32, i32, i32, i32, i32),
        primaries_named: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32),
        tf_power: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32),
        tf_named: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32),
        luminances: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32, u32, u32),
        target_primaries: unsafe extern "C" fn(*mut c_void, *mut WlProxy, i32, i32, i32, i32, i32, i32, i32, i32),
        target_luminance: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32, u32),
        target_max_cll: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32),
        target_max_fall: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32),
    }

    unsafe extern "C" fn on_info_done(data: *mut c_void, _: *mut WlProxy) {
        (*(data as *mut ImageInfoState)).done = true;
    }
    unsafe extern "C" fn on_info_icc(_: *mut c_void, _: *mut WlProxy, fd: i32, _: u32) {
        if fd >= 0 {
            libc::close(fd);
        }
    }
    unsafe extern "C" fn on_info_primaries(_: *mut c_void, _: *mut WlProxy, _: i32, _: i32, _: i32, _: i32, _: i32, _: i32, _: i32, _: i32) {}
    unsafe extern "C" fn on_info_u32(_: *mut c_void, _: *mut WlProxy, _: u32) {}
    unsafe extern "C" fn on_info_luminances(data: *mut c_void, _: *mut WlProxy, _min: u32, max: u32, _ref_lum: u32) {
        let st = &mut *(data as *mut ImageInfoState);
        if max > 0 {
            st.primary_max_lum = Some(max);
        }
    }
    unsafe extern "C" fn on_info_target_luminance(data: *mut c_void, _: *mut WlProxy, _min: u32, max: u32) {
        let st = &mut *(data as *mut ImageInfoState);
        if max > 0 {
            st.target_max_lum = Some(max);
        }
    }

    static REGISTRY_LISTENER: WlRegistryListener = WlRegistryListener {
        global: on_registry_global,
        global_remove: on_registry_global_remove,
    };
    static CM_LISTENER: ColorManagerListener = ColorManagerListener {
        supported_intent: on_cm_intent,
        supported_feature: on_cm_feature,
        supported_tf_named: on_cm_tf,
        supported_primaries_named: on_cm_prim,
        done: on_cm_done,
    };
    static IMG_DESC_LISTENER: ImageDescListener = ImageDescListener {
        failed: on_img_desc_failed,
        ready: on_img_desc_ready,
    };
    static FEEDBACK_LISTENER: FeedbackListener = FeedbackListener {
        preferred_changed: on_feedback_preferred_changed,
    };
    static INFO_LISTENER: ImageInfoListener = ImageInfoListener {
        done: on_info_done,
        icc_file: on_info_icc,
        primaries: on_info_primaries,
        primaries_named: on_info_u32,
        tf_power: on_info_u32,
        tf_named: on_info_u32,
        luminances: on_info_luminances,
        target_primaries: on_info_primaries,
        target_luminance: on_info_target_luminance,
        target_max_cll: on_info_u32,
        target_max_fall: on_info_u32,
    };

    // ─── Marshal Helpers ────────────────────────────────────────────────────

    unsafe fn marshal_void(l: &WaylandLibs, proxy: *mut WlProxy, opcode: u32, flags: u32, args: &mut [WlArgument]) {
        let ver = (l.wl_proxy_get_version)(proxy);
        (l.wl_proxy_marshal_array_flags)(proxy, opcode, ptr::null(), ver, flags, args.as_mut_ptr());
    }

    unsafe fn marshal_new(
        l: &WaylandLibs,
        proxy: *mut WlProxy,
        opcode: u32,
        iface: *const WlInterface,
        version: u32,
        flags: u32,
        args: &mut [WlArgument],
    ) -> *mut WlProxy {
        (l.wl_proxy_marshal_array_flags)(proxy, opcode, iface, version, flags, args.as_mut_ptr())
    }

    // ─── Wayland + EGL HDR Subsurface ───────────────────────────────────────

    pub struct WaylandHdrSurface {
        l: &'static WaylandLibs,
        ext: &'static ExtensionInterfaces,
        wl_display: *mut WlDisplay,
        queue: *mut WlEventQueue,
        compositor: *mut WlProxy,
        subcompositor: *mut WlProxy,
        viewporter: *mut WlProxy,
        color_manager: *mut WlProxy,
        surface: *mut WlProxy,
        subsurface: *mut WlProxy,
        viewport: *mut WlProxy,
        cm_surface: *mut WlProxy,
        cm_feedback: *mut WlProxy,
        feedback_state: Box<FeedbackState>,
        cm_caps: Box<ColorManagerCaps>,
        pub compositor_hdr_peak: Option<u32>,
        // EGL state (owned by render thread)
        wl_egl_window: *mut WlEglWindow,
        egl_display: EglDisplay,
        egl_context: EglContext,
        egl_surface: EglSurface,
        pub gl_internal_format: c_int,
        pub bit_depth: c_int,
        pub config_label: &'static str,
        // Current geometry
        host_offset_x: i32,
        host_offset_y: i32,
        pos_x: i32,
        pos_y: i32,
        logical_w: i32,
        logical_h: i32,
        phys_w: i32,
        phys_h: i32,
        scale: i32,
        mapped: bool,
    }

    unsafe impl Send for WaylandHdrSurface {}

    impl WaylandHdrSurface {
        pub fn new(host: HostWaylandHandles, x: i32, y: i32, w: i32, h: i32) -> Result<Self> {
            let l = libs()?;
            let ext = ext_ifaces(l);
            let wl_display = host.wl_display as *mut WlDisplay;
            let parent_surface = host.parent_wl_surface as *mut WlProxy;

            unsafe {
                let queue = (l.wl_display_create_queue)(wl_display);
                if queue.is_null() {
                    return Err(anyhow!("wl_display_create_queue returned null"));
                }
                let dpy_wrapper = (l.wl_proxy_create_wrapper)(wl_display as *mut c_void);
                if dpy_wrapper.is_null() {
                    (l.wl_event_queue_destroy)(queue);
                    return Err(anyhow!("wl_proxy_create_wrapper returned null"));
                }
                (l.wl_proxy_set_queue)(dpy_wrapper as *mut WlProxy, queue);

                let mut reg_args = [WlArgument { o: ptr::null_mut() }];
                let registry = marshal_new(
                    l,
                    dpy_wrapper as *mut WlProxy,
                    WL_DISPLAY_GET_REGISTRY,
                    l.wl_registry_interface,
                    1,
                    0,
                    &mut reg_args,
                );
                (l.wl_proxy_wrapper_destroy)(dpy_wrapper);
                if registry.is_null() {
                    (l.wl_event_queue_destroy)(queue);
                    return Err(anyhow!("wl_display_get_registry returned null"));
                }

                let mut reg_state = Box::new(RegistryState::default());
                (l.wl_proxy_add_listener)(
                    registry,
                    (&REGISTRY_LISTENER as *const WlRegistryListener).cast(),
                    (&mut *reg_state as *mut RegistryState).cast(),
                );
                (l.wl_display_roundtrip_queue)(wl_display, queue);

                let (comp_name, comp_ver) = reg_state
                    .compositor
                    .ok_or_else(|| anyhow!("Wayland compositor missing wl_compositor"))?;
                let (sub_name, _sub_ver) = reg_state
                    .subcompositor
                    .ok_or_else(|| anyhow!("Wayland compositor missing wl_subcompositor"))?;

                let bind_global = |name: u32, iface: *const WlInterface, ver: u32| -> *mut WlProxy {
                    let mut args = [
                        WlArgument { u: name },
                        WlArgument { s: (*iface).name },
                        WlArgument { u: ver },
                        WlArgument { o: ptr::null_mut() },
                    ];
                    marshal_new(l, registry, WL_REGISTRY_BIND, iface, ver, 0, &mut args)
                };

                let compositor = bind_global(comp_name, l.wl_compositor_interface, comp_ver.min(4));
                let subcompositor = bind_global(sub_name, l.wl_subcompositor_interface, 1);
                let viewporter = reg_state
                    .viewporter
                    .map(|(n, _)| bind_global(n, ext.wp_viewporter, 1))
                    .unwrap_or(ptr::null_mut());
                let color_manager = reg_state
                    .color_manager
                    .map(|(n, _)| bind_global(n, ext.wp_color_manager_v1, 1))
                    .unwrap_or(ptr::null_mut());

                // Destroy registry before `reg_state` drops so no late global events touch freed memory.
                (l.wl_proxy_destroy)(registry);

                let mut cm_caps = Box::new(ColorManagerCaps::default());
                if !color_manager.is_null() {
                    (l.wl_proxy_add_listener)(
                        color_manager,
                        (&CM_LISTENER as *const ColorManagerListener).cast(),
                        (&mut *cm_caps as *mut ColorManagerCaps).cast(),
                    );
                    (l.wl_display_roundtrip_queue)(wl_display, queue);
                }

                // Create child wl_surface + empty input region
                let mut surf_args = [WlArgument { o: ptr::null_mut() }];
                let surface = marshal_new(
                    l,
                    compositor,
                    WL_COMPOSITOR_CREATE_SURFACE,
                    l.wl_surface_interface,
                    (l.wl_proxy_get_version)(compositor),
                    0,
                    &mut surf_args,
                );
                if surface.is_null() {
                    return Err(anyhow!("wl_compositor_create_surface returned null"));
                }

                let mut reg_create = [WlArgument { o: ptr::null_mut() }];
                let empty_region = marshal_new(
                    l,
                    compositor,
                    WL_COMPOSITOR_CREATE_REGION,
                    l.wl_region_interface,
                    (l.wl_proxy_get_version)(compositor),
                    0,
                    &mut reg_create,
                );
                if !empty_region.is_null() {
                    let mut ir_args = [WlArgument { o: empty_region.cast() }];
                    marshal_void(l, surface, WL_SURFACE_SET_INPUT_REGION, 0, &mut ir_args);
                    marshal_void(l, empty_region, WL_REGION_DESTROY, WL_MARSHAL_FLAG_DESTROY, &mut []);
                }

                // Attach wl_subsurface below parent, desynced
                let mut sub_args = [
                    WlArgument { o: ptr::null_mut() },
                    WlArgument { o: surface.cast() },
                    WlArgument { o: parent_surface.cast() },
                ];
                let subsurface = marshal_new(
                    l,
                    subcompositor,
                    WL_SUBCOMPOSITOR_GET_SUBSURFACE,
                    l.wl_subsurface_interface,
                    1,
                    0,
                    &mut sub_args,
                );
                if subsurface.is_null() {
                    return Err(anyhow!("wl_subcompositor_get_subsurface returned null"));
                }

                let mut below_args = [WlArgument { o: parent_surface.cast() }];
                marshal_void(l, subsurface, WL_SUBSURFACE_PLACE_BELOW, 0, &mut below_args);
                marshal_void(l, subsurface, WL_SUBSURFACE_SET_DESYNC, 0, &mut []);

                let pos_x = host.offset_x + x;
                let pos_y = host.offset_y + y;
                let mut pos_args = [WlArgument { i: pos_x }, WlArgument { i: pos_y }];
                marshal_void(l, subsurface, WL_SUBSURFACE_SET_POSITION, 0, &mut pos_args);

                let viewport = if !viewporter.is_null() {
                    let mut vp_args = [
                        WlArgument { o: ptr::null_mut() },
                        WlArgument { o: surface.cast() },
                    ];
                    marshal_new(l, viewporter, WP_VIEWPORTER_GET_VIEWPORT, ext.wp_viewport, 1, 0, &mut vp_args)
                } else {
                    ptr::null_mut()
                };

                let mut cm_surface = ptr::null_mut();
                let mut cm_feedback = ptr::null_mut();
                let mut feedback_state = Box::new(FeedbackState::default());
                if !color_manager.is_null() {
                    let mut cs_args = [
                        WlArgument { o: ptr::null_mut() },
                        WlArgument { o: surface.cast() },
                    ];
                    cm_surface = marshal_new(
                        l,
                        color_manager,
                        WP_CM_GET_SURFACE,
                        ext.wp_color_management_surface_v1,
                        1,
                        0,
                        &mut cs_args,
                    );
                    let mut fb_args = [
                        WlArgument { o: ptr::null_mut() },
                        WlArgument { o: surface.cast() },
                    ];
                    cm_feedback = marshal_new(
                        l,
                        color_manager,
                        WP_CM_GET_SURFACE_FEEDBACK,
                        ext.wp_color_management_surface_feedback_v1,
                        1,
                        0,
                        &mut fb_args,
                    );
                    if !cm_feedback.is_null() {
                        (l.wl_proxy_add_listener)(
                            cm_feedback,
                            (&FEEDBACK_LISTENER as *const FeedbackListener).cast(),
                            (&mut *feedback_state as *mut FeedbackState).cast(),
                        );
                    }
                }

                let scale = host.scale_factor.max(1);
                let logical_w = w.max(0);
                let logical_h = h.max(0);
                let init_phys_w = (logical_w.max(1) * scale).max(2);
                let init_phys_h = (logical_h.max(1) * scale).max(2);

                if !viewport.is_null() && logical_w > 0 && logical_h > 0 {
                    let mut dst = [WlArgument { i: logical_w }, WlArgument { i: logical_h }];
                    marshal_void(l, viewport, WP_VIEWPORT_SET_DESTINATION, 0, &mut dst);
                } else if viewport.is_null() && scale > 1 {
                    let mut sc = [WlArgument { i: scale }];
                    marshal_void(l, surface, WL_SURFACE_SET_BUFFER_SCALE, 0, &mut sc);
                }

                (l.wl_display_flush)(wl_display);

                let mut this = Self {
                    l,
                    ext,
                    wl_display,
                    queue,
                    compositor,
                    subcompositor,
                    viewporter,
                    color_manager,
                    surface,
                    subsurface,
                    viewport,
                    cm_surface,
                    cm_feedback,
                    feedback_state,
                    cm_caps,
                    compositor_hdr_peak: None,
                    wl_egl_window: ptr::null_mut(),
                    egl_display: EGL_NO_DISPLAY,
                    egl_context: EGL_NO_CONTEXT,
                    egl_surface: EGL_NO_SURFACE,
                    gl_internal_format: GL_RGBA8,
                    bit_depth: 8,
                    config_label: "uninit",
                    host_offset_x: host.offset_x,
                    host_offset_y: host.offset_y,
                    pos_x,
                    pos_y,
                    logical_w,
                    logical_h,
                    phys_w: init_phys_w,
                    phys_h: init_phys_h,
                    scale,
                    mapped: logical_w > 0 && logical_h > 0,
                };
                this.init_egl()?;
                this.query_preferred_peak();
                Ok(this)
            }
        }

        fn init_egl(&mut self) -> Result<()> {
            unsafe {
                let l = self.l;
                let egl_display = if let Some(get_plat) = l.egl_get_platform_display {
                    get_plat(EGL_PLATFORM_WAYLAND_KHR, self.wl_display.cast(), ptr::null())
                } else {
                    (l.egl_get_display)(self.wl_display.cast())
                };
                if egl_display == EGL_NO_DISPLAY {
                    return Err(anyhow!("eglGetDisplay(wayland) failed"));
                }
                let (mut major, mut minor) = (0, 0);
                if (l.egl_initialize)(egl_display, &mut major, &mut minor) == EGL_FALSE {
                    return Err(anyhow!("eglInitialize failed (err=0x{:x})", (l.egl_get_error)()));
                }

                let use_desktop_gl = (l.egl_bind_api)(EGL_OPENGL_API) != EGL_FALSE;
                let renderable_bit = if use_desktop_gl {
                    EGL_OPENGL_BIT
                } else {
                    let _ = (l.egl_bind_api)(EGL_OPENGL_ES_API);
                    EGL_OPENGL_ES2_BIT
                };

                let candidates: [(&'static str, c_int, c_int, &[EglInt]); 5] = [
                    (
                        "XRGB2101010",
                        GL_RGB10_A2,
                        10,
                        &[
                            EGL_SURFACE_TYPE, EGL_WINDOW_BIT,
                            EGL_RENDERABLE_TYPE, renderable_bit,
                            EGL_RED_SIZE, 10, EGL_GREEN_SIZE, 10, EGL_BLUE_SIZE, 10, EGL_ALPHA_SIZE, 0,
                            EGL_COLOR_COMPONENT_TYPE_EXT, EGL_COLOR_COMPONENT_TYPE_FIXED_EXT,
                            EGL_NONE,
                        ],
                    ),
                    (
                        "ARGB2101010",
                        GL_RGB10_A2,
                        10,
                        &[
                            EGL_SURFACE_TYPE, EGL_WINDOW_BIT,
                            EGL_RENDERABLE_TYPE, renderable_bit,
                            EGL_RED_SIZE, 10, EGL_GREEN_SIZE, 10, EGL_BLUE_SIZE, 10, EGL_ALPHA_SIZE, 2,
                            EGL_COLOR_COMPONENT_TYPE_EXT, EGL_COLOR_COMPONENT_TYPE_FIXED_EXT,
                            EGL_NONE,
                        ],
                    ),
                    (
                        "RGB16F",
                        GL_RGBA16F,
                        16,
                        &[
                            EGL_SURFACE_TYPE, EGL_WINDOW_BIT,
                            EGL_RENDERABLE_TYPE, renderable_bit,
                            EGL_RED_SIZE, 16, EGL_GREEN_SIZE, 16, EGL_BLUE_SIZE, 16,
                            EGL_COLOR_COMPONENT_TYPE_EXT, EGL_COLOR_COMPONENT_TYPE_FLOAT_EXT,
                            EGL_NONE,
                        ],
                    ),
                    (
                        "XRGB8888",
                        GL_RGBA8,
                        8,
                        &[
                            EGL_SURFACE_TYPE, EGL_WINDOW_BIT,
                            EGL_RENDERABLE_TYPE, renderable_bit,
                            EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 0,
                            EGL_NONE,
                        ],
                    ),
                    (
                        "ARGB8888",
                        GL_RGBA8,
                        8,
                        &[
                            EGL_SURFACE_TYPE, EGL_WINDOW_BIT,
                            EGL_RENDERABLE_TYPE, renderable_bit,
                            EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8,
                            EGL_NONE,
                        ],
                    ),
                ];

                let mut chosen: Option<(EglConfig, c_int, c_int, &'static str)> = None;
                for (label, gl_fmt, depth, attrs) in candidates {
                    let mut cfg: EglConfig = ptr::null_mut();
                    let mut n: EglInt = 0;
                    if (l.egl_choose_config)(egl_display, attrs.as_ptr(), &mut cfg, 1, &mut n) != EGL_FALSE
                        && n > 0
                        && !cfg.is_null()
                    {
                        chosen = Some((cfg, gl_fmt, depth, label));
                        break;
                    }
                }
                let (cfg, gl_fmt, depth, label) =
                    chosen.ok_or_else(|| anyhow!("No matching Wayland EGL window config"))?;

                let ctx_attempts: [&[EglInt]; 3] = if use_desktop_gl {
                    [
                        &[
                            EGL_CONTEXT_MAJOR_VERSION, 3,
                            EGL_CONTEXT_MINOR_VERSION, 3,
                            EGL_CONTEXT_OPENGL_PROFILE_MASK, EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
                            EGL_NONE,
                        ],
                        &[EGL_CONTEXT_MAJOR_VERSION, 3, EGL_CONTEXT_MINOR_VERSION, 2, EGL_NONE],
                        &[EGL_NONE],
                    ]
                } else {
                    [
                        &[EGL_CONTEXT_MAJOR_VERSION, 3, EGL_NONE],
                        &[EGL_CONTEXT_MAJOR_VERSION, 2, EGL_NONE],
                        &[EGL_NONE],
                    ]
                };

                let mut egl_context = EGL_NO_CONTEXT;
                for attrs in ctx_attempts {
                    egl_context = (l.egl_create_context)(egl_display, cfg, EGL_NO_CONTEXT, attrs.as_ptr());
                    if egl_context != EGL_NO_CONTEXT {
                        break;
                    }
                }
                if egl_context == EGL_NO_CONTEXT {
                    return Err(anyhow!("eglCreateContext failed (err=0x{:x})", (l.egl_get_error)()));
                }

                let wl_egl_window = (l.wl_egl_window_create)(self.surface, self.phys_w, self.phys_h);
                if wl_egl_window.is_null() {
                    (l.egl_destroy_context)(egl_display, egl_context);
                    return Err(anyhow!("wl_egl_window_create returned null"));
                }

                let egl_surface = (l.egl_create_window_surface)(egl_display, cfg, wl_egl_window.cast(), ptr::null());
                if egl_surface == EGL_NO_SURFACE {
                    (l.wl_egl_window_destroy)(wl_egl_window);
                    (l.egl_destroy_context)(egl_display, egl_context);
                    return Err(anyhow!("eglCreateWindowSurface failed (err=0x{:x})", (l.egl_get_error)()));
                }

                if (l.egl_make_current)(egl_display, egl_surface, egl_surface, egl_context) == EGL_FALSE {
                    (l.egl_destroy_surface)(egl_display, egl_surface);
                    (l.wl_egl_window_destroy)(wl_egl_window);
                    (l.egl_destroy_context)(egl_display, egl_context);
                    return Err(anyhow!("eglMakeCurrent failed (err=0x{:x})", (l.egl_get_error)()));
                }

                (l.egl_swap_interval)(egl_display, 0);

                self.wl_egl_window = wl_egl_window;
                self.egl_display = egl_display;
                self.egl_context = egl_context;
                self.egl_surface = egl_surface;
                self.gl_internal_format = gl_fmt;
                self.bit_depth = depth;
                self.config_label = label;

                if self.mapped {
                    self.clear_black_and_swap();
                }

                crate::logs::log(
                    "app",
                    &format!(
                        "wayland_hdr: EGL {major}.{minor} ({}) config={label} depth={depth} cm={} pq={} hlg={}",
                        if use_desktop_gl { "GL" } else { "GLES" },
                        !self.cm_surface.is_null(),
                        self.cm_caps.tf_pq,
                        self.cm_caps.tf_hlg,
                    ),
                );
                Ok(())
            }
        }

        pub fn clear_black_and_swap(&self) {
            unsafe {
                let clear_color = self.get_gl_proc_address(c"glClearColor".as_ptr());
                let clear = self.get_gl_proc_address(c"glClear".as_ptr());
                if !clear_color.is_null() && !clear.is_null() {
                    let f_cc: unsafe extern "C" fn(f32, f32, f32, f32) = std::mem::transmute(clear_color);
                    let f_cl: unsafe extern "C" fn(c_uint) = std::mem::transmute(clear);
                    f_cc(0.0, 0.0, 0.0, 1.0);
                    f_cl(GL_COLOR_BUFFER_BIT);
                }
                self.swap_buffers();
            }
        }

        pub fn get_gl_proc_address(&self, name: *const c_char) -> *mut c_void {
            unsafe {
                let p = (self.l.egl_get_proc_address)(name);
                if !p.is_null() {
                    return p;
                }
                if let Some(gl) = self.l.gl.as_ref() {
                    if let Ok(s) = CStr::from_ptr(name).to_str() {
                        if let Ok(cs) = CString::new(s) {
                            if let Ok(sym) = gl.get::<*mut c_void>(cs.as_bytes_with_nul()) {
                                return *sym;
                            }
                        }
                    }
                }
                ptr::null_mut()
            }
        }

        pub fn wl_display_ptr(&self) -> *mut c_void {
            self.wl_display.cast()
        }

        pub fn physical_size(&self) -> (c_int, c_int) {
            (self.phys_w, self.phys_h)
        }

        pub fn is_mapped(&self) -> bool {
            self.mapped
        }

        pub fn swap_buffers(&self) {
            unsafe {
                if self.egl_display != EGL_NO_DISPLAY && self.egl_surface != EGL_NO_SURFACE {
                    let _ = (self.l.egl_swap_buffers)(self.egl_display, self.egl_surface);
                }
            }
        }

        pub fn set_geometry(&mut self, x: i32, y: i32, w: i32, h: i32, visible: bool, scale: i32) -> bool {
            let new_scale = scale.max(1);
            let new_pos_x = self.host_offset_x + x;
            let new_pos_y = self.host_offset_y + y;
            let new_mapped = visible && w > 0 && h > 0;
            let mut needs_parent_commit = false;

            unsafe {
                if new_pos_x != self.pos_x || new_pos_y != self.pos_y {
                    self.pos_x = new_pos_x;
                    self.pos_y = new_pos_y;
                    let mut pos_args = [WlArgument { i: new_pos_x }, WlArgument { i: new_pos_y }];
                    marshal_void(self.l, self.subsurface, WL_SUBSURFACE_SET_POSITION, 0, &mut pos_args);
                    needs_parent_commit = true;
                }

                if !new_mapped {
                    if self.mapped {
                        self.mapped = false;
                        let mut att = [
                            WlArgument { o: ptr::null_mut() },
                            WlArgument { i: 0 },
                            WlArgument { i: 0 },
                        ];
                        marshal_void(self.l, self.surface, WL_SURFACE_ATTACH, 0, &mut att);
                        marshal_void(self.l, self.surface, WL_SURFACE_COMMIT, 0, &mut []);
                    }
                    (self.l.wl_display_flush)(self.wl_display);
                    return needs_parent_commit;
                }

                let phys_w = (w * new_scale).max(2);
                let phys_h = (h * new_scale).max(2);
                if phys_w != self.phys_w || phys_h != self.phys_h {
                    self.phys_w = phys_w;
                    self.phys_h = phys_h;
                    if !self.wl_egl_window.is_null() {
                        (self.l.wl_egl_window_resize)(self.wl_egl_window, phys_w, phys_h, 0, 0);
                    }
                }

                if !self.viewport.is_null() {
                    if w != self.logical_w || h != self.logical_h || !self.mapped {
                        let mut dst = [WlArgument { i: w }, WlArgument { i: h }];
                        marshal_void(self.l, self.viewport, WP_VIEWPORT_SET_DESTINATION, 0, &mut dst);
                    }
                } else if new_scale != self.scale {
                    let mut sc = [WlArgument { i: new_scale }];
                    marshal_void(self.l, self.surface, WL_SURFACE_SET_BUFFER_SCALE, 0, &mut sc);
                }

                self.logical_w = w;
                self.logical_h = h;
                self.scale = new_scale;
                self.mapped = true;
                (self.l.wl_display_flush)(self.wl_display);
            }
            needs_parent_commit
        }

        pub fn apply_hdr_metadata(&mut self, meta: HdrMetadata) -> bool {
            if self.cm_surface.is_null() || self.color_manager.is_null() {
                return false;
            }
            unsafe {
                if !meta.transfer.is_hdr() {
                    marshal_void(self.l, self.cm_surface, WP_CM_SURFACE_UNSET_IMAGE_DESCRIPTION, 0, &mut []);
                    (self.l.wl_display_flush)(self.wl_display);
                    crate::logs::log("app", "wayland_hdr: surface colorimetry -> SDR (unset)");
                    return true;
                }

                let tf_code = match meta.transfer {
                    HdrTransfer::Pq if self.cm_caps.tf_pq => WP_CM_TF_ST2084_PQ,
                    HdrTransfer::Hlg if self.cm_caps.tf_hlg => WP_CM_TF_HLG,
                    HdrTransfer::Hlg if self.cm_caps.tf_pq => WP_CM_TF_ST2084_PQ,
                    _ => return false,
                };
                if !self.cm_caps.parametric || !self.cm_caps.prim_bt2020 || !self.cm_caps.perceptual {
                    return false;
                }

                let mut creator_args = [WlArgument { o: ptr::null_mut() }];
                let creator = marshal_new(
                    self.l,
                    self.color_manager,
                    WP_CM_CREATE_PARAMETRIC_CREATOR,
                    self.ext.wp_image_description_creator_params_v1,
                    1,
                    0,
                    &mut creator_args,
                );
                if creator.is_null() {
                    return false;
                }

                let mut tf_args = [WlArgument { u: tf_code }];
                marshal_void(self.l, creator, WP_CM_PARAMS_SET_TF_NAMED, 0, &mut tf_args);

                let mut prim_args = [WlArgument { u: WP_CM_PRIMARIES_BT2020 }];
                marshal_void(self.l, creator, WP_CM_PARAMS_SET_PRIMARIES_NAMED, 0, &mut prim_args);

                let lum = sanitize_hdr_luminance(meta);
                if self.cm_caps.mastering_primaries {
                    let mut ml_args = [WlArgument { u: lum.min_lum_10k }, WlArgument { u: lum.max_lum }];
                    marshal_void(self.l, creator, WP_CM_PARAMS_SET_MASTERING_LUMINANCE, 0, &mut ml_args);
                }
                if let Some(cll) = lum.max_cll {
                    let mut cll_args = [WlArgument { u: cll }];
                    marshal_void(self.l, creator, WP_CM_PARAMS_SET_MAX_CLL, 0, &mut cll_args);
                }
                if let Some(fall) = lum.max_fall {
                    let mut fall_args = [WlArgument { u: fall }];
                    marshal_void(self.l, creator, WP_CM_PARAMS_SET_MAX_FALL, 0, &mut fall_args);
                }

                let mut desc_args = [WlArgument { o: ptr::null_mut() }];
                let desc = marshal_new(
                    self.l,
                    creator,
                    WP_CM_PARAMS_CREATE,
                    self.ext.wp_image_description_v1,
                    1,
                    WL_MARSHAL_FLAG_DESTROY,
                    &mut desc_args,
                );
                if desc.is_null() {
                    return false;
                }

                let mut wait = Box::new(ImageDescWait::default());
                (self.l.wl_proxy_add_listener)(
                    desc,
                    (&IMG_DESC_LISTENER as *const ImageDescListener).cast(),
                    (&mut *wait as *mut ImageDescWait).cast(),
                );
                (self.l.wl_display_roundtrip_queue)(self.wl_display, self.queue);

                let ok = wait.ready && !wait.failed;
                if ok {
                    let mut set_args = [
                        WlArgument { o: desc.cast() },
                        WlArgument { u: WP_CM_INTENT_PERCEPTUAL },
                    ];
                    marshal_void(self.l, self.cm_surface, WP_CM_SURFACE_SET_IMAGE_DESCRIPTION, 0, &mut set_args);
                    crate::logs::log(
                        "app",
                        &format!(
                            "wayland_hdr: surface colorimetry -> BT.2020 {} (mastering {:.4}..{} nits)",
                            meta.transfer.as_str(),
                            lum.min_lum_10k as f64 / 10_000.0,
                            lum.max_lum,
                        ),
                    );
                }
                marshal_void(self.l, desc, WP_IMG_DESC_DESTROY, WL_MARSHAL_FLAG_DESTROY, &mut []);
                (self.l.wl_display_flush)(self.wl_display);
                ok
            }
        }

        pub fn query_preferred_peak(&mut self) -> bool {
            if self.cm_feedback.is_null() || !self.cm_caps.parametric {
                return false;
            }
            unsafe {
                let mut desc_args = [WlArgument { o: ptr::null_mut() }];
                let desc = marshal_new(
                    self.l,
                    self.cm_feedback,
                    WP_CM_FEEDBACK_GET_PREFERRED_PARAMETRIC,
                    self.ext.wp_image_description_v1,
                    1,
                    0,
                    &mut desc_args,
                );
                if desc.is_null() {
                    return false;
                }
                let mut wait = Box::new(ImageDescWait::default());
                (self.l.wl_proxy_add_listener)(
                    desc,
                    (&IMG_DESC_LISTENER as *const ImageDescListener).cast(),
                    (&mut *wait as *mut ImageDescWait).cast(),
                );
                (self.l.wl_display_roundtrip_queue)(self.wl_display, self.queue);

                let mut new_peak = None;
                if wait.ready && !wait.failed {
                    let mut info_args = [WlArgument { o: ptr::null_mut() }];
                    let info = marshal_new(
                        self.l,
                        desc,
                        WP_IMG_DESC_GET_INFORMATION,
                        self.ext.wp_image_description_info_v1,
                        1,
                        0,
                        &mut info_args,
                    );
                    if !info.is_null() {
                        let mut info_st = Box::new(ImageInfoState::default());
                        (self.l.wl_proxy_add_listener)(
                            info,
                            (&INFO_LISTENER as *const ImageInfoListener).cast(),
                            (&mut *info_st as *mut ImageInfoState).cast(),
                        );
                        (self.l.wl_display_roundtrip_queue)(self.wl_display, self.queue);
                        (self.l.wl_proxy_destroy)(info);
                        let lum = info_st.target_max_lum.or(info_st.primary_max_lum);
                        if let Some(p) = lum.filter(|&v| (300..=10_000).contains(&v)) {
                            new_peak = Some(p);
                        }
                    }
                }
                marshal_void(self.l, desc, WP_IMG_DESC_DESTROY, WL_MARSHAL_FLAG_DESTROY, &mut []);
                (self.l.wl_display_flush)(self.wl_display);
                if new_peak.is_some() && new_peak != self.compositor_hdr_peak {
                    self.compositor_hdr_peak = new_peak;
                    crate::logs::log("app", &format!("wayland_hdr: compositor preferred HDR peak={:?} nits", new_peak));
                    return true;
                }
                false
            }
        }

        pub fn poll_events(&mut self) -> bool {
            unsafe {
                (self.l.wl_display_dispatch_queue_pending)(self.wl_display, self.queue);
            }
            if self.feedback_state.changed {
                self.feedback_state.changed = false;
                return self.query_preferred_peak();
            }
            false
        }
    }

    impl Drop for WaylandHdrSurface {
        fn drop(&mut self) {
            unsafe {
                let l = self.l;
                if self.egl_display != EGL_NO_DISPLAY {
                    let _ = (l.egl_make_current)(self.egl_display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
                    if self.egl_surface != EGL_NO_SURFACE {
                        let _ = (l.egl_destroy_surface)(self.egl_display, self.egl_surface);
                    }
                    if self.egl_context != EGL_NO_CONTEXT {
                        let _ = (l.egl_destroy_context)(self.egl_display, self.egl_context);
                    }
                }
                if !self.wl_egl_window.is_null() {
                    (l.wl_egl_window_destroy)(self.wl_egl_window);
                }
                if !self.cm_feedback.is_null() {
                    marshal_void(l, self.cm_feedback, WP_CM_FEEDBACK_DESTROY, WL_MARSHAL_FLAG_DESTROY, &mut []);
                }
                if !self.cm_surface.is_null() {
                    marshal_void(l, self.cm_surface, WP_CM_SURFACE_DESTROY, WL_MARSHAL_FLAG_DESTROY, &mut []);
                }
                if !self.viewport.is_null() {
                    marshal_void(l, self.viewport, WP_VIEWPORT_DESTROY, WL_MARSHAL_FLAG_DESTROY, &mut []);
                }
                if !self.subsurface.is_null() {
                    marshal_void(l, self.subsurface, WL_SUBSURFACE_DESTROY, WL_MARSHAL_FLAG_DESTROY, &mut []);
                }
                if !self.surface.is_null() {
                    let mut att = [WlArgument { o: ptr::null_mut() }, WlArgument { i: 0 }, WlArgument { i: 0 }];
                    marshal_void(l, self.surface, WL_SURFACE_ATTACH, 0, &mut att);
                    marshal_void(l, self.surface, WL_SURFACE_COMMIT, 0, &mut []);
                    marshal_void(l, self.surface, WL_SURFACE_DESTROY, WL_MARSHAL_FLAG_DESTROY, &mut []);
                }
                if !self.color_manager.is_null() {
                    marshal_void(l, self.color_manager, WP_CM_DESTROY, WL_MARSHAL_FLAG_DESTROY, &mut []);
                }
                if !self.viewporter.is_null() {
                    marshal_void(l, self.viewporter, WP_VIEWPORTER_DESTROY, WL_MARSHAL_FLAG_DESTROY, &mut []);
                }
                if !self.subcompositor.is_null() {
                    marshal_void(l, self.subcompositor, WL_SUBCOMPOSITOR_DESTROY, WL_MARSHAL_FLAG_DESTROY, &mut []);
                }
                if !self.compositor.is_null() {
                    (l.wl_proxy_destroy)(self.compositor);
                }
                (l.wl_display_flush)(self.wl_display);
                if !self.queue.is_null() {
                    (l.wl_event_queue_destroy)(self.queue);
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn probe_libs_for_test() -> Result<(
        *const WlInterface,
        *const WlInterface,
        *const WlInterface,
        *const WlInterface,
        *const WlInterface,
    )> {
        let l = libs()?;
        let _ = gdk_wayland_fns()?;
        Ok((
            l.wl_registry_interface,
            l.wl_compositor_interface,
            l.wl_surface_interface,
            l.wl_subcompositor_interface,
            l.wl_subsurface_interface,
        ))
    }

    #[cfg(test)]
    pub(crate) fn with_live_surface_for_test<F>(f: F) -> Result<()>
    where
        F: FnOnce(&mut WaylandHdrSurface) -> Result<()>,
    {
        let l = libs()?;
        let wl_connect: unsafe extern "C" fn(*const c_char) -> *mut WlDisplay = unsafe {
            *l._wl_client
                .get(b"wl_display_connect\0")
                .map_err(|e| anyhow!("wl_display_connect: {e}"))?
        };
        let wl_disconnect: unsafe extern "C" fn(*mut WlDisplay) = unsafe {
            *l._wl_client
                .get(b"wl_display_disconnect\0")
                .map_err(|e| anyhow!("wl_display_disconnect: {e}"))?
        };
        let wl_roundtrip: unsafe extern "C" fn(*mut WlDisplay) -> c_int = unsafe {
            *l._wl_client
                .get(b"wl_display_roundtrip\0")
                .map_err(|e| anyhow!("wl_display_roundtrip: {e}"))?
        };
        let wl_get_error: unsafe extern "C" fn(*mut WlDisplay) -> c_int = unsafe {
            *l._wl_client
                .get(b"wl_display_get_error\0")
                .map_err(|e| anyhow!("wl_display_get_error: {e}"))?
        };

        unsafe {
            let dpy = wl_connect(ptr::null());
            if dpy.is_null() {
                return Ok(());
            }
            let mut reg_args = [WlArgument { o: ptr::null_mut() }];
            let reg = marshal_new(l, dpy.cast(), WL_DISPLAY_GET_REGISTRY, l.wl_registry_interface, 1, 0, &mut reg_args);
            let mut st = Box::new(RegistryState::default());
            (l.wl_proxy_add_listener)(
                reg,
                (&REGISTRY_LISTENER as *const WlRegistryListener).cast(),
                (&mut *st as *mut RegistryState).cast(),
            );
            wl_roundtrip(dpy);
            let (cname, cver) = st.compositor.ok_or_else(|| anyhow!("no wl_compositor"))?;
            let mut bargs = [
                WlArgument { u: cname },
                WlArgument { s: (*l.wl_compositor_interface).name },
                WlArgument { u: cver.min(4) },
                WlArgument { o: ptr::null_mut() },
            ];
            let comp = marshal_new(l, reg, WL_REGISTRY_BIND, l.wl_compositor_interface, cver.min(4), 0, &mut bargs);
            (l.wl_proxy_destroy)(reg);
            let mut sargs = [WlArgument { o: ptr::null_mut() }];
            let parent_surf = marshal_new(l, comp, WL_COMPOSITOR_CREATE_SURFACE, l.wl_surface_interface, cver.min(4), 0, &mut sargs);

            let host = HostWaylandHandles {
                wl_display: dpy as usize,
                parent_wl_surface: parent_surf as usize,
                offset_x: 0,
                offset_y: 0,
                scale_factor: 2,
            };
            let mut surf = WaylandHdrSurface::new(host, 0, 0, 320, 180)?;
            let res = f(&mut surf);
            let err = wl_get_error(dpy);
            drop(surf);
            marshal_void(l, parent_surf, WL_SURFACE_DESTROY, WL_MARSHAL_FLAG_DESTROY, &mut []);
            (l.wl_proxy_destroy)(comp);
            wl_roundtrip(dpy);
            let err2 = wl_get_error(dpy);
            wl_disconnect(dpy);
            res?;
            assert_eq!(err, 0, "Wayland protocol error during surface operations");
            assert_eq!(err2, 0, "Wayland protocol error during surface teardown");
            Ok(())
        }
    }

    #[cfg(test)]
    pub(super) fn live_smoke_test() -> Result<()> {
        with_live_surface_for_test(|surf| {
            assert!(surf.bit_depth >= 10, "expected 10-bit+ EGL config, got {}", surf.config_label);
            assert!(
                surf.apply_hdr_metadata(HdrMetadata {
                    transfer: HdrTransfer::Pq,
                    min_luma: Some(0.005),
                    max_luma: Some(1000.0),
                    max_cll: Some(800.0),
                    max_fall: Some(250.0),
                }),
                "PQ wp_color_management_v1 image description should succeed"
            );
            surf.swap_buffers();
            assert!(
                surf.apply_hdr_metadata(HdrMetadata { transfer: HdrTransfer::Hlg, ..Default::default() }),
                "HLG wp_color_management_v1 image description should succeed"
            );
            assert!(surf.apply_hdr_metadata(HdrMetadata::default()), "SDR unset should succeed");
            surf.set_geometry(10, 20, 640, 360, true, 2);
            surf.swap_buffers();
            surf.poll_events();
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_transfer_detection_matches_mpv_rules() {
        assert_eq!(HdrTransfer::from_mpv_params(Some("pq"), Some(1.0)), HdrTransfer::Pq);
        assert_eq!(HdrTransfer::from_mpv_params(Some("PQ"), None), HdrTransfer::Pq);
        assert_eq!(HdrTransfer::from_mpv_params(Some("hlg"), None), HdrTransfer::Hlg);
        assert_eq!(HdrTransfer::from_mpv_params(Some("bt.1886"), Some(4.9)), HdrTransfer::Pq);
        assert_eq!(HdrTransfer::from_mpv_params(Some("bt.1886"), Some(1.0)), HdrTransfer::Sdr);
        assert_eq!(HdrTransfer::from_mpv_params(Some("srgb"), None), HdrTransfer::Sdr);
        assert_eq!(HdrTransfer::from_mpv_params(None, None), HdrTransfer::Sdr);
    }

    #[test]
    fn luminance_sanitizer_enforces_wayland_protocol_invariants() {
        let ok = sanitize_hdr_luminance(HdrMetadata {
            transfer: HdrTransfer::Pq,
            min_luma: Some(0.005),
            max_luma: Some(4000.0),
            max_cll: Some(1500.0),
            max_fall: Some(400.0),
        });
        assert_eq!(ok.min_lum_10k, 50);
        assert_eq!(ok.max_lum, 4000);
        assert_eq!(ok.max_cll, Some(1500));
        assert_eq!(ok.max_fall, Some(400));

        let bad = sanitize_hdr_luminance(HdrMetadata {
            transfer: HdrTransfer::Pq,
            min_luma: Some(-1.0),
            max_luma: Some(1000.0),
            max_cll: Some(500.0),
            max_fall: Some(900.0),
        });
        assert_eq!(bad.min_lum_10k, 50);
        assert_eq!(bad.max_lum, 1000);
        assert_eq!(bad.max_cll, Some(500));
        assert_eq!(bad.max_fall, None);

        let cll_too_high = sanitize_hdr_luminance(HdrMetadata {
            transfer: HdrTransfer::Pq,
            min_luma: Some(0.001),
            max_luma: Some(1000.0),
            max_cll: Some(2500.0),
            max_fall: Some(300.0),
        });
        assert_eq!(cll_too_high.max_cll, None);
        assert_eq!(cll_too_high.max_fall, Some(300));
    }

    #[test]
    fn target_peak_resolution_ignores_sdr_compositor_values() {
        assert_eq!(resolve_hdr_target_peak(Some(100), HdrTransfer::Pq), 1600);
        assert_eq!(resolve_hdr_target_peak(Some(1600), HdrTransfer::Pq), 1600);
        assert_eq!(resolve_hdr_target_peak(Some(1000), HdrTransfer::Pq), 1000);
        assert_eq!(resolve_hdr_target_peak(None, HdrTransfer::Hlg), 1000);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dynamic_wayland_and_gdk_interfaces_resolve_valid_names() {
        use std::ffi::CStr;
        let l = match linux::probe_libs_for_test() {
            Ok(l) => l,
            Err(_) => return,
        };
        unsafe {
            assert_eq!(CStr::from_ptr((*l.0).name).to_str().unwrap(), "wl_registry");
            assert_eq!(CStr::from_ptr((*l.1).name).to_str().unwrap(), "wl_compositor");
            assert_eq!(CStr::from_ptr((*l.2).name).to_str().unwrap(), "wl_surface");
            assert_eq!(CStr::from_ptr((*l.3).name).to_str().unwrap(), "wl_subcompositor");
            assert_eq!(CStr::from_ptr((*l.4).name).to_str().unwrap(), "wl_subsurface");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn live_wayland_egl_color_management_roundtrip() {
        if !linux::is_wayland_env() {
            return;
        }
        linux::live_smoke_test().expect("live Wayland + EGL + wp_color_management_v1 smoke test");
    }
}
