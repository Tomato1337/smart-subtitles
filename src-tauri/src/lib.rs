mod anki;
mod asr;
mod commands;
mod config;
mod db;
mod deps;
mod llm;
mod logs;
mod media;
mod notify;
mod patterns;
mod poster;
mod proc;
mod server;
mod session;
mod setup;
mod state;
mod stats;
mod subs;
mod theme;
mod tutor;
mod types;
mod updater;
mod vocab;

use state::AppState;
use std::sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex};
use tauri::{Manager, RunEvent};
use tauri_plugin_deep_link::DeepLinkExt;

/// VAAPI exists only on Linux; elsewhere video that needs re-encoding goes through libx264.
pub(crate) async fn vaapi_selftest(dev: &str) -> bool {
    if !cfg!(target_os = "linux") || dev.is_empty() || setup::validate_vaapi_device(dev).is_err() {
        return false;
    }
    let out = proc::command("ffmpeg")
        .args(["-hide_banner", "-v", "error", "-init_hw_device", &format!("vaapi=va:{dev}"), "-f", "lavfi", "-i", "testsrc=s=320x240:d=1", "-vf", "format=nv12,hwupload", "-c:v", "h264_vaapi", "-f", "null", "-"])
        .output()
        .await;
    matches!(out, Ok(o) if o.status.success())
}

/// Checks whether the VAAPI driver supports `tonemap_vaapi` (e.g. Intel/AMD VPP; Apple Silicon
/// `libva-v4l2request` supports encode/decode but returns ENOTSUP for HDR tone-mapping).
pub(crate) async fn vaapi_tonemap_selftest(dev: &str) -> bool {
    if !cfg!(target_os = "linux") || dev.is_empty() || setup::validate_vaapi_device(dev).is_err() {
        return false;
    }
    let out = proc::command("ffmpeg")
        .args([
            "-hide_banner", "-v", "error",
            "-init_hw_device", &format!("vaapi=va:{dev}"),
            "-f", "lavfi", "-i", "testsrc2=s=320x240:d=0.1",
            "-vf", "format=p010le,hwupload,tonemap_vaapi=format=nv12:t=bt709:m=bt709:p=bt709",
            "-c:v", "h264_vaapi", "-f", "null", "-",
        ])
        .output()
        .await;
    matches!(out, Ok(o) if o.status.success())
}

/// Checks whether FFmpeg's Vulkan `libplacebo` filter can run HDR→SDR tone-mapping.
pub(crate) async fn libplacebo_selftest() -> bool {
    let out = proc::command("ffmpeg")
        .args([
            "-hide_banner", "-v", "error",
            "-f", "lavfi", "-i", "testsrc2=s=64x64:d=0.1",
            "-vf", "format=p010le,libplacebo=w=64:h=64:tonemapping=auto:colorspace=bt709:color_primaries=bt709:color_trc=bt709:format=nv12",
            "-f", "null", "-",
        ])
        .output()
        .await;
    matches!(out, Ok(o) if o.status.success())
}

fn same_host_http_client() -> anyhow::Result<reqwest::Client> {
    let policy = reqwest::redirect::Policy::custom(|a| {
        let same = a.previous().last().is_some_and(|p| {
            let scheme_ok = p.scheme() == a.url().scheme()
                || (p.scheme() == "http" && a.url().scheme() == "https");
            scheme_ok
                && p.host_str() == a.url().host_str()
                && p.port_or_known_default() == a.url().port_or_known_default()
        });
        if same && a.previous().len() < 5 { a.follow() } else { a.stop() }
    });
    Ok(reqwest::Client::builder().redirect(policy).build()?)
}

fn untrusted_http_client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build()?)
}

fn is_valid_open_deep_link(u: &url::Url) -> bool {
    u.scheme() == "smartsubs"
        && u.host_str() == Some("open")
        && matches!(u.path(), "" | "/")
        && u.query().is_none()
        && u.fragment().is_none()
}

fn should_focus_single_instance(argv: &[String]) -> bool {
    let deep_links: Vec<&str> = argv
        .iter()
        .skip(1)
        .map(String::as_str)
        .filter(|a| a.to_ascii_lowercase().starts_with("smartsubs:"))
        .collect();
    if deep_links.is_empty() {
        return true;
    }
    deep_links.iter().any(|a| url::Url::parse(a).is_ok_and(|u| is_valid_open_deep_link(&u)))
}

/// Apps started from Finder/Dock get PATH=/usr/bin:/bin:/usr/sbin:/sbin, so Homebrew's ffmpeg, ffprobe
/// and uv are not found. Appends the Homebrew prefixes (Apple Silicon, Intel) that PATH lacks.
#[cfg(target_os = "macos")]
fn add_homebrew_to_path() {
    let current = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<std::path::PathBuf> = std::env::split_paths(&current).collect();
    for extra in ["/opt/homebrew/bin", "/usr/local/bin"] {
        if !dirs.iter().any(|d| d.as_os_str() == extra) {
            dirs.push(extra.into());
        }
    }
    if let Ok(path) = std::env::join_paths(dirs) {
        // Runs first in run(), before Tauri or tokio start any threads.
        std::env::set_var("PATH", path);
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(target_os = "macos")]
    add_homebrew_to_path();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if should_focus_single_instance(&argv) {
                session::show_main_window(app);
            }
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            logs::vacuum();
            let cfg = config::Config::load()?;
            let agent_token = config::load_or_create_agent_token()?;
            let port = cfg.server.port;
            let conn = db::open(&config::config_dir().join("data.db"))?;
            let mpv_ok = media::mpv_player::probe_available();
            let hdr_display = Arc::new(media::hdr_display::HdrDisplayBridge::default());
            if let Some(w) = app.get_webview_window("main") {
                if let Ok(focused) = w.is_focused() {
                    hdr_display.set_focused(focused);
                }
            }
            let st = Arc::new(AppState {
                config: std::sync::RwLock::new(Arc::new(cfg)),
                config_lock: Default::default(),
                agent_token,
                listen_port: port,
                db: Arc::new(Mutex::new(conn)),
                sessions: Default::default(),
                session_open_lock: Default::default(),
                vaapi_ok: AtomicBool::new(false),
                vaapi_tonemap_ok: AtomicBool::new(false),
                libplacebo_ok: AtomicBool::new(false),
                mpv_ok: AtomicBool::new(mpv_ok),
                native_player: Default::default(),
                hdr_display,
                http: same_host_http_client()?,
                untrusted_http: untrusted_http_client()?,
                llm_http: llm::client::http_client()?,
                app: app.handle().clone(),
                anki: Default::default(),
                anki_refresh: Default::default(),
                agent_busy: Default::default(),
                cards_queue: Default::default(),
                card_jobs: Default::default(),
                asr: Default::default(),
                models_dev: Default::default(),
                lampa_last_seen: Default::default(),
                updater: updater::UpdateRuntime::new(app.handle())?,
            });
            app.manage(st.clone());

            // Local job recovery completes before any card operation is accepted; network
            // reconciliation of sent operations is scheduled separately.
            let jobs = st.clone();
            tauri::async_runtime::spawn(async move {
                crate::anki::jobs::start(jobs).await;
            });

            let s2 = st.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = server::serve(s2.clone()).await {
                    logs::log("app", &format!("server: {e}"));
                    let _ = notify::push(&s2, notify::Level::Error, format!("Порт {} занят — Lampa не сможет открыть фильм", s2.cfg().server.port));
                }
            });
            let s5 = st.clone();
            tauri::async_runtime::spawn(async move {
                llm::catalog::models_dev(&s5).await;
            });
            let s_upd = st.clone();
            tauri::async_runtime::spawn(async move {
                updater::warm_platform(&s_upd).await;
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                if s_upd.cfg().updates.auto_check {
                    let _ = updater::check(&s_upd, false).await;
                }
            });
            let s3 = st.clone();
            tauri::async_runtime::spawn(async move {
                let dev = s3.cfg().ffmpeg.vaapi_device.clone();
                let (ok, tm_ok, pl_ok) = tokio::join!(
                    vaapi_selftest(&dev),
                    vaapi_tonemap_selftest(&dev),
                    libplacebo_selftest(),
                );
                s3.vaapi_ok.store(ok, Ordering::Relaxed);
                s3.vaapi_tonemap_ok.store(ok && tm_ok, Ordering::Relaxed);
                s3.libplacebo_ok.store(pl_ok, Ordering::Relaxed);
                let mpv_ok = s3.mpv_ok.load(Ordering::Relaxed);
                logs::log("app", &format!("vaapi_ok={ok} vaapi_tonemap_ok={} libplacebo_ok={pl_ok} mpv_ok={mpv_ok}", ok && tm_ok));
            });

            let s4 = st.clone();
            tauri::async_runtime::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(300));
                tick.tick().await;
                loop {
                    tick.tick().await;
                    if s4.app.get_webview_window("main").and_then(|w| w.is_focused().ok()).unwrap_or(false) {
                        anki::index::refresh(&s4).await;
                    }
                }
            });

            let h = app.handle().clone();
            tauri::async_runtime::spawn(theme::watch(h));

            let h = app.handle().clone();
            app.deep_link().on_open_url(move |event| {
                if event.urls().iter().any(is_valid_open_deep_link) {
                    session::show_main_window(&h);
                }
            });
            // deb/rpm register smartsubs:// through their .desktop file; an AppImage has no installer, and on
            // Windows the per-user registry entry keeps pointing at the exe that runs now.
            #[cfg(target_os = "linux")]
            let register = app.env().appimage.is_some();
            #[cfg(windows)]
            let register = true;
            #[cfg(any(windows, target_os = "linux"))]
            if register && !app.deep_link().is_registered("smartsubs").unwrap_or(false) {
                if let Err(e) = app.deep_link().register_all() {
                    logs::log("app", &format!("smartsubs:// не зарегистрирован: {e}"));
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main" {
                if let tauri::WindowEvent::Focused(focused) = event {
                    if let Some(st) = window.app_handle().try_state::<Arc<AppState>>() {
                        st.hdr_display.set_focused(*focused);
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::session_current,
            commands::session_close,
            commands::session_open_file,
            commands::session_open_playlist_item,
            commands::player_open,
            commands::player_set_rect,
            commands::player_command,
            commands::player_close,
            commands::media_open_stream,
            commands::media_torrent_health,
            commands::media_save_position,
            commands::media_set_audio,
            commands::media_set_sub_offset,
            commands::media_recent,
            commands::media_reset_annot,
            commands::media_set_hidden,
            commands::session_reopen,
            commands::subs_list,
            commands::subs_load_file,
            commands::subs_candidates,
            commands::subs_select,
            commands::subs_embedded_state,
            commands::subs_embedded_decide,
            commands::subs_embedded_retry,
            commands::annot_prioritize,
            commands::annot_status,
            commands::annot_estimate,
            commands::annot_cost,
            commands::annot_set,
            commands::annot_model,
            commands::annot_retry,
            commands::llm_explain,
            commands::vocab_lookup,
            commands::agent_send,
            commands::agent_history,
            commands::agent_usage,
            commands::llm_monthly_usage,
            commands::cards_add,
            commands::cards_dismiss,
            commands::cards_job_create,
            commands::cards_jobs,
            commands::cards_job_get,
            commands::cards_job_hold,
            commands::cards_job_cancel,
            commands::cards_job_edit,
            commands::cards_job_close_edit,
            commands::cards_job_preview,
            commands::cards_job_image,
            commands::cards_job_save,
            commands::cards_job_delete,
            commands::cards_job_retry,
            commands::anki_refresh,
            commands::anki_status,
            commands::anki_catalog,
            commands::anki_index_models,
            commands::anki_note_type,
            commands::tts_preview,
            commands::cards_preview,
            commands::images_generate,
            commands::images_route,
            commands::images_omp_agent_models,
            commands::images_omp_image_models,
            commands::tutor_import_script,
            commands::config_get,
            commands::config_save,
            commands::llm_providers,
            commands::llm_models,
            commands::llm_model_info,
            commands::llm_ping,
            commands::setup_status,
            commands::deps_check,
            commands::system_info,
            commands::update_status,
            commands::update_check,
            commands::update_install,
            commands::update_skip,
            commands::open_dir,
            commands::open_url,
            commands::patterns_exposure,
            commands::patterns_stats,
            commands::patterns_set_status,
            commands::patterns_occurrences,
            commands::watch_tick,
            commands::friction_record,
            commands::known_words_list,
            commands::known_word_set,
            commands::stats_overview,
            commands::stats_pattern_examples,
            commands::theme_current,
            commands::notifications_list,
            commands::notifications_push,
            commands::notifications_remove,
            commands::notifications_clear,
            commands::log_events,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|handle, ev| {
        if let RunEvent::Exit = ev {
            if let Some(st) = handle.try_state::<Arc<AppState>>() {
                st.native_player.close(handle, &st.hdr_display);
                st.hdr_display.shutdown();
                st.card_jobs.shutdown();
                tauri::async_runtime::block_on(st.sessions.close());
            }
        }
    });
}

/// The UI and the backend share command and event names only as strings; these tests keep the two sides in step.
#[cfg(test)]
mod ipc_contract {
    use regex::Regex;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    fn sources(dir: &Path, exts: &[&str], out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, exts, out);
            } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| exts.contains(&e)) {
                out.push(path);
            }
        }
    }

    fn captures(re: &str, text: &str) -> BTreeSet<String> {
        Regex::new(re).unwrap().captures_iter(text).map(|c| c[1].to_string()).collect()
    }

    fn read_all(dir: &Path, exts: &[&str]) -> String {
        let mut files = Vec::new();
        sources(dir, exts, &mut files);
        files.iter().map(|f| std::fs::read_to_string(f).unwrap()).collect::<Vec<_>>().join("\n")
    }

    fn frontend() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("../src") }

    fn diff(a: &BTreeSet<String>, b: &BTreeSet<String>) -> Vec<String> { a.difference(b).cloned().collect() }

    #[test]
    fn every_command_is_defined_registered_and_called() {
        let lib = include_str!("lib.rs");
        let handler = lib.split("generate_handler![").nth(1).unwrap().split(']').next().unwrap();
        let registered = captures(r"commands::(\w+)", handler);
        let defined = captures(r"#\[tauri::command\]\s*pub\s+(?:async\s+)?fn\s+(\w+)", include_str!("commands.rs"));
        // `call` in common/api/tauri.ts, plus the raw `invoke` of the event log, which must not log itself.
        let called = captures(r"\b(?:call|invoke)(?:<[^()]*>)?\(\s*'(\w+)'", &read_all(&frontend(), &["ts", "tsx"]));

        assert!(!called.is_empty(), "no command calls found in src/");
        assert_eq!(diff(&defined, &registered), Vec::<String>::new(), "defined in commands.rs but missing from generate_handler!");
        assert_eq!(diff(&called, &registered), Vec::<String>::new(), "called by the UI but not registered");
        assert_eq!(diff(&registered, &called), Vec::<String>::new(), "registered but never called by the UI");
    }

    #[test]
    fn every_event_is_emitted_and_typed() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        // `.emit(<literal name>, …)` on the app handle and module helpers of the form `emit(st, <literal name>, …)`.
        let emitted = captures(r#"emit\(\s*(?:&?\w+\s*,\s*)?"([^"]+)""#, &read_all(&src, &["rs"]));
        let api = std::fs::read_to_string(frontend().join("common/api/tauri.ts")).unwrap();
        let block = api.split("export type AppEvents = {").nth(1).unwrap().split("\n}").next().unwrap();
        let typed = captures(r"(?m)^\s*'?([\w:]+)'?\s*:", block);

        assert!(!emitted.is_empty() && !typed.is_empty(), "event extraction found nothing");
        assert_eq!(diff(&emitted, &typed), Vec::<String>::new(), "emitted by Rust but missing from AppEvents in tauri.ts");
        assert_eq!(diff(&typed, &emitted), Vec::<String>::new(), "in AppEvents but never emitted by Rust");
    }

    #[test]
    fn deep_link_validation_accepts_only_plain_open() {
        assert!(super::is_valid_open_deep_link(&url::Url::parse("smartsubs://open").unwrap()));
        assert!(super::is_valid_open_deep_link(&url::Url::parse("smartsubs://open/").unwrap()));
        assert!(!super::is_valid_open_deep_link(&url::Url::parse("smartsubs://evil").unwrap()));
        assert!(!super::is_valid_open_deep_link(&url::Url::parse("smartsubs://open?x=1").unwrap()));
        assert!(!super::is_valid_open_deep_link(&url::Url::parse("https://open").unwrap()));
        assert!(super::should_focus_single_instance(&["smart-subtitle".into()]));
        assert!(super::should_focus_single_instance(&["smart-subtitle".into(), "smartsubs://open".into()]));
        assert!(!super::should_focus_single_instance(&["smart-subtitle".into(), "smartsubs://evil".into()]));
    }
}
