use crate::{
    db::now,
    session::{self, file_request},
    state::AppState,
    types::*,
};
use std::sync::{atomic::Ordering, Arc};
use tauri::State;

type St<'a> = State<'a, Arc<AppState>>;
type Res<T> = Result<T, String>;

#[tauri::command]
pub fn theme_current() -> Option<crate::theme::InirTheme> { crate::theme::load() }

/// Providers already configured in other coding agents, with their declared models.
#[tauri::command]
pub async fn llm_providers() -> Vec<crate::llm::providers::ProviderInfo> {
    tokio::task::spawn_blocking(|| {
        crate::llm::providers::discover(&crate::llm::providers::Roots::from_env())
            .into_iter()
            .map(|f| f.info)
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// Live model list for an unsaved draft, so a manual baseUrl/key can be listed before saving.
#[tauri::command]
pub async fn llm_models(st: St<'_>, llm: crate::config::Llm) -> Res<Vec<String>> {
    crate::setup::validate_llm_conn(&llm, true)?;
    crate::llm::providers::list_models(&st.llm_http, &crate::llm::providers::Roots::from_env(), &llm).await
}

/// Display name, context window and price of one model: the settings hints and the chat footer.
#[tauri::command]
pub async fn llm_model_info(st: St<'_>, source: String, provider: String, base_url: String, model: String) -> Res<crate::llm::catalog::ModelInfo> {
    Ok(crate::llm::catalog::model_info(&st, &source, &provider, &base_url, &model).await)
}

/// One tiny request with the draft connection: does the provider answer with this model at all?
#[tauri::command]
pub async fn llm_ping(st: St<'_>, llm: crate::config::Llm, model: String) -> Res<crate::llm::client::Ping> {
    if model.trim().is_empty() {
        return Err("Выберите модель".into());
    }
    crate::setup::validate_llm_conn(&llm, true)?;
    let roots = crate::llm::providers::Roots::from_env();
    let endpoint = crate::llm::providers::endpoint_for_async(roots, llm.clone())
        .await
        .ok_or_else(|| format!("Провайдер {}/{} не найден", llm.source, llm.provider))?;
    if endpoint.api_key.is_empty() {
        return Err("Нет API-ключа".into());
    }
    let t = crate::llm::tasks::Target {
        task: crate::llm::tasks::Task::Chat,
        source: llm.source,
        provider: llm.provider,
        model,
        effort: crate::llm::tasks::Effort::Off,
        endpoint,
    };
    crate::llm::client::ping(&st.llm_http, &t).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub fn config_get(st: St<'_>) -> crate::config::Config { (*st.cfg()).clone() }

#[tauri::command]
pub fn setup_status(st: St<'_>) -> crate::setup::SetupStatus { crate::setup::status(&st.cfg(), st.listen_port) }

/// System tools the app needs; the UI warns about missing required ones on start.
#[tauri::command]
pub fn deps_check() -> crate::deps::DepsStatus { crate::deps::status() }

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemInfo {
    pub version: String,
    pub config_dir: String,
    pub logs_dir: String,
    pub vaapi_ok: bool,
    pub mpv_ok: bool,
    pub listen_port: u16,
    pub lampa_last_seen: std::collections::HashMap<String, i64>,
}

#[tauri::command]
pub fn system_info(st: St<'_>) -> SystemInfo {
    let cfg_dir = crate::config::config_dir();
    let logs_dir = cfg_dir.join("logs");
    SystemInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        config_dir: crate::setup::tilde(&cfg_dir),
        logs_dir: crate::setup::tilde(&logs_dir),
        vaapi_ok: st.vaapi_ok.load(Ordering::Relaxed),
        mpv_ok: st.mpv_ok.load(Ordering::Relaxed),
        listen_port: st.listen_port,
        lampa_last_seen: st.lampa_last_seen.lock().unwrap().clone(),
    }
}

/// Current auto-update state (platform mode, package kind, last check or install progress).
#[tauri::command]
pub async fn update_status(st: St<'_>) -> Res<crate::updater::UpdateState> {
    Ok(crate::updater::status(&st).await)
}

/// Manually checks GitHub Releases for a newer version.
#[tauri::command]
pub async fn update_check(st: St<'_>) -> Res<crate::updater::UpdateState> {
    crate::updater::check(&st, true).await
}

/// Downloads, verifies and installs the pending signed update, then restarts the app.
#[tauri::command]
pub async fn update_install(st: St<'_>) -> Res<()> {
    crate::updater::install(&st).await
}

/// Persists `updates.skippedVersion` (or clears it when empty) and returns the updated state.
#[tauri::command]
pub async fn update_skip(st: St<'_>, version: String) -> Res<crate::updater::UpdateState> {
    crate::updater::skip(&st, version).await
}

fn resolve_allowed_dir(kind: &str) -> Res<std::path::PathBuf> {
    match kind {
        "config" => Ok(crate::config::config_dir()),
        "logs" => Ok(crate::config::config_dir().join("logs")),
        _ => Err(format!("неизвестный каталог: {kind}")),
    }
}

#[tauri::command]
pub fn open_dir(kind: String) -> Res<()> {
    let dir = resolve_allowed_dir(&kind)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("не удалось создать каталог: {e}"))?;
    #[cfg(target_os = "linux")]
    let mut cmd = crate::proc::command("xdg-open").into_std();
    #[cfg(target_os = "macos")]
    let mut cmd = crate::proc::command("open").into_std();
    #[cfg(windows)]
    let mut cmd = crate::proc::command("explorer").into_std();
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    return Err("открытие каталога не поддерживается на этой платформе".into());
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    {
        cmd.arg(&dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("не удалось открыть каталог: {e}"))?;
        Ok(())
    }
}

fn validate_external_url(raw: &str) -> Res<url::Url> {
    let u = url::Url::parse(raw).map_err(|e| format!("некорректный URL: {e}"))?;
    if u.scheme() != "https" || u.host_str().is_none() {
        return Err("разрешены только https-ссылки".into());
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("ссылка не должна содержать логин или пароль".into());
    }
    Ok(u)
}

#[cfg(windows)]
fn open_url_windows(url: &str) -> Res<()> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: *mut std::ffi::c_void,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> *mut std::ffi::c_void;
    }

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    let op = wide("open");
    let file = wide(url);
    // Bypass cmd.exe so URL query separators like `&` cannot break or inject commands;
    // ShellExecuteW returns an HINSTANCE <= 32 on error.
    let rc = unsafe { ShellExecuteW(null_mut(), op.as_ptr(), file.as_ptr(), null(), null(), 1) } as isize;
    if rc <= 32 {
        return Err(format!("не удалось открыть ссылку (код {rc})"));
    }
    Ok(())
}

#[tauri::command]
pub fn open_url(url: String) -> Res<()> {
    let u = validate_external_url(&url)?;
    #[cfg(windows)]
    return open_url_windows(u.as_str());
    #[cfg(target_os = "linux")]
    let mut cmd = crate::proc::command("xdg-open").into_std();
    #[cfg(target_os = "macos")]
    let mut cmd = crate::proc::command("open").into_std();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        cmd.arg(u.as_str())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("не удалось открыть ссылку: {e}"))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    Err("открытие ссылок не поддерживается на этой платформе".into())
}

/// Saves and applies the config at once. Returns true when the change needs an app restart (server port).
#[tauri::command]
pub async fn config_save(st: St<'_>, cfg: crate::config::Config) -> Res<bool> {
    crate::setup::apply(st.inner(), cfg, crate::setup::By::App).await
}

#[tauri::command]
pub async fn session_current(st: St<'_>) -> Res<Option<SessionState>> {
    match st.sessions.current() {
        Some(s) => session::build_state(&st, &s).await,
        None => Ok(None),
    }
}

#[tauri::command]
pub async fn session_close(st: St<'_>) -> Res<()> {
    let _open_guard = st.session_open_lock.lock().await;
    st.native_player.close(&st.app, &st.hdr_display);
    st.sessions.close().await;
    Ok(())
}

#[tauri::command]
pub async fn player_open(
    st: St<'_>,
    session_id: String,
    at: f64,
    audio_index: u32,
    rect: crate::media::mpv_player::PlayerRect,
) -> Res<()> {
    let s = st.sessions.get(&session_id).ok_or("сессия закрыта")?;
    let probe = s.probe.get().ok_or("поток ещё не проанализирован")?.clone();
    s.kill_ffmpeg().await;
    if let Some(w) = tauri::Manager::get_webview_window(&st.app, "main") {
        if let Ok(focused) = w.is_focused() {
            st.hdr_display.set_focused(focused);
        }
    }
    st.native_player
        .open(&st.app, &st.hdr_display, session_id, s.src.clone(), at, audio_index, probe, rect)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub fn player_set_rect(st: St<'_>, rect: crate::media::mpv_player::PlayerRect) {
    st.native_player.set_rect(&st.app, rect);
}

#[tauri::command]
pub fn player_command(st: St<'_>, action: crate::media::mpv_player::PlayerAction) {
    st.native_player.command(action);
}

#[tauri::command]
pub fn player_close(st: St<'_>) {
    st.native_player.close(&st.app, &st.hdr_display);
}

#[tauri::command]
pub async fn session_open_file(st: St<'_>, path: String) -> Res<String> {
    let (req, size) = file_request(&path)?;
    session::open(&st, req, Some(size)).await
}

#[tauri::command]
pub async fn session_open_playlist_item(st: St<'_>, index: usize) -> Res<String> {
    let cur = st.sessions.current().ok_or("нет активной сессии")?;
    let item = cur.req.playlist.get(index).ok_or("нет такого элемента плейлиста")?.clone();
    let req = SessionRequest {
        url: item.url,
        title: item.title,
        path: item.path,
        subtitles: item.subtitles,
        resume_at: None,
        card: cur.req.card.clone(),
        season: None,
        episode: None,
        episodes: cur.req.episodes.clone(),
        playlist: cur.req.playlist.clone(),
    };
    session::open(&st, req, None).await
}

#[tauri::command]
pub async fn media_open_stream(
    st: St<'_>,
    session_id: String,
    at: f64,
    audio_index: u32,
    hevc: Option<bool>,
    hevc10: Option<bool>,
) -> Res<OpenStream> {
    if !at.is_finite() {
        return Err("некорректная позиция".into());
    }
    let s = st.sessions.get(&session_id).ok_or("сессия закрыта")?;
    let hevc_ok = hevc.unwrap_or(false);
    let hevc10_ok = hevc10.unwrap_or(false);
    s.mode(st.stream_caps(hevc_ok, hevc10_ok)).ok_or("ffprobe ещё не завершён")?;
    let gen = s.gen.fetch_add(1, Ordering::Relaxed) + 1;
    let mut url = format!(
        "http://127.0.0.1:{}/media/{}/stream?start={}&audio={}&gen={}&t={}",
        st.listen_port,
        s.id,
        at.max(0.0),
        audio_index,
        gen,
        crate::server::media_token(),
    );
    if hevc_ok {
        url.push_str("&hevc=1");
    }
    if hevc10_ok {
        url.push_str("&hevc10=1");
    }
    Ok(OpenStream { url })
}

/// Peers, speed and buffer health of a TorrServer stream; `None` for other sources and while the
/// server does not answer. Polled by the player every two seconds.
#[tauri::command]
pub async fn media_torrent_health(st: St<'_>, session_id: String) -> Res<Option<crate::subs::torrserver::TorrentHealth>> {
    let Some(s) = st.sessions.get(&session_id) else { return Ok(None) };
    if crate::subs::torrserver::target(&s.src).is_none() { return Ok(None); }
    Ok(crate::subs::torrserver::health(&st, &s.src).await)
}

fn valid_position(t: f64) -> Res<f64> {
    if !t.is_finite() || t < 0.0 {
        return Err("некорректная позиция".into());
    }
    Ok(t)
}

#[tauri::command]
pub async fn media_save_position(st: St<'_>, media_id: String, t: f64) -> Res<()> {
    let t = valid_position(t)?;
    st.db(move |c| { c.execute("UPDATE media SET last_position=?1, updated_at=?2 WHERE id=?3", rusqlite::params![t, now(), media_id])?; Ok(()) }).await
}

#[tauri::command]
pub async fn media_set_audio(st: St<'_>, media_id: String, index: u32) -> Res<()> {
    if let Some(s) = st.sessions.current().filter(|s| s.media_id == media_id) {
        *s.audio_index.lock().unwrap() = index;
    }
    st.db(move |c| { c.execute("UPDATE media SET audio_index=?1 WHERE id=?2", rusqlite::params![index, media_id])?; Ok(()) }).await
}

#[tauri::command]
pub async fn media_set_sub_offset(st: St<'_>, media_id: String, sec: f64) -> Res<()> {
    if !sec.is_finite() {
        return Err("некорректное смещение".into());
    }
    st.db(move |c| { c.execute("UPDATE media SET sub_offset=?1 WHERE id=?2", rusqlite::params![sec, media_id])?; Ok(()) }).await
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentMedia {
    pub media_id: String,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<i32>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub duration: Option<f64>,
    pub last_position: f64,
    pub source_url: String,
    pub kind: String,
    /// `noSubs` | `off` | `new` | `partial` | `done` | `failed`; see `annot_badge`.
    pub annot: String,
    pub annot_done: u32,
    pub annot_total: u32,
    pub poster_url: Option<String>,
    pub sub_source: Option<String>,
    pub cards_count: u32,
    pub updated_at: i64,
}

/// Badge of a film's dialog analysis on the home screen.
fn annot_badge(cues: u32, consent: Option<&str>, done: u32, failed: u32) -> &'static str {
    let total = cues.div_ceil(crate::llm::annotate::BATCH);
    if cues == 0 { return "noSubs"; }
    if consent == Some("off") { return "off"; }
    if done >= total { return "done"; }
    if consent.is_none() { return "new"; }
    if done + failed >= total && failed > 0 { return "failed"; }
    "partial"
}

fn query_recent_media(c: &rusqlite::Connection, port: u16) -> rusqlite::Result<Vec<RecentMedia>> {
    let mut q = c.prepare(
        "SELECT media.id,media.title,media.original_title,media.year,media.season,media.episode,media.duration,media.last_position,media.source_url,media.kind,\
                (SELECT count(*) FROM cue WHERE media_id=media.id),\
                media.annot,\
                (SELECT count(*) FROM annot_batch WHERE media_id=media.id AND status='done'),\
                (SELECT count(*) FROM annot_batch WHERE media_id=media.id AND status='failed'),\
                CASE WHEN (SELECT count(*) FROM cue WHERE media_id=media.id) = 0 THEN NULL WHEN ss.ref LIKE 'torrserver:%' THEN 'torrserver' ELSE ss.kind END,\
                (SELECT count(*) FROM card_job WHERE media_id=media.id AND state NOT IN ('cancelled','deleted')),\
                media.updated_at \
         FROM media \
         LEFT JOIN subtitle_source ss ON ss.media_id=media.id \
         WHERE media.hidden=0 ORDER BY media.updated_at DESC LIMIT 20",
    )?;
    let rows = q.query_map([], |r| {
        let media_id: String = r.get(0)?;
        let cues: u32 = r.get(10)?;
        let consent: Option<String> = r.get(11)?;
        let done: u32 = r.get(12)?;
        let failed: u32 = r.get(13)?;
        Ok(RecentMedia {
            poster_url: crate::poster::poster_path(&media_id).exists().then(|| crate::poster::url(port, &media_id)),
            media_id,
            title: r.get(1)?,
            original_title: r.get(2)?,
            year: r.get(3)?,
            season: r.get(4)?,
            episode: r.get(5)?,
            duration: r.get(6)?,
            last_position: r.get(7)?,
            source_url: r.get(8)?,
            kind: r.get(9)?,
            annot: annot_badge(cues, consent.as_deref(), done, failed).into(),
            annot_done: done,
            annot_total: cues.div_ceil(crate::llm::annotate::BATCH),
            sub_source: r.get(14)?,
            cards_count: r.get(15)?,
            updated_at: r.get(16)?,
        })
    })?;
    rows.collect()
}

#[tauri::command]
pub async fn media_recent(st: St<'_>) -> Res<Vec<RecentMedia>> {
    let port = st.listen_port;
    st.db(move |c| query_recent_media(c, port)).await
}

/// Forgets the consent of one film, so reopening it asks again (`block` badge in «Недавних»).
#[tauri::command]
pub async fn media_reset_annot(st: St<'_>, media_id: String) -> Res<()> {
    st.db(move |c| { c.execute("UPDATE media SET annot=NULL WHERE id=?1", [&media_id])?; Ok(()) }).await
}

/// Removes a film from «Недавних» (`hidden=true`) or puts it back (the snackbar's «Отменить»).
/// Nothing else is deleted: the analysis, the chat and the position are kept, and opening the film
/// again shows it in the list once more.
#[tauri::command]
pub async fn media_set_hidden(st: St<'_>, media_id: String, hidden: bool) -> Res<()> {
    st.db(move |c| { c.execute("UPDATE media SET hidden=?1 WHERE id=?2", rusqlite::params![hidden, media_id])?; Ok(()) }).await
}

#[tauri::command]
pub async fn session_reopen(st: St<'_>, media_id: String, from_start: Option<bool>, at: Option<f64>) -> Res<String> {
    let mid = media_id.clone();
    let (req, size) = st.db(move |c| Ok(session::load_reopen_request(c, &mid))).await??;
    session::open_with_options(&st, req, size, from_start == Some(true), at).await
}

fn current_for(st: &AppState, media_id: &str) -> Res<Arc<session::Session>> {
    st.sessions.current().filter(|s| s.media_id == media_id).ok_or_else(|| "сессия закрыта".to_string())
}

#[tauri::command]
pub async fn subs_list(st: St<'_>, media_id: String) -> Res<SubsList> {
    st.db(move |c| crate::subs::store::list(c, &media_id)).await
}

const MAX_SUB_FILE_BYTES: u64 = 25 * 1024 * 1024;

fn read_bounded_file(path: &str, max_bytes: u64) -> Res<Vec<u8>> {
    use std::io::Read;
    let meta = std::fs::metadata(path).map_err(|e| format!("{path}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{path}: не является файлом"));
    }
    if meta.len() > max_bytes {
        return Err(format!("файл слишком большой (максимум {} МБ)", max_bytes / (1024 * 1024)));
    }
    let f = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(1024 * 1024));
    f.take(max_bytes + 1).read_to_end(&mut bytes).map_err(|e| format!("{path}: {e}"))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!("файл слишком большой (максимум {} МБ)", max_bytes / (1024 * 1024)));
    }
    Ok(bytes)
}

#[tauri::command]
pub async fn subs_load_file(st: St<'_>, media_id: String, path: String) -> Res<()> {
    let s = current_for(&st, &media_id)?;
    let bytes = read_bounded_file(&path, MAX_SUB_FILE_BYTES)?;
    let label = std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    crate::subs::acquire::install(
        &st,
        &s,
        "sidecar",
        label,
        true,
        format!("file:{path}"),
        path.into(),
        crate::subs::parse::decode(&bytes),
    )
    .await
    .map(|_| ())
}

/// Every English subtitle the sources can offer for this film, with the ones already installed marked.
#[tauri::command]
pub async fn subs_candidates(st: St<'_>, media_id: String) -> Res<SubsCandidates> {
    let s = current_for(&st, &media_id)?;
    crate::subs::choose::candidates(&st, &s).await
}

#[tauri::command]
pub async fn subs_select(st: St<'_>, media_id: String, candidate: SubCandidate) -> Res<()> {
    let s = current_for(&st, &media_id)?;
    crate::subs::choose::select(&st, &s, candidate).await
}

/// The embedded-subtitles load of this film, `null` when none is running or waiting for an answer.
#[tauri::command]
pub async fn subs_embedded_state(st: St<'_>, media_id: String) -> Res<Option<EmbeddedState>> {
    Ok(current_for(&st, &media_id)?.embedded.lock().unwrap().clone())
}

/// The confirmation modal's answer: `true` reads the track, `false` lets the next source try.
#[tauri::command]
pub async fn subs_embedded_decide(st: St<'_>, media_id: String, accept: bool) -> Res<()> {
    let s = current_for(&st, &media_id)?;
    let tx = s.embedded_decision.lock().unwrap().take();
    if let Some(tx) = tx {
        let _ = tx.send(accept);
    }
    Ok(())
}

/// Resumes a failed embedded subtitle load from its saved `next_cue` without discarding stored cues.
#[tauri::command]
pub async fn subs_embedded_retry(st: St<'_>, media_id: String) -> Res<()> {
    let s = current_for(&st, &media_id)?;
    crate::subs::embedded::retry(&st, &s).await
}

#[tauri::command]
pub async fn annot_prioritize(st: St<'_>, media_id: String, cue_idx: u32) -> Res<()> {
    crate::llm::annotate::prioritize(&*current_for(&st, &media_id)?, cue_idx);
    Ok(())
}

#[tauri::command]
pub async fn annot_status(st: St<'_>, media_id: String) -> Res<AnnotStatus> {
    crate::llm::annotate::status(&st, &media_id).await
}

#[tauri::command]
pub async fn annot_estimate(st: St<'_>, media_id: String) -> Res<AnnotEstimate> {
    let s = current_for(&st, &media_id)?;
    crate::llm::annotate::estimate(&st, &s).await
}

#[tauri::command]
pub async fn annot_cost(st: St<'_>, media_id: String) -> Res<crate::llm::cost::AnnotCost> {
    let s = current_for(&st, &media_id)?;
    let e = crate::llm::annotate::estimate(&st, &s).await?;
    crate::llm::cost::estimate_cost(&st, &media_id, &e).await
}

/// Records the user's choice for this film and starts (or stops) the background analysis right away.
/// `remember` also stops asking for as long as the annotate model stays the same.
#[tauri::command]
pub async fn annot_set(st: St<'_>, media_id: String, on: bool, remember: bool) -> Res<()> {
    let _ = current_for(&st, &media_id)?;
    if on && remember {
        // A config change, saved under config_lock before the per-film consent it replaces.
        let _guard = st.config_lock.lock().await;
        let mut cfg = (*st.cfg()).clone();
        let key = cfg.annot_model_key();
        cfg.annot.remembered_model = key;
        cfg.annot.auto = true;
        let _ = crate::setup::apply_locked(st.inner(), cfg, crate::setup::By::App, true).await?;
    }
    let value = if on { "on" } else { "off" };
    let mid = media_id.clone();
    st.db(move |c| {
        c.execute("UPDATE media SET annot=?1 WHERE id=?2", rusqlite::params![value, mid])?;
        Ok(())
    })
    .await?;
    let s = current_for(&st, &media_id)?;
    if on {
        if !crate::llm::annotate::restart(&st, &s) {
            crate::llm::annotate::emit_status(&st, &media_id).await;
        }
    } else {
        crate::llm::annotate::stop(&s);
        crate::llm::annotate::emit_status(&st, &media_id).await;
    }
    Ok(())
}

/// The model the analysis would run on, and whether its consent is remembered.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnotModel {
    pub key: String,
    pub auto: bool,
}

#[tauri::command]
pub fn annot_model(st: St<'_>) -> AnnotModel {
    let cfg = st.cfg();
    let key = cfg.annot_model_key();
    AnnotModel { auto: cfg.annot.auto && !cfg.annot.remembered_model.is_empty() && cfg.annot.remembered_model == key, key }
}

#[tauri::command]
pub async fn annot_retry(st: St<'_>, media_id: String, first_idx: u32) -> Res<()> {
    let s = current_for(&st, &media_id)?;
    crate::llm::annotate::retry(&st, &s, first_idx);
    Ok(())
}

#[tauri::command]
pub async fn llm_explain(st: St<'_>, media_id: String, cue_idx: u32, span: String) -> Res<crate::llm::explain::Explanation> {
    let s = current_for(&st, &media_id)?;
    crate::llm::explain::explain(&st, &s, cue_idx, span).await
}

#[tauri::command]
pub async fn vocab_lookup(st: St<'_>, spans: Vec<String>, media_id: Option<String>) -> Res<Vec<crate::vocab::VocabInfo>> {
    crate::vocab::lookup_batch(&st, spans, media_id).await
}

#[tauri::command]
pub async fn agent_send(st: St<'_>, media_id: String, cue_idx: Option<u32>, at: f64, text: String) -> Res<()> {
    let s = current_for(&st, &media_id)?;
    crate::llm::agent::send(&st, &s, cue_idx, at, text).await
}

#[tauri::command]
pub async fn agent_history(st: St<'_>, media_id: String) -> Res<Vec<crate::llm::agent::ChatMessage>> {
    crate::llm::agent::history(&st, &media_id).await
}

/// Model, effort and the film chat's running token/dollar totals, for the footer under the input.
#[tauri::command]
pub async fn agent_usage(st: St<'_>, media_id: String) -> Res<crate::llm::agent::ChatUsage> {
    crate::llm::agent::usage(&st, &media_id).await
}

#[tauri::command]
pub async fn llm_monthly_usage(st: St<'_>, days: Option<u32>) -> Res<crate::llm::usage::MonthlyUsage> {
    let days = days.unwrap_or(30);
    st.db(move |c| crate::llm::usage::query_monthly(c, days)).await
}

/// Queues the chosen words of a proposal for Anki; jobs own their cards from here on.
#[tauri::command]
pub async fn cards_add(st: St<'_>, proposal_id: i64, indices: Vec<usize>) -> Res<()> {
    crate::anki::jobs::enqueue_proposal(&st, proposal_id, indices).await
}

/// Cancels the jobs a dismissed proposal still owns.
#[tauri::command]
pub async fn cards_dismiss(st: St<'_>, proposal_id: i64) -> Res<()> {
    crate::anki::jobs::dismiss_proposal(&st, proposal_id).await
}

#[tauri::command]
pub async fn cards_job_create(
    st: St<'_>,
    media_id: String,
    cue_idx: u32,
    span: Option<String>,
    audio_index: u32,
    sub_offset: f64,
    mode: String,
) -> Res<crate::anki::jobs::CardJob> {
    crate::anki::jobs::cards_job_create(&st, media_id, cue_idx, span, audio_index, sub_offset, mode).await
}

#[tauri::command]
pub async fn cards_jobs(st: St<'_>, cursor: Option<crate::anki::jobs::JobCursor>) -> Res<crate::anki::jobs::CardJobPage> {
    crate::anki::jobs::cards_jobs(&st, cursor).await
}

#[tauri::command]
pub async fn cards_job_get(st: St<'_>, job_id: String) -> Res<crate::anki::jobs::CardJob> {
    crate::anki::jobs::cards_job_get(&st, job_id).await
}

#[tauri::command]
pub async fn cards_job_hold(st: St<'_>, job_id: String, client_id: String, held: bool) -> Res<crate::anki::jobs::CardJob> {
    crate::anki::jobs::cards_job_hold(&st, job_id, client_id, held).await
}

#[tauri::command]
pub async fn cards_job_cancel(st: St<'_>, job_id: String, revision: u64) -> Res<crate::anki::jobs::CardJob> {
    crate::anki::jobs::cards_job_cancel(&st, job_id, revision).await
}

#[tauri::command]
pub async fn cards_job_edit(st: St<'_>, job_id: String, refresh: bool) -> Res<crate::anki::jobs::CardJobEditor> {
    crate::anki::jobs::cards_job_edit(&st, job_id, refresh).await
}

#[tauri::command]
pub async fn cards_job_close_edit(st: St<'_>, job_id: String) -> Res<crate::anki::jobs::CardJob> {
    crate::anki::jobs::close_edit(&st, &job_id).await
}

#[tauri::command]
pub async fn cards_job_preview(
    st: St<'_>,
    job_id: String,
    revision: u64,
    draft: crate::anki::cards::WordDraft,
    field_values: Option<std::collections::BTreeMap<String, String>>,
) -> Res<crate::anki::preview::CardPreview> {
    crate::anki::jobs::cards_job_preview(&st, job_id, revision, draft, field_values).await
}

#[tauri::command]
pub async fn cards_job_image(st: St<'_>, job_id: String, revision: u64, prompt: String) -> Res<crate::anki::jobs::CardJobEditor> {
    crate::anki::jobs::cards_job_image(&st, job_id, revision, prompt).await
}

#[tauri::command]
pub async fn cards_job_save(
    st: St<'_>,
    job_id: String,
    revision: u64,
    draft: crate::anki::cards::WordDraft,
    field_values: Option<std::collections::BTreeMap<String, String>>,
    baseline_fields: Option<std::collections::BTreeMap<String, String>>,
) -> Res<crate::anki::jobs::CardJob> {
    crate::anki::jobs::cards_job_save(&st, job_id, revision, draft, field_values, baseline_fields).await
}

#[tauri::command]
pub async fn cards_job_delete(st: St<'_>, job_id: String) -> Res<crate::anki::jobs::CardJob> {
    crate::anki::jobs::cards_job_delete(&st, job_id).await
}

#[tauri::command]
pub async fn cards_job_retry(st: St<'_>, job_id: String) -> Res<crate::anki::jobs::CardJob> {
    crate::anki::jobs::cards_job_retry(&st, job_id).await
}

#[tauri::command]
pub async fn anki_refresh(st: St<'_>) -> Res<()> {
    crate::anki::index::refresh(&st).await;
    Ok(())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnkiStatus {
    pub ok: bool,
    pub checked_at: i64,
    pub error: Option<String>,
    pub index_count: usize,
    pub index_updated_at: Option<i64>,
    pub queued_cards: u32,
}

fn count_queued_cards(c: &rusqlite::Connection) -> rusqlite::Result<u32> {
    c.query_row(
        "SELECT count(*) FROM card_job WHERE state IN ('grace','queued','drafting','generating','committing','resolving','failed','interrupted')",
        [],
        |r| r.get(0),
    )
}

fn parse_anki_version(probe: Result<serde_json::Value, crate::anki::connect::AnkiError>) -> (bool, Option<String>) {
    match probe {
        Ok(v) if v.as_i64().is_some() => (true, None),
        Ok(_) => (false, Some("AnkiConnect version: ответ не число".into())),
        Err(e) => (false, Some(e.to_string())),
    }
}

#[tauri::command]
pub async fn anki_status(st: St<'_>) -> Res<AnkiStatus> {
    let url = st.cfg().anki.url.clone();
    let probe = crate::anki::connect::Client::new(&st.http, &url)
        .call("version", serde_json::json!({}), std::time::Duration::from_secs(3))
        .await;
    let checked_at = now();
    let (ok, error) = parse_anki_version(probe);
    let (index_count, index_updated_at) = {
        let s = st.anki.lock().unwrap_or_else(|e| e.into_inner());
        (s.cards.len(), s.updated_at)
    };
    let queued_cards = st.db(count_queued_cards).await?;
    Ok(AnkiStatus { ok, checked_at, error, index_count, index_updated_at, queued_cards })
}

#[tauri::command]
pub async fn tts_preview(voice: String, text: Option<String>) -> Res<String> {
    crate::setup::validate_tts_voice(&voice)?;
    let text = text.unwrap_or_else(|| "It'll bring him joy.".into());
    crate::anki::tts::preview(&voice, &text).await
}

/// Decks with card counts and note types with their fields, for the settings dialog's lists.
#[tauri::command]
pub async fn anki_catalog(st: St<'_>) -> Res<crate::anki::connect::Catalog> {
    let url = st.cfg().anki.url.clone();
    let client = crate::anki::connect::Client::new(&st.http, &url);
    client.catalog().await.map_err(|e| {
        crate::logs::log("app", &crate::logs::redact(&format!("anki catalog: {e}")));
        "Anki не запущен или не отвечает".into()
    })
}

/// Note types the known-words index reads, with the fields it picked. Refreshed on every `anki:index`.
#[tauri::command]
pub fn anki_index_models(st: St<'_>) -> Vec<crate::anki::index::IndexModel> {
    st.anki.lock().unwrap().models.clone()
}

/// Fields, template and CSS of one note type; the built-in constants when Anki does not have it yet.
#[tauri::command]
pub async fn anki_note_type(st: St<'_>, name: String) -> Res<crate::anki::note_type::NoteTypeView> {
    let url = st.cfg().anki.url.clone();
    let client = crate::anki::connect::Client::new(&st.http, &url);
    crate::anki::note_type::view(&client, &name).await.map_err(|e| format!("{e:#}"))
}

/// The sample draft the settings dialog previews when no card is being made.
fn sample_draft() -> crate::anki::cards::WordDraft {
    crate::anki::cards::WordDraft {
        word: "bring".into(),
        translation: "доставить, принести".into(),
        word_type: "verb".into(),
        cloze_sentence: "It'll {{c1::bring}} him joy.".into(),
        full_sentence: "It'll bring him joy.".into(),
        sentence_translation: "Это доставит ему радость.".into(),
        image_prompt: "A smiling man receiving a gift".into(),
    }
}

/// Preview of one card: unsaved `anki`/`draft`/`images`/`tutor` are allowed, so the settings dialog
/// and the add-card modal see exactly the route that saving would use.
#[tauri::command]
pub async fn cards_preview(
    st: St<'_>,
    anki: Option<crate::config::Anki>,
    draft: Option<crate::anki::cards::WordDraft>,
    media_id: Option<String>,
    cue_idx: Option<u32>,
    images: Option<crate::config::Images>,
    tutor: Option<crate::config::Tutor>,
) -> Res<crate::anki::preview::CardPreview> {
    let cfg = st.cfg();
    let anki = anki.unwrap_or_else(|| cfg.anki.clone());
    let draft = draft.unwrap_or_else(sample_draft);
    let images_cfg = images.unwrap_or_else(|| cfg.images.clone());
    let tutor_cfg = tutor.unwrap_or_else(|| cfg.tutor.clone());
    crate::setup::validate_anki(&anki)?;
    crate::setup::validate_tutor(&tutor_cfg)?;
    crate::setup::validate_images(&images_cfg, &tutor_cfg)?;
    let client = crate::anki::connect::Client::new(&st.http, &anki.url);
    let route = crate::anki::images::resolve_route(&st, &images_cfg, &tutor_cfg).await.map_err(|e| e.public_text())?;
    let media = match (media_id, cue_idx) {
        (Some(m), Some(ci)) => Some(crate::anki::jobs::preview_context(&st, &m, ci).await?),
        (None, None) => None,
        _ => return Err("Укажите фильм и реплику вместе".into()),
    };
    let media_ref = media.as_ref().map(|(m, c)| (m, c));
    crate::anki::preview::build(&st, &client, &anki, &draft, media_ref, &route).await
}

/// The enabled providers, in order, without credentials: what the settings dialog shows and tests.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedImage {
    pub key: String,
    pub data_url: String,
    pub provider: String,
    pub model: String,
}

#[tauri::command]
pub async fn images_route(
    st: St<'_>,
    images: Option<crate::config::Images>,
    tutor: Option<crate::config::Tutor>,
) -> Res<crate::anki::images::ImageRouteView> {
    let cfg = st.cfg();
    let images = images.unwrap_or_else(|| cfg.images.clone());
    let tutor = tutor.unwrap_or_else(|| cfg.tutor.clone());
    crate::setup::validate_tutor(&tutor)?;
    crate::setup::validate_images(&images, &tutor)?;
    let route = crate::anki::images::resolve_route(&st, &images, &tutor).await.map_err(|e| e.public_text())?;
    Ok(crate::anki::images::ImageRouteView::of(&route))
}

#[tauri::command]
pub async fn images_omp_agent_models() -> Res<std::collections::BTreeMap<String, Vec<String>>> {
    crate::anki::images::omp_agent_models().await
}

#[tauri::command]
pub async fn images_omp_image_models() -> Res<std::collections::BTreeMap<String, Vec<String>>> {
    crate::anki::images::omp_image_models().await
}

/// Generates one picture through the whole unsaved route; it lands in the same cache the add uses.
#[tauri::command]
pub async fn images_generate(
    st: St<'_>,
    prompt: String,
    images: Option<crate::config::Images>,
    tutor: Option<crate::config::Tutor>,
) -> Res<GeneratedImage> {
    let cfg = st.cfg();
    let images = images.unwrap_or_else(|| cfg.images.clone());
    let tutor = tutor.unwrap_or_else(|| cfg.tutor.clone());
    crate::setup::validate_tutor(&tutor)?;
    crate::setup::validate_images(&images, &tutor)?;
    if prompt.trim().is_empty() {
        return Err("Укажите промпт картинки".into());
    }
    let route = crate::anki::images::resolve_route(&st, &images, &tutor).await.map_err(|e| e.public_text())?;
    let cancel = tokio_util::sync::CancellationToken::new();
    let asset = crate::anki::images::generate(&st, &route, &prompt, &cancel, None).await.map_err(|e| e.public_text())?;
    let data_url = crate::anki::images::data_url(&asset.path)?;
    Ok(GeneratedImage { key: asset.key, data_url, provider: asset.provider, model: asset.model })
}

#[tauri::command]
pub async fn tutor_import_script(st: St<'_>, media_id: String) -> Res<TutorImport> {
    crate::tutor::api::import_script(&st, &media_id).await.map(|id| TutorImport { id }).map_err(|e| e.to_string())
}

#[derive(serde::Serialize)]
pub struct TutorImport { pub id: i64 }

#[tauri::command]
pub async fn patterns_exposure(st: St<'_>, media_id: String, cue_idx: u32) -> Res<()> {
    st.db(move |c| {
        c.execute("INSERT OR IGNORE INTO exposure(pattern_id,media_id,cue_idx,seen_at) SELECT pattern_id,media_id,cue_idx,?3 FROM cue_pattern WHERE media_id=?1 AND cue_idx=?2", rusqlite::params![media_id, cue_idx, now()])?;
        Ok(())
    }).await
}

#[derive(serde::Serialize)]
pub struct PatternStat { pub id: String, pub count: i64, pub status: Option<String> }

#[tauri::command]
pub async fn patterns_stats(st: St<'_>) -> Res<Vec<PatternStat>> {
    st.db(|c| {
        let mut counts = std::collections::HashMap::new();
        for r in c.prepare("SELECT pattern_id,count(*) FROM exposure GROUP BY pattern_id")?.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (k, v) = r?;
            counts.insert(k, v);
        }
        let mut states = std::collections::HashMap::new();
        for r in c.prepare("SELECT pattern_id,status FROM pattern_state")?.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (k, v) = r?;
            states.insert(k, v);
        }
        Ok(crate::patterns::PATTERNS.iter().map(|p| PatternStat { id: p.id.clone(), count: counts.get(&p.id).copied().unwrap_or(0), status: states.get(&p.id).cloned() }).collect())
    }).await
}

#[tauri::command]
pub async fn patterns_set_status(st: St<'_>, id: String, status: String) -> Res<()> {
    if !matches!(status.as_str(), "learning" | "known" | "none") {
        return Err("status: learning|known|none".into());
    }
    st.db(move |c| {
        if status == "none" {
            c.execute("DELETE FROM pattern_state WHERE pattern_id=?1", [&id])?;
        } else {
            c.execute("INSERT OR REPLACE INTO pattern_state VALUES(?1,?2,?3)", rusqlite::params![id, status, now()])?;
        }
        Ok(())
    })
    .await
}

#[derive(serde::Serialize)]
pub struct Occurrence { pub idx: u32, pub text: String }

#[tauri::command]
pub async fn patterns_occurrences(st: St<'_>, media_id: String, pattern_id: String) -> Res<Vec<Occurrence>> {
    st.db(move |c| {
        c.prepare("SELECT c.idx,c.text FROM cue_pattern p JOIN cue c ON c.media_id=p.media_id AND c.idx=p.cue_idx WHERE p.media_id=?1 AND p.pattern_id=?2 ORDER BY c.idx")?
            .query_map(rusqlite::params![media_id, pattern_id], |r| Ok(Occurrence { idx: r.get(0)?, text: r.get(1)? }))?
            .collect()
    }).await
}

#[tauri::command]
pub async fn watch_tick(st: St<'_>, media_id: String, delta_sec: u32) -> Res<()> {
    let ts = now();
    st.db(move |c| {
        crate::stats::record_watch_tick(c, &media_id, delta_sec, ts)?;
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn friction_record(
    st: St<'_>,
    media_id: String,
    cue_idx: u32,
    kind: String,
    span: Option<String>,
) -> Res<()> {
    let ts = now();
    let res: Result<(), String> = st
        .db(move |c| Ok(crate::stats::record_friction(c, &media_id, cue_idx, &kind, span.as_deref(), ts)))
        .await?;
    res
}

#[tauri::command]
pub async fn known_words_list(st: St<'_>) -> Res<Vec<crate::stats::KnownWord>> {
    st.db(crate::stats::list_known_words).await
}

#[tauri::command]
pub async fn known_word_set(st: St<'_>, word: String, known: bool) -> Res<crate::stats::KnownWordResult> {
    let ts = now();
    let res: Result<crate::stats::KnownWordResult, String> = st
        .db(move |c| Ok(crate::stats::set_known_word(c, &word, known, ts)))
        .await?;
    res
}

#[tauri::command]
pub async fn stats_overview(st: St<'_>, period: Option<String>) -> Res<crate::stats::StatsOverview> {
    crate::stats::overview_for(&st, period).await
}

#[tauri::command]
pub async fn stats_pattern_examples(
    st: St<'_>,
    pattern_id: String,
    limit: Option<usize>,
) -> Res<Vec<crate::stats::PatternFilmExample>> {
    let lim = limit.unwrap_or(15);
    st.db(move |c| crate::stats::query_pattern_examples(c, &pattern_id, lim)).await
}

#[tauri::command]
pub async fn notifications_list(st: St<'_>) -> Res<Vec<crate::notify::Notification>> {
    crate::notify::list(&st).await
}

#[tauri::command]
pub fn notifications_push(st: St<'_>, level: crate::notify::Level, message: String) -> Res<crate::notify::Notification> {
    crate::notify::push(&st, level, message)
}

#[tauri::command]
pub async fn notifications_remove(st: St<'_>, id: i64) -> Res<()> {
    crate::notify::remove(&st, id).await?;
    crate::logs::log("events", &format!("notify removed #{id}"));
    Ok(())
}

#[tauri::command]
pub async fn notifications_clear(st: St<'_>) -> Res<()> {
    crate::notify::clear(&st).await?;
    crate::logs::log("events", "notify cleared");
    Ok(())
}

/// Interaction log lines batched by the frontend; same file and timestamp format as the backend's own.
#[tauri::command]
pub fn log_events(lines: Vec<String>) {
    for l in &lines {
        crate::logs::log("events", l);
    }
}

#[cfg(test)]
mod tests {
    use super::{annot_badge, count_queued_cards, parse_anki_version, query_recent_media, resolve_allowed_dir, validate_external_url};

    #[test]
    fn annot_badge_rules() {
        assert_eq!(annot_badge(0, None, 0, 0), "noSubs");
        assert_eq!(annot_badge(100, Some("off"), 3, 0), "off");
        assert_eq!(annot_badge(100, Some("on"), 3, 0), "done");
        assert_eq!(annot_badge(100, None, 0, 0), "new");
        assert_eq!(annot_badge(100, Some("on"), 2, 1), "failed");
        assert_eq!(annot_badge(100, Some("on"), 1, 0), "partial");
    }

    #[test]
    fn resolve_allowed_dir_accepts_only_config_and_logs() {
        let cfg = crate::config::config_dir();
        assert_eq!(resolve_allowed_dir("config").unwrap(), cfg);
        assert_eq!(resolve_allowed_dir("logs").unwrap(), cfg.join("logs"));
        for bad in ["", "cache", "tmp", "../", "/etc", "Config"] {
            assert!(resolve_allowed_dir(bad).is_err(), "expected {bad:?} to be rejected");
        }
    }

    #[test]
    fn validate_external_url_allows_only_https() {
        assert_eq!(validate_external_url("https://example.com/a?b=1").unwrap().as_str(), "https://example.com/a?b=1");
        assert_eq!(validate_external_url("https://example.com/?a=1&b=2").unwrap().as_str(), "https://example.com/?a=1&b=2");
        for bad in [
            "",
            "not a url",
            "http://example.com",
            "http://127.0.0.1:47800",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://",
            "https://user:pass@example.com",
            "https://user@example.com",
            "https://:pass@example.com",
        ] {
            assert!(validate_external_url(bad).is_err(), "expected {bad:?} to be rejected");
        }
    }

    #[test]
    fn anki_status_version_validation() {
        assert_eq!(parse_anki_version(Ok(serde_json::json!(6))), (true, None));
        let (ok, err) = parse_anki_version(Ok(serde_json::json!("6")));
        assert!(!ok);
        assert!(err.unwrap().contains("не число"));
        let (ok, err) = parse_anki_version(Ok(serde_json::Value::Null));
        assert!(!ok);
        assert!(err.is_some());
        let (ok, err) = parse_anki_version(Err(crate::anki::connect::AnkiError::Refused("refused".into())));
        assert!(!ok);
        assert_eq!(err.as_deref(), Some("refused"));
    }

    #[test]
    fn recent_media_includes_year_sub_source_cards_count_and_updated_at() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::init(&c).unwrap();
        c.execute(
            "INSERT INTO media(id,kind,source_url,title,original_title,year,updated_at) VALUES
             ('m1','lampa','http://x','Фильм 1','Film 1',2024,300),
             ('m2','lampa','http://y','Фильм 2','Film 2',2023,200),
             ('m3','lampa','http://z','Фильм 3','Film 3',2022,100)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO cue(media_id,idx,start,end,text) VALUES
             ('m1',0,0.0,1.0,'Hi'),
             ('m2',0,0.0,1.0,'Hey')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO subtitle_source(media_id,kind,label,exact,file_path,fetched_at,ref) VALUES
             ('m1','opensubtitles','en.srt',1,'/tmp/en1.srt',100,'opensubtitles:1'),
             ('m2','sidecar','tor.srt',1,'/tmp/en2.srt',100,'torrserver:2'),
             ('m3','opensubtitles','empty.srt',1,'/tmp/en3.srt',100,'opensubtitles:3')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO card_job(id,origin,media_id,cue_idx,state,context_json,created_at,updated_at) VALUES
             ('j1','quick','m1',0,'added','{}',1,1),
             ('j2','quick','m1',1,'queued','{}',2,2),
             ('j3','quick','m1',2,'cancelled','{}',3,3),
             ('j4','quick','m1',3,'deleted','{}',4,4)",
            [],
        )
        .unwrap();

        let items = query_recent_media(&c, 47800).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].media_id, "m1");
        assert_eq!(items[0].year, Some(2024));
        assert_eq!(items[0].sub_source.as_deref(), Some("opensubtitles"));
        assert_eq!(items[0].cards_count, 2);
        assert_eq!(items[0].updated_at, 300);

        assert_eq!(items[1].media_id, "m2");
        assert_eq!(items[1].sub_source.as_deref(), Some("torrserver"));

        assert_eq!(items[2].media_id, "m3");
        assert_eq!(items[2].sub_source, None);

        assert_eq!(count_queued_cards(&c).unwrap(), 1);
    }

    #[test]
    fn valid_position_rejects_non_finite_and_negative() {
        assert_eq!(super::valid_position(0.0).unwrap(), 0.0);
        assert_eq!(super::valid_position(42.5).unwrap(), 42.5);
        for bad in [-0.01, -100.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(super::valid_position(bad).is_err(), "expected {bad} to fail");
        }
    }

    #[test]
    fn read_bounded_file_rejects_oversized_files() {
        let dir = std::env::temp_dir().join(format!("ss-cmd-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("ok.srt");
        let big = dir.join("big.srt");
        std::fs::write(&small, b"1\n00:00:00,000 --> 00:00:01,000\nHi\n").unwrap();
        std::fs::write(&big, vec![b'a'; 1024]).unwrap();
        assert!(super::read_bounded_file(small.to_str().unwrap(), 100).is_ok());
        assert!(super::read_bounded_file(big.to_str().unwrap(), 100).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
