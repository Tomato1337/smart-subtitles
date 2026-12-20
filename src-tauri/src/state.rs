use crate::{config::Config, session::SessionManager};
use rusqlite::Connection;
use std::sync::{atomic::AtomicBool, Arc, Mutex, RwLock};
use tauri::AppHandle;

pub struct AppState {
    /// Live config; `config_save` swaps it, readers take a cheap Arc snapshot via `cfg()`.
    pub config: RwLock<Arc<Config>>,
    /// Serializes read-modify-write config updates across UI, agent API, and `annot_set`.
    pub config_lock: tokio::sync::Mutex<()>,
    /// Per-install secret token stored in `agent.token` (mode 0600) for local agent HTTP calls.
    pub agent_token: String,
    /// Port the HTTP server was bound to at startup; config.server.port may differ until restart.
    pub listen_port: u16,
    pub db: Arc<Mutex<Connection>>,
    pub sessions: SessionManager,
    /// Serializes `session::open_with_options` and `session_close` so sessions cannot orphan each other.
    pub session_open_lock: tokio::sync::Mutex<()>,
    pub vaapi_ok: AtomicBool,
    pub vaapi_tonemap_ok: AtomicBool,
    pub libplacebo_ok: AtomicBool,
    /// True on Linux Wayland when `libmpv.so.2` can be dynamically loaded for native HDR/SDR playback.
    pub mpv_ok: AtomicBool,
    /// Embedded native `libmpv` video subsurface runtime (Linux Wayland).
    pub native_player: crate::media::mpv_player::NativePlayerManager,
    /// Dynamic display HDR/SDR mode bridge (mirrors `hypr-dynamic-hdr.lua`).
    pub hdr_display: Arc<crate::media::hdr_display::HdrDisplayBridge>,
    /// Same-host redirects only, so credentials (TorrServer/Anki/etc.) never leak cross-host.
    pub http: reqwest::Client,
    /// Untrusted remote fetches (posters, third-party URLs): redirects are disabled.
    pub untrusted_http: reqwest::Client,
    /// LLM calls only: same-host redirects, so a keyed header never follows a cross-host hop.
    pub llm_http: reqwest::Client,
    pub app: AppHandle,
    pub anki: Mutex<crate::anki::index::AnkiState>,
    pub anki_refresh: tokio::sync::Mutex<()>,
    /// Media ids with an agent run in flight (one chat thread per film).
    pub agent_busy: Mutex<std::collections::HashSet<String>>,
    /// Serializes card preparation: one clip + image run at a time, in click order.
    pub cards_queue: tokio::sync::Mutex<()>,
    /// Durable card jobs: grace timers, holds and per-job cancellation.
    pub card_jobs: crate::anki::jobs::Runtime,
    /// Serializes speech recognition (venv setup and runs).
    pub asr: tokio::sync::Mutex<()>,
    /// models.dev index and when it was loaded; one download a day, shared by every call.
    pub models_dev: tokio::sync::Mutex<Option<(std::time::Instant, Arc<crate::llm::catalog::DevIndex>)>>,
    /// Latest timestamp each allowed Lampa origin posted `/api/session`.
    pub lampa_last_seen: Mutex<std::collections::HashMap<String, i64>>,
    /// GitHub release auto-update runtime: state cache, serialized check/install, HTTP client.
    pub updater: crate::updater::UpdateRuntime,
}

impl AppState {
    /// Snapshot of the current config. Hold it for one operation; later reads may see a newer one.
    pub fn cfg(&self) -> Arc<Config> {
        self.config.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn stream_caps(&self, hevc8_ok: bool, hevc10_ok: bool) -> crate::media::stream::StreamCaps {
        use std::sync::atomic::Ordering::Relaxed;
        crate::media::stream::StreamCaps {
            vaapi_ok: self.vaapi_ok.load(Relaxed),
            vaapi_tonemap_ok: self.vaapi_tonemap_ok.load(Relaxed),
            libplacebo_ok: self.libplacebo_ok.load(Relaxed),
            hevc8_ok,
            hevc10_ok,
        }
    }

    /// Runs a closure against the SQLite connection on a blocking thread.
    pub async fn db<T, F>(&self, f: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        db_task(&self.db, f).await
    }
}

/// The synchronous body of [`db_task`]: lock the connection and run one closure. Job transactions
/// use it directly so their CAS and commit behaviour is testable with an in-memory database.
pub fn with_db<T, F>(db: &Arc<Mutex<Connection>>, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
{
    let c = db.lock().map_err(|_| "db poisoned".to_string())?;
    f(&c).map_err(|e| e.to_string())
}

/// Same as [`with_db`] but off the async runtime's threads.
pub async fn db_task<T, F>(db: &Arc<Mutex<Connection>>, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
{
    let db = db.clone();
    tokio::task::spawn_blocking(move || with_db(&db, f)).await.map_err(|e| e.to_string())?
}
