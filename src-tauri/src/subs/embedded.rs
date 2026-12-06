//! Subtitles stored inside the video file: the Matroska Cues are read once, then only the blocks
//! of one track, so playback can start as soon as the beginning of the track has arrived.
//!
//! Cues are always fetched in time order from the first unloaded one, and new rows are only ever
//! appended at the tail, so `cue.idx` stays the start-time rank that the rest of the app keys on.

use super::{acquire, mkv, parse::RawCue, store, torrserver};
use crate::{
    llm::annotate,
    session::{self, Session},
    state::AppState,
    types::{set_state, EmbeddedState, SubsStatus},
};
use futures_util::stream::{self, StreamExt};
use reqwest::header::{CONTENT_RANGE, RANGE};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
    time::Duration,
};
use tauri::Emitter;
use tokio_util::sync::CancellationToken;

/// Cues further from the resume point than this are left for the background load.
const HEAD_SECS: f64 = 600.0;
/// One read holds the block header and 4 KiB of text; a longer block is then re-read whole.
const WINDOW: u64 = 4096 + 7;
const MAX_INFO: u64 = 4096;
const MAX_TRACKS: u64 = 1 << 20;
const MAX_CUES: u64 = 16 << 20;
/// Upper bound on one Cluster read when `CueRelativePosition` is absent (Matroska v2).
const MAX_CLUSTER: u64 = 32 << 20;
/// Typical Cluster span used to estimate downloads when `CueRelativePosition` is absent.
const EST_CLUSTER_BYTES: u64 = 2 << 20;
/// Bounded per-load cache of parsed clusters, so multiple cues in one cluster share a single read.
const CLUSTER_CACHE_CAP: usize = 16;
/// Length of each piece-end tail read used to force TorrServer to finish a partial piece.
const PIECE_TAIL_BYTES: u64 = 16;
/// Upper bound on piece-tail warm-up reads for a single retry.
const MAX_WARM_PIECES: usize = 16;
/// TorrServer downloads a whole torrent piece per read; this is the usual size when it does not say.
const PIECE_FALLBACK: u64 = 4 << 20;
/// A plain HTTP source has no pieces: only the block itself is transferred.
const PIECE_PLAIN: u64 = 4096;

/// The file itself: everything the reader learns before it looks at a single block.
pub struct File {
    pub seg_data: u64,
    /// Seconds per timestamp tick.
    pub scale: f64,
    /// Bytes one read in a new place costs (a torrent piece, or the read itself).
    pub piece: u64,
    /// Total file size from the HTTP `Content-Range` header, used to clamp piece-end reads at EOF.
    pub file_size: Option<u64>,
    pub tracks: Vec<mkv::TextTrack>,
    /// The whole Cues body, so another track's cues parse without a second read.
    pub cues_body: Vec<u8>,
}

/// The file plus the cues of one track, in time order.
pub struct Index {
    pub track: mkv::TextTrack,
    pub cues: Vec<mkv::CueRef>,
    pub file: Arc<File>,
}

impl File {
    fn index(self: &Arc<Self>, track: &mkv::TextTrack) -> Result<Index, String> {
        let cues = mkv::parse_cues(&self.cues_body, self.seg_data, track.number, self.scale);
        if cues.len() < 20 {
            return Err("у встроенных субтитров нет индекса блоков".into());
        }
        Ok(Index { track: track.clone(), cues, file: self.clone() })
    }
}

fn label(t: &mkv::TextTrack) -> String {
    let lang = t.lang.to_uppercase();
    if t.name.is_empty() { lang } else { format!("{lang} · {}", t.name) }
}

/// `ENG · US` style name of a track, for the modal and the chooser.
pub fn track_label(t: &mkv::TextTrack) -> String {
    label(t)
}

fn elem_header(b: &[u8]) -> Result<(usize, u64), String> {
    let h = mkv::elem_header(b).ok_or("битый заголовок Matroska")?;
    if !h.known {
        return Err("неизвестный размер элемента Matroska".into());
    }
    Ok((h.body, h.size))
}

/// Validates a 16-byte Cluster header: must be a `CLUSTER` element with a known size `1..=MAX_CLUSTER`.
fn cluster_header(b: &[u8]) -> Result<(usize, u64), String> {
    let h = mkv::elem_header(b).ok_or("битый заголовок кластера Matroska")?;
    if h.id != mkv::CLUSTER {
        return Err("неожиданный элемент вместо кластера Matroska".into());
    }
    if !h.known {
        return Err("неизвестный размер кластера Matroska".into());
    }
    if h.size == 0 || h.size > MAX_CLUSTER {
        return Err(format!("неожиданный размер кластера Matroska: {}", h.size));
    }
    Ok((h.body, h.size))
}

/// Extracts `<total>` from an HTTP `Content-Range: bytes <start>-<end>/<total>` header.
fn parse_content_range_total(header: &str) -> Option<u64> {
    let trimmed = header.trim();
    let (unit, tail) = trimmed.split_once(char::is_whitespace)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range, total) = tail.trim().split_once('/')?;
    if range == "*" || total == "*" {
        return None;
    }
    let (start, end) = range.split_once('-')?;
    let start: u64 = start.trim().parse().ok()?;
    let end: u64 = end.trim().parse().ok()?;
    let total: u64 = total.trim().parse().ok()?;
    if start > end || end >= total {
        return None;
    }
    Some(total)
}

/// Computes `(start, len)` 16-byte tail reads at the end of every torrent piece touched by
/// `[from, from + span)`. Reading the tail byte forces TorrServer MatriX to finish downloading a
/// partially cached piece instead of returning `0x00` holes and dropping priority.
fn piece_tail_ranges(from: u64, span: u64, piece: u64, file_size: Option<u64>) -> Vec<(u64, u64)> {
    if piece <= PIECE_PLAIN || span == 0 {
        return Vec::new();
    }
    if let Some(total) = file_size {
        if total == 0 || from >= total {
            return Vec::new();
        }
    }
    let mut range_end = from.saturating_add(span - 1);
    if let Some(total) = file_size {
        range_end = range_end.min(total - 1);
    }
    let first_p = from / piece;
    let last_p = range_end / piece;
    let mut out = Vec::new();
    for p in (first_p..=last_p).take(MAX_WARM_PIECES) {
        let Some(piece_start) = p.checked_mul(piece) else { break };
        let mut piece_end = match p.checked_add(1).and_then(|n| n.checked_mul(piece)) {
            Some(next) => next - 1,
            None => u64::MAX,
        };
        if let Some(total) = file_size {
            piece_end = piece_end.min(total - 1);
        }
        if piece_end < piece_start {
            break;
        }
        let tail_start = piece_end.saturating_sub(PIECE_TAIL_BYTES - 1).max(piece_start);
        let tail_len = piece_end - tail_start + 1;
        out.push((tail_start, tail_len));
    }
    out
}

async fn read_range_with_total(
    http: &reqwest::Client,
    src: &str,
    from: u64,
    len: u64,
) -> Result<(Vec<u8>, Option<u64>), String> {
    let span = len.max(1);
    let cap = usize::try_from(span).map_err(|_| "слишком большой диапазон чтения Matroska".to_string())?;
    let to = from
        .checked_add(span - 1)
        .ok_or_else(|| "диапазон чтения выходит за пределы файла".to_string())?;
    let r = http
        .get(src)
        .header(RANGE, format!("bytes={from}-{to}"))
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    if r.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        return Err("сервер не поддерживает Range".into());
    }
    let total = r
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_range_total);
    let body = super::sidecar::read_bounded(r, cap).await.map_err(|e| e.to_string())?;
    Ok((body, total))
}

async fn read_range(http: &reqwest::Client, src: &str, from: u64, len: u64) -> Result<Vec<u8>, String> {
    Ok(read_range_with_total(http, src, from, len).await?.0)
}

async fn warm_pieces(http: &reqwest::Client, src: &str, from: u64, span: u64, piece: u64, file_size: Option<u64>) {
    for (start, len) in piece_tail_ranges(from, span, piece, file_size) {
        let _ = read_range(http, src, start, len).await;
    }
}

fn is_zero_range(buf: &[u8]) -> bool {
    buf.is_empty() || mkv::starts_with_zero_hole(buf)
}

fn zero_range_error(is_torrserver: bool) -> String {
    if is_torrserver {
        "TorrServer вернул пустые данные (нули) — не хватает кеша; увеличьте размер кеша TorrServer или выберите внешние субтитры".into()
    } else {
        "источник вернул пустые данные вместо блока субтитров".into()
    }
}

/// Body of the element whose header starts at `at`: from the already-read head, else one header
/// read and one body read. `max` bounds the element size.
async fn body_at(http: &reqwest::Client, src: &str, at: u64, head: &[u8], max: u64) -> Result<Vec<u8>, String> {
    if let Some(buf) = usize::try_from(at).ok().and_then(|off| head.get(off..)) {
        if let Ok((hn, size)) = elem_header(buf) {
            if size > 0 && size <= max {
                if let Some(end) = usize::try_from(size).ok().and_then(|sz| hn.checked_add(sz)) {
                    if let Some(body) = buf.get(hn..end) {
                        return Ok(body.to_vec());
                    }
                }
            }
        }
    }
    let is_ts = torrserver::target(src).is_some();
    let hdr = read_range(http, src, at, 16).await?;
    if is_zero_range(&hdr) {
        return Err(zero_range_error(is_ts));
    }
    let (hn, size) = elem_header(&hdr)?;
    if size == 0 || size > max {
        return Err(format!("неожиданный размер элемента Matroska: {size}"));
    }
    let next = at
        .checked_add(hn as u64)
        .ok_or_else(|| "смещение элемента Matroska переполнено".to_string())?;
    let body = read_range(http, src, next, size).await?;
    if is_zero_range(&body) {
        return Err(zero_range_error(is_ts));
    }
    Ok(body)
}

async fn get_or_cache_ok<F, Fut>(
    cell: &tokio::sync::OnceCell<Result<Arc<Index>, String>>,
    loader: F,
) -> Result<Arc<Index>, String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Index, String>>,
{
    let stored = cell
        .get_or_try_init(|| async move { loader().await.map(Arc::new).map(Ok::<_, String>) })
        .await?;
    stored.clone()
}

/// Reads the file header, Tracks and Cues once per session and builds the index of one track.
pub async fn index(st: &Arc<AppState>, s: &Arc<Session>, track: Option<u64>) -> Result<Arc<Index>, String> {
    if !(s.src.starts_with("http://") || s.src.starts_with("https://")) {
        return Err("встроенные субтитры бывают только у http(s)-источников".into());
    }
    let base = get_or_cache_ok(&s.embedded_index, || read_index(st, s)).await?;
    let Some(track) = track else { return Ok(base) };
    if base.track.number == track {
        return Ok(base);
    }
    let Some(t) = base.file.tracks.iter().find(|t| t.number == track) else {
        return Err("в файле нет такой дорожки субтитров".into());
    };
    base.file.index(t).map(Arc::new)
}

async fn read_index(st: &Arc<AppState>, s: &Arc<Session>) -> Result<Index, String> {
    let (head_bytes, file_size) = read_range_with_total(&st.http, &s.src, 0, 64 * 1024).await?;
    if is_zero_range(&head_bytes) {
        return Err(zero_range_error(torrserver::target(&s.src).is_some()));
    }
    let mut head = mkv::parse_head(&head_bytes).map_err(|e| e.to_string())?;
    if head.cues.is_none() {
        // The first SeekHead can name a second one deeper in the file.
        if let Some(more) = head.more {
            let body = body_at(&st.http, &s.src, more, &head_bytes, MAX_INFO).await?;
            mkv::merge_seek_head(&mut head, &body);
        }
    }
    let scale = match head.info {
        Some((at, _)) => mkv::parse_scale(&body_at(&st.http, &s.src, at, &head_bytes, MAX_INFO).await?),
        None => mkv::parse_scale(&[]),
    };
    let tracks = match head.tracks {
        Some((at, _)) => mkv::parse_tracks(&body_at(&st.http, &s.src, at, &head_bytes, MAX_TRACKS).await?),
        None => vec![],
    };
    let english = mkv::pick_track(&tracks);
    if english.is_empty() {
        return Err("в файле нет встроенных английских субтитров".into());
    }
    let (at, _) = head.cues.ok_or("в файле нет индекса Cues")?;
    let cues_body = body_at(&st.http, &s.src, at, &head_bytes, MAX_CUES).await?;
    let piece = if torrserver::target(&s.src).is_some() {
        torrserver::piece_length(st, &s.src).await.unwrap_or(PIECE_FALLBACK)
    } else {
        PIECE_PLAIN
    };
    let file = Arc::new(File { seg_data: head.seg_data, scale, piece, file_size, tracks, cues_body });
    let mut last_err = "в файле нет встроенных английских субтитров".to_string();
    for t in mkv::pick_track(&file.tracks) {
        match file.index(t) {
            Ok(idx) => return Ok(idx),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Bytes one full load costs and bytes the part before `until` costs:
/// - On piece-based sources (`piece > PIECE_PLAIN`), counts distinct pieces touched by each cue
///   (`cluster + rel` for Matroska v4, or `[cluster, cluster + EST_CLUSTER_BYTES)` for Matroska v2).
/// - On plain HTTP (`piece <= PIECE_PLAIN`), counts `piece` per distinct 4 KiB window for
///   `rel: Some` and `EST_CLUSTER_BYTES` per distinct cluster for `rel: None`.
pub fn estimate(cues: &[mkv::CueRef], from: usize, until: f64, piece: u64) -> (u64, u64) {
    let piece = piece.max(1);
    let (mut all_pieces, mut head_pieces): (HashSet<u64>, HashSet<u64>) = (HashSet::new(), HashSet::new());
    let (mut all_clusters, mut head_clusters): (HashSet<u64>, HashSet<u64>) = (HashSet::new(), HashSet::new());
    for c in cues.iter().skip(from) {
        let in_head = c.time < until;
        match c.rel {
            Some(rel) => {
                let p = c.cluster.saturating_add(rel) / piece;
                all_pieces.insert(p);
                if in_head {
                    head_pieces.insert(p);
                }
            }
            None if piece > PIECE_PLAIN => {
                let first_p = c.cluster / piece;
                let last_p = c.cluster.saturating_add(EST_CLUSTER_BYTES - 1) / piece;
                for p in first_p..=last_p {
                    all_pieces.insert(p);
                    if in_head {
                        head_pieces.insert(p);
                    }
                }
            }
            None => {
                all_clusters.insert(c.cluster);
                if in_head {
                    head_clusters.insert(c.cluster);
                }
            }
        }
    }
    let all_bytes = (all_pieces.len() as u64)
        .saturating_mul(piece)
        .saturating_add((all_clusters.len() as u64).saturating_mul(EST_CLUSTER_BYTES));
    let head_bytes = (head_pieces.len() as u64)
        .saturating_mul(piece)
        .saturating_add((head_clusters.len() as u64).saturating_mul(EST_CLUSTER_BYTES));
    (all_bytes, head_bytes)
}

/// Where the film may start: cues up to `HEAD_SECS` after the resume point, but not past the track.
async fn head_until(st: &AppState, s: &Session, idx: &Index) -> f64 {
    let mid = s.media_id.clone();
    let last: f64 = st
        .db(move |c| c.query_row("SELECT last_position FROM media WHERE id=?1", [&mid], |r| r.get(0)))
        .await
        .unwrap_or(0.0);
    let duration = s.probe.get().map(|p| p.duration).unwrap_or(0.0);
    let resume = session::resume_position(last, s.req.resume_at, duration);
    let end = idx.cues.last().map(|c| c.time).unwrap_or(0.0);
    (resume + HEAD_SECS).min(end)
}

fn state_of(idx: &Index, from: usize, head: f64, stored: u32, loaded_until: f64) -> EmbeddedState {
    let piece = idx.file.piece;
    let (est_bytes, head_bytes) = estimate(&idx.cues, from, head, piece);
    EmbeddedState {
        phase: "loading",
        track: label(&idx.track),
        total_cues: idx.cues.len() as u32,
        loaded_cues: stored,
        loaded_until,
        head_until: head,
        est_bytes,
        head_bytes,
        piece_bytes: piece,
        message: None,
    }
}

fn placeholder_state(
    phase: &'static str,
    track: String,
    total_cues: u32,
    loaded_cues: u32,
    loaded_until: f64,
    message: Option<String>,
) -> EmbeddedState {
    EmbeddedState {
        phase,
        track,
        total_cues,
        loaded_cues,
        loaded_until,
        head_until: loaded_until,
        est_bytes: 0,
        head_bytes: 0,
        piece_bytes: 0,
        message,
    }
}

/// Asks the user before downloading, then starts reading the track from the first cue.
pub async fn start(st: &Arc<AppState>, s: &Arc<Session>, track: Option<u64>, confirmed: bool) -> Option<()> {
    let in_run_token = acquire::current_run_token();
    if s.cancel.is_cancelled() || in_run_token.as_ref().is_some_and(|t| t.is_cancelled()) {
        return None;
    }
    let idx = match index(st, s, track).await {
        Ok(i) => i,
        Err(e) => {
            acquire::warn(st, s, e);
            return None;
        }
    };
    let head = head_until(st, s, &idx).await;
    let mut state = state_of(&idx, 0, head, 0, 0.0);
    if !confirmed {
        state.phase = "confirm";
        set_state(st, s, Some(state.clone()));
        let (tx, rx) = tokio::sync::oneshot::channel();
        *s.embedded_decision.lock().unwrap() = Some(tx);
        let run_tok = in_run_token.clone();
        let accept = tokio::select! {
            answer = rx => answer.unwrap_or(false),
            _ = s.cancel.cancelled() => false,
            _ = async {
                match run_tok {
                    Some(t) => t.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            } => false,
        };
        *s.embedded_decision.lock().unwrap() = None;
        if !accept {
            // Declined: the next subtitle source gets its turn.
            set_state(st, s, None);
            return None;
        }
        state.phase = "loading";
    }
    let _install_guard = acquire::lock_install(&s.id).await;
    if s.cancel.is_cancelled() || in_run_token.as_ref().is_some_and(|t| t.is_cancelled()) {
        set_state(st, s, None);
        return None;
    }
    if in_run_token.is_none() {
        acquire::cancel_in_flight(s);
    }
    let (mid, total, number, name) = (s.media_id.clone(), state.total_cues, idx.track.number, state.track.clone());
    // The previous load must be stopped before its cues are deleted, or it could append them to
    // the new load's table.
    s.embedded_cancel.lock().unwrap().cancel();
    if let Err(e) = st.db(move |c| store::begin_embedded(c, &mid, number, &name, total)).await {
        acquire::warn(st, s, e);
        set_state(st, s, None);
        return None;
    }
    let _ = st.app.emit("subs:offset", serde_json::json!({ "mediaId": s.media_id, "offset": 0.0 }));
    set_state(st, s, Some(state.clone()));
    acquire::status(st, SubsStatus::new(&s.media_id, "downloading").msg("встроенные субтитры"));
    spawn_load(st, s, idx, 0, head, state);
    Some(())
}

fn replace_cancel_token(s: &Session) -> CancellationToken {
    let token = s.cancel.child_token();
    let old = std::mem::replace(&mut *s.embedded_cancel.lock().unwrap(), token.clone());
    old.cancel();
    token
}

async fn resume_inner(st: &Arc<AppState>, s: &Arc<Session>, is_retry: bool) -> Result<(), String> {
    let (track, track_label, next, total, stored, stored_until, token) = {
        let _guard = if is_retry { Some(acquire::lock_install(&s.id).await) } else { None };
        if s.cancel.is_cancelled() {
            return if is_retry { Err("сессия закрыта".into()) } else { Ok(()) };
        }
        if is_retry
            && s.embedded
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|e| e.phase == "loading" || e.phase == "confirm")
        {
            return Ok(());
        }
        let mid = s.media_id.clone();
        let info = st.db(move |c| store::embedded_load_info(c, &mid)).await?;
        let Some((track, track_label, next, total)) = info else {
            return if is_retry {
                Err("нет прерванной загрузки встроенных субтитров".into())
            } else {
                Ok(())
            };
        };
        let mid = s.media_id.clone();
        let (stored, stored_until) = st.db(move |c| stored_cue_stats_db(c, &mid)).await.unwrap_or((0, 0.0));
        if next >= total && stored > 0 {
            if is_retry {
                let done = placeholder_state("done", track_label, total, stored, stored_until, None);
                set_state(st, s, Some(done));
                acquire::status(st, status_for_stored(&s.media_id, stored));
            } else {
                set_state(st, s, None);
            }
            return Ok(());
        }
        let token = replace_cancel_token(s);
        if is_retry {
            let loading = placeholder_state("loading", track_label.clone(), total, stored, stored_until, None);
            set_state(st, s, Some(loading));
            acquire::status(
                st,
                SubsStatus::new(&s.media_id, "downloading")
                    .msg(if stored > 0 { "докачиваю встроенные субтитры" } else { "встроенные субтитры" }),
            );
        }
        (track, track_label, next, total, stored, stored_until, token)
    };

    // Release install lock while reading the MKV index so switching subtitles is never blocked.
    let idx_res = tokio::select! {
        biased;
        _ = token.cancelled() => return Ok(()),
        r = index(st, s, Some(track)) => r,
    };

    let _guard = acquire::lock_install(&s.id).await;
    if token.is_cancelled() || s.cancel.is_cancelled() {
        return Ok(());
    }
    let mid = s.media_id.clone();
    let current = st.db(move |c| store::embedded_load_info(c, &mid)).await.ok().flatten();
    let Some((cur_track, cur_label, cur_next, cur_total)) = current else {
        return Ok(());
    };
    if cur_track != track {
        return Ok(());
    }
    let mid = s.media_id.clone();
    let (stored, stored_until) = st.db(move |c| stored_cue_stats_db(c, &mid)).await.unwrap_or((stored, stored_until));

    let idx = match idx_res {
        Ok(i) => i,
        Err(e) => {
            let mut failed = placeholder_state("failed", cur_label, cur_total.max(total), stored, stored_until, None);
            fail(st, s, &mut failed, e).await;
            return Ok(());
        }
    };
    let from = cur_next.max(next) as usize;
    if from >= idx.cues.len() {
        if stored > 0 {
            if is_retry {
                let mut done = state_of(&idx, idx.cues.len(), stored_until, stored, stored_until);
                done.phase = "done";
                set_state(st, s, Some(done));
                acquire::status(st, status_for_stored(&s.media_id, stored));
            } else {
                set_state(st, s, None);
            }
        } else {
            let mut empty = state_of(&idx, from, 0.0, 0, 0.0);
            fail(st, s, &mut empty, "в блоках дорожки нет читаемого текста".into()).await;
        }
        return Ok(());
    }
    // Retries and partial resumes load in the background without popping a blocking modal,
    // and keep concurrency gentle (`width = 4`) so TorrServer's cache is not thrashed.
    let head = if is_retry || stored > 0 {
        stored_until
    } else {
        head_until(st, s, &idx).await
    };
    let state = state_of(&idx, from, head, stored, stored_until);
    let _ = track_label;
    set_state(st, s, Some(state.clone()));
    acquire::status(
        st,
        SubsStatus::new(&s.media_id, "downloading")
            .msg(if stored > 0 { "докачиваю встроенные субтитры" } else { "встроенные субтитры" }),
    );
    spawn_load_with_token(st, s, idx, from, head, state, token);
    Ok(())
}

/// Continues a load the user already agreed to when the film was opened last time.
pub async fn resume(st: &Arc<AppState>, s: &Arc<Session>) {
    let _ = resume_inner(st, s, false).await;
}

/// Resumes a failed embedded subtitle load from its saved `next_cue` without discarding stored cues.
pub async fn retry(st: &Arc<AppState>, s: &Arc<Session>) -> Result<(), String> {
    resume_inner(st, s, true).await
}

fn spawn_load(st: &Arc<AppState>, s: &Arc<Session>, idx: Arc<Index>, from: usize, head: f64, state: EmbeddedState) {
    // The token is taken before the task starts, so a subtitle source that takes over between the
    // spawn and the task's first poll can still stop this load.
    let token = replace_cancel_token(s);
    spawn_load_with_token(st, s, idx, from, head, state, token);
}

fn spawn_load_with_token(
    st: &Arc<AppState>,
    s: &Arc<Session>,
    idx: Arc<Index>,
    from: usize,
    head: f64,
    state: EmbeddedState,
    token: CancellationToken,
) {
    let (st, s) = (st.clone(), s.clone());
    tauri::async_runtime::spawn(async move { load(st, s, idx, from, head, state, token).await });
}

/// End time of a cue: its own duration added to the start, else the block's, else up to the next
/// strictly later cue but no more than five seconds. A zero duration counts as none.
fn cue_end(start: f64, duration: Option<f64>, next: Option<f64>) -> f64 {
    let next = next.filter(|n| *n > start);
    duration
        .filter(|d| *d > 0.0)
        .map(|d| start + d)
        .unwrap_or_else(|| next.map(|n| n.min(start + 5.0)).unwrap_or(start + 5.0))
}

fn next_strictly_later(cues: &[mkv::CueRef], i: usize) -> Option<f64> {
    let start = cues[i].time;
    cues[i + 1..].iter().map(|n| n.time).find(|t| *t > start)
}

/// One fetched line: the text and the block's own duration when it carries one.
#[derive(Debug, Clone, PartialEq)]
struct Fetched {
    text: String,
    dur: Option<f64>,
}

#[derive(Debug, Clone)]
struct FetchErr {
    msg: String,
    /// Actual byte span learned from the element header before failing, if any, so retry piece
    /// warm-up covers every piece of a cluster larger than `EST_CLUSTER_BYTES`.
    warm_span: Option<u64>,
}

struct ParsedCluster {
    span: u64,
    blocks: Vec<mkv::ClusterBlock>,
}

type ClusterCell = Arc<tokio::sync::OnceCell<Arc<ParsedCluster>>>;

/// Bounded per-load LRU cache of parsed Cluster blocks keyed by Cluster offset. Using `OnceCell`
/// per cluster coalesces concurrent buffered fetches of cues in the same cluster into one HTTP read
/// without caching transient errors.
struct ClusterCache {
    cap: usize,
    inner: std::sync::Mutex<ClusterCacheInner>,
}

struct ClusterCacheInner {
    entries: HashMap<u64, ClusterCell>,
    order: VecDeque<u64>,
}

impl ClusterCache {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            inner: std::sync::Mutex::new(ClusterCacheInner {
                entries: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    fn cell(&self, cluster: u64) -> ClusterCell {
        let mut g = self.inner.lock().unwrap();
        if let Some(cell) = g.entries.get(&cluster).cloned() {
            if let Some(pos) = g.order.iter().position(|k| *k == cluster) {
                g.order.remove(pos);
                g.order.push_back(cluster);
            }
            return cell;
        }
        let cell = Arc::new(tokio::sync::OnceCell::new());
        g.entries.insert(cluster, cell.clone());
        g.order.push_back(cluster);
        while g.order.len() > self.cap {
            if let Some(old) = g.order.pop_front() {
                g.entries.remove(&old);
            }
        }
        cell
    }

    fn invalidate(&self, cluster: u64) {
        let mut g = self.inner.lock().unwrap();
        g.entries.remove(&cluster);
        if let Some(pos) = g.order.iter().position(|k| *k == cluster) {
            g.order.remove(pos);
        }
    }

    async fn get_or_load<F, Fut>(&self, cluster: u64, loader: F) -> Result<Arc<ParsedCluster>, FetchErr>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<ParsedCluster, FetchErr>>,
    {
        let cell = self.cell(cluster);
        cell.get_or_try_init(|| async move { loader().await.map(Arc::new) })
            .await
            .cloned()
    }
}

/// Returns all blocks in `blocks` whose timestamp matches `cue_time` within half a tick.
/// Simultaneous blocks at the same timestamp are all returned in cluster order; `parse_cues`
/// deduplicates `(cluster, None, time_ticks)` to one `CueRef`, so lines are neither dropped nor duplicated.
fn match_cluster_blocks(blocks: &[mkv::ClusterBlock], cue_time: f64, scale: f64) -> Vec<Fetched> {
    let eps = (scale * 0.5).max(1e-9);
    blocks
        .iter()
        .filter(|b| (b.time - cue_time).abs() <= eps)
        .map(|b| Fetched { text: b.text.clone(), dur: b.duration })
        .collect()
}

/// Fast path when `CueRelativePosition` is present: one 4 KiB window read, and one exact re-read
/// when the block is longer than the window.
async fn fetch_by_rel(
    http: &reqwest::Client,
    src: &str,
    idx: &Index,
    cluster: u64,
    rel: u64,
) -> Result<Fetched, FetchErr> {
    let track = idx.track.number;
    let is_ts = idx.file.piece > PIECE_PLAIN || torrserver::target(src).is_some();
    let err = |msg: String, warm_span: Option<u64>| FetchErr { msg, warm_span };
    let base = cluster
        .checked_add(rel)
        .ok_or_else(|| err("смещение блока субтитров переполнено".into(), None))?;
    let win_at = base
        .checked_add(5)
        .ok_or_else(|| err("смещение окна субтитров переполнено".into(), None))?;
    let win = read_range(http, src, win_at, WINDOW).await.map_err(|m| err(m, None))?;
    if let Some((_, dur, text)) = mkv::block_in_window(&win, track) {
        return Ok(Fetched { text, dur: dur.map(|d| d as f64 * idx.file.scale) });
    }
    // Either the text did not fit the window, or the position holds something else entirely.
    let Some((l, total)) = mkv::block_span(&win, track) else {
        let msg = if is_zero_range(&win) {
            zero_range_error(is_ts)
        } else {
            "блок субтитров не найден".into()
        };
        return Err(err(msg, None));
    };
    let span = Some((4u64.saturating_add(l as u64)).saturating_add(total));
    let exact_at = cluster
        .checked_add(4)
        .and_then(|v| v.checked_add(l as u64))
        .and_then(|v| v.checked_add(rel))
        .ok_or_else(|| err("смещение блока субтитров переполнено".into(), span))?;
    let exact = read_range(http, src, exact_at, total).await.map_err(|m| err(m, span))?;
    let Some((_, dur, text)) = mkv::block_in_window(&exact, track) else {
        let msg = if is_zero_range(&exact) {
            zero_range_error(is_ts)
        } else {
            "блок субтитров не прочитан".into()
        };
        return Err(err(msg, span));
    };
    Ok(Fetched { text, dur: dur.map(|d| d as f64 * idx.file.scale) })
}

/// Reads the 16-byte Cluster header and body at `cluster`, then extracts all track blocks.
async fn read_cluster_blocks(
    http: &reqwest::Client,
    src: &str,
    idx: &Index,
    cluster: u64,
) -> Result<ParsedCluster, FetchErr> {
    let is_ts = idx.file.piece > PIECE_PLAIN || torrserver::target(src).is_some();
    let hdr = read_range(http, src, cluster, 16)
        .await
        .map_err(|msg| FetchErr { msg, warm_span: None })?;
    if is_zero_range(&hdr) {
        return Err(FetchErr { msg: zero_range_error(is_ts), warm_span: None });
    }
    let (hn, size) = cluster_header(&hdr).map_err(|msg| FetchErr { msg, warm_span: None })?;
    let span = (hn as u64).saturating_add(size);
    let body = if let Some(slice) = usize::try_from(size)
        .ok()
        .and_then(|sz| hn.checked_add(sz))
        .and_then(|end| hdr.get(hn..end))
    {
        slice.to_vec()
    } else {
        let body_at = cluster
            .checked_add(hn as u64)
            .ok_or_else(|| FetchErr { msg: "смещение кластера Matroska переполнено".into(), warm_span: Some(span) })?;
        let bytes = read_range(http, src, body_at, size)
            .await
            .map_err(|msg| FetchErr { msg, warm_span: Some(span) })?;
        if (bytes.len() as u64) < size {
            return Err(FetchErr { msg: "неполный кластер Matroska".into(), warm_span: Some(span) });
        }
        bytes
    };
    let blocks = mkv::parse_cluster_blocks_checked(&body, idx.track.number, idx.file.scale).map_err(|err| {
        let msg = match err {
            mkv::ClusterError::ZeroHole => zero_range_error(is_ts),
            mkv::ClusterError::Corrupt => "повреждённый или неполный кластер Matroska".into(),
        };
        FetchErr { msg, warm_span: Some(span) }
    })?;
    Ok(ParsedCluster { span, blocks })
}

/// Matroska v2 path when `CueRelativePosition` is absent: fetch and cache the Cluster, then match by time.
async fn fetch_by_cluster(
    http: &reqwest::Client,
    src: &str,
    idx: &Index,
    cache: &ClusterCache,
    cue: &mkv::CueRef,
) -> Result<Vec<Fetched>, FetchErr> {
    let parsed = cache
        .get_or_load(cue.cluster, || read_cluster_blocks(http, src, idx, cue.cluster))
        .await?;
    let matched = match_cluster_blocks(&parsed.blocks, cue.time, idx.file.scale);
    if matched.is_empty() {
        cache.invalidate(cue.cluster);
        return Err(FetchErr { msg: "блок субтитров не найден".into(), warm_span: Some(parsed.span) });
    }
    Ok(matched)
}

async fn fetch_once(
    http: &reqwest::Client,
    src: &str,
    idx: &Index,
    cache: &ClusterCache,
    cue: &mkv::CueRef,
) -> Result<Vec<Fetched>, FetchErr> {
    match cue.rel {
        Some(rel) => Ok(vec![fetch_by_rel(http, src, idx, cue.cluster, rel).await?]),
        None => fetch_by_cluster(http, src, idx, cache, cue).await,
    }
}

fn warm_window(cue: &mkv::CueRef, learned_span: Option<u64>) -> (u64, u64) {
    match cue.rel {
        Some(rel) => (cue.cluster.saturating_add(rel), learned_span.unwrap_or(WINDOW + 12)),
        None => (cue.cluster, learned_span.unwrap_or(EST_CLUSTER_BYTES)),
    }
}

async fn fetch_with_backoff(
    http: &reqwest::Client,
    src: &str,
    idx: &Index,
    cache: &ClusterCache,
    cue: &mkv::CueRef,
    backoff_unit: Duration,
) -> Result<Vec<Fetched>, String> {
    let mut last = String::new();
    for attempt in 0..3u64 {
        match fetch_once(http, src, idx, cache, cue).await {
            Ok(f) => return Ok(f),
            Err(e) => {
                last = e.msg;
                if attempt + 1 < 3 {
                    if idx.file.piece > PIECE_PLAIN {
                        let (from, span) = warm_window(cue, e.warm_span);
                        warm_pieces(http, src, from, span, idx.file.piece, idx.file.file_size).await;
                    }
                    let wait = backoff_unit.saturating_mul((attempt + 1) as u32);
                    if !wait.is_zero() {
                        tokio::time::sleep(wait).await;
                    }
                }
            }
        }
    }
    Err(last)
}

async fn fetch(
    http: &reqwest::Client,
    src: &str,
    idx: &Index,
    cache: &ClusterCache,
    cue: &mkv::CueRef,
) -> Result<Vec<Fetched>, String> {
    fetch_with_backoff(http, src, idx, cache, cue, Duration::from_secs(1)).await
}

fn push_fetched(buf: &mut Vec<RawCue>, cues: &[mkv::CueRef], i: usize, got: Vec<Fetched>) {
    let cue = &cues[i];
    let next_t = next_strictly_later(cues, i);
    let single = got.len() == 1;
    for item in got {
        let dur = if single { cue.duration.or(item.dur) } else { item.dur.or(cue.duration) };
        let end = cue_end(cue.time, dur, next_t);
        buf.push(RawCue { start: cue.time, end, text: item.text });
    }
}

/// Loads the track in time order: the head of the film first with a wider parallelism, the rest
/// slower so the video stream keeps its bandwidth. Every batch of `annotate::BATCH` cues is stored.
async fn load(st: Arc<AppState>, s: Arc<Session>, idx: Arc<Index>, from: usize, head: f64, mut state: EmbeddedState, token: CancellationToken) {
    let split = (from..idx.cues.len()).find(|i| idx.cues[*i].time >= head).unwrap_or(idx.cues.len());
    let cache = Arc::new(ClusterCache::new(CLUSTER_CACHE_CAP));
    let (mut buf, mut first) = (Vec::new(), true);
    let mut next_cue = from as u32;
    for (range, width) in [((from, split), 8usize), ((split, idx.cues.len()), 4usize)] {
        if range.0 >= range.1 {
            continue;
        }
        let (st2, s2, idx2, cache2) = (st.clone(), s.clone(), idx.clone(), cache.clone());
        let mut lines = stream::iter(range.0..range.1)
            .map(move |i| {
                let (st, s, idx, cache) = (st2.clone(), s2.clone(), idx2.clone(), cache2.clone());
                async move { (i, fetch(&st.http, &s.src, &idx, &cache, &idx.cues[i]).await) }
            })
            .buffered(width);
        loop {
            let next = tokio::select! {
                // Cancellation first: a ready line must not win over a stop.
                biased;
                _ = token.cancelled() => return,
                n = lines.next() => n,
            };
            let Some((i, got)) = next else { break };
            let got = match got {
                Ok(f) => f,
                Err(e) => {
                    fail(&st, &s, &mut state, e).await;
                    return;
                }
            };
            push_fetched(&mut buf, &idx.cues, i, got);
            next_cue = (i + 1) as u32;
            // A full batch, the end of the head (the film may start), or the end of the track.
            if buf.len() >= annotate::BATCH as usize || i + 1 == range.1 || i + 1 == idx.cues.len() {
                let flushed_until = idx.cues.get(i + 1).map(|c| c.time).unwrap_or(head);
                match flush(&st, &s, &idx, &token, &mut buf, next_cue, flushed_until, &mut state, &mut first).await {
                    Ok(true) => {}
                    Ok(false) => return,
                    Err(e) => {
                        fail(&st, &s, &mut state, e).await;
                        return;
                    }
                }
            }
        }
    }
    if !buf.is_empty() {
        let flushed_until = idx.cues.get(next_cue as usize).map(|c| c.time).unwrap_or(head);
        match flush(&st, &s, &idx, &token, &mut buf, next_cue, flushed_until, &mut state, &mut first).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => {
                fail(&st, &s, &mut state, e).await;
                return;
            }
        }
    }
    if token.is_cancelled() {
        return;
    }
    // A whole track with nothing stored means the blocks were not text we could read: saying
    // "done" would leave the film without subtitles and without an explanation.
    let mid = s.media_id.clone();
    let (stored, _) = st.db(move |c| stored_cue_stats_db(c, &mid)).await.unwrap_or((0, 0.0));
    if stored == 0 {
        fail(&st, &s, &mut state, "в блоках дорожки нет читаемого текста".into()).await;
        return;
    }
    state.phase = "done";
    state.loaded_cues = stored;
    state.loaded_until = s.probe.get().map(|p| p.duration).filter(|d| *d > 0.0).unwrap_or(state.head_until);
    set_state(&st, &s, Some(state.clone()));
    // The last batch may have been stored earlier: tell the analysis that nothing more is coming.
    s.cues_grew.notify_one();
    annotate::emit_status(&st, &s.media_id).await;
}

fn stored_cue_stats_db(conn: &rusqlite::Connection, media_id: &str) -> rusqlite::Result<(u32, f64)> {
    let (stored, until): (i64, f64) = conn.query_row(
        "SELECT count(*), coalesce(max(end), 0.0) FROM cue WHERE media_id=?1",
        [media_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let stored = stored.max(0) as u32;
    let until = if stored > 0 && until.is_finite() { until.max(0.0) } else { 0.0 };
    Ok((stored, until))
}

fn flush_db(
    conn: &rusqlite::Connection,
    media_id: &str,
    track: u64,
    cues: &[RawCue],
    next_cue: u32,
) -> rusqlite::Result<(bool, u32, f64)> {
    let owned = store::append_cues(conn, media_id, track, cues, next_cue)?;
    let (stored, until) = stored_cue_stats_db(conn, media_id)?;
    Ok((owned, stored, until))
}

fn status_for_stored(media_id: &str, stored: u32) -> SubsStatus {
    if stored > 0 {
        acquire::ready_status(media_id, "embedded", true)
    } else {
        SubsStatus::new(media_id, "none")
    }
}

/// Stores the accumulated cues; every batch makes the analysis read the longer script. `false`
/// means the cue table is no longer this load's (another source or track took over).
async fn flush(
    st: &Arc<AppState>,
    s: &Arc<Session>,
    idx: &Index,
    token: &CancellationToken,
    buf: &mut Vec<RawCue>,
    next_cue: u32,
    flushed_until: f64,
    state: &mut EmbeddedState,
    first: &mut bool,
) -> Result<bool, String> {
    if token.is_cancelled() {
        return Ok(false);
    }
    let cues = store::normalize(std::mem::take(buf));
    let mid = s.media_id.clone();
    let track = idx.track.number;
    let (owned, stored_cues, stored_until) = st
        .db(move |c| flush_db(c, &mid, track, &cues, next_cue))
        .await?;
    if !owned {
        return Ok(false);
    }
    state.loaded_cues = stored_cues;
    state.loaded_until = if stored_cues > 0 { flushed_until.max(stored_until) } else { 0.0 };
    // The prompt prefix carries the whole script, so it must be rebuilt from the longer cue list.
    *s.prefix.lock().unwrap() = None;
    s.cues_grew.notify_one();
    let _ = st.app.emit("subs:updated", serde_json::json!({ "mediaId": s.media_id }));
    set_state(st, s, Some(state.clone()));
    if *first && stored_cues > 0 {
        *first = false;
        acquire::status(st, status_for_stored(&s.media_id, stored_cues));
        annotate::restart(st, s);
    }
    Ok(true)
}

async fn fail(st: &Arc<AppState>, s: &Arc<Session>, state: &mut EmbeddedState, e: String) {
    let mid = s.media_id.clone();
    let (stored, stored_until) = st.db(move |c| stored_cue_stats_db(c, &mid)).await.unwrap_or((0, 0.0));
    state.loaded_cues = stored;
    state.loaded_until = stored_until;
    state.phase = "failed";
    state.message = Some(e.clone());
    set_state(st, s, Some(state.clone()));
    acquire::warn(st, s, format!("загрузка встроенных субтитров: {e}"));
    acquire::status(st, status_for_stored(&s.media_id, stored));
    // Nothing more will arrive: let the scheduler re-read the counters instead of waiting forever.
    s.cues_grew.notify_one();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cue(time: f64, cluster: u64, rel: u64) -> mkv::CueRef {
        mkv::CueRef { time, duration: None, cluster, rel: Some(rel) }
    }

    fn cue_v2(time: f64, cluster: u64) -> mkv::CueRef {
        mkv::CueRef { time, duration: None, cluster, rel: None }
    }

    #[test]
    fn estimate_counts_distinct_pieces() {
        let cues = vec![cue(1.0, 0, 0), cue(2.0, 100, 0), cue(3.0, 4096 * 2 + 10, 0), cue(4.0, 4096 * 3, 0)];
        // Pieces 0, 0, 2 and 3 for the whole track; 0 and 2 for the first three cues.
        assert_eq!(estimate(&cues, 0, 3.5, 4096), (4096 * 3, 4096 * 2));
        assert_eq!(estimate(&cues, 2, 10.0, 4096), (4096 * 2, 4096 * 2));
        assert_eq!(estimate(&[], 0, 10.0, 4096), (0, 0));
    }

    #[test]
    fn estimate_v2_counts_piece_spans_and_plain_http_clusters() {
        let mib = 1u64 << 20;
        let piece_4m = 4 * mib;
        // Cluster at 0 stays inside piece 0; cluster at 2 MiB stays inside piece 0 ([2M, 4M-1]);
        // cluster at 3 MiB straddles pieces 0 and 1; duplicate cluster at 3 MiB does not double-count;
        // cluster at 12 MiB sits in piece 3.
        let cues = vec![
            cue_v2(1.0, 0),
            cue_v2(2.0, 2 * mib),
            cue_v2(3.0, 3 * mib),
            cue_v2(4.0, 3 * mib),
            cue_v2(10.0, 12 * mib),
        ];
        assert_eq!(estimate(&cues, 0, 5.0, piece_4m), (3 * piece_4m, 2 * piece_4m));
        assert_eq!(estimate(&cues, 4, 20.0, piece_4m), (piece_4m, piece_4m));

        // With 1 MiB pieces, a 2 MiB cluster at 0 touches exactly pieces 0 and 1 (2 MiB, not 3 MiB).
        assert_eq!(estimate(&[cue_v2(1.0, 0)], 0, 5.0, mib), (2 * mib, 2 * mib));

        // Plain HTTP counts EST_CLUSTER_BYTES once per distinct rel: None cluster.
        assert_eq!(
            estimate(&cues, 0, 5.0, PIECE_PLAIN),
            (4 * EST_CLUSTER_BYTES, 3 * EST_CLUSTER_BYTES)
        );
        assert_eq!(estimate(&cues, 2, 5.0, PIECE_PLAIN), (2 * EST_CLUSTER_BYTES, EST_CLUSTER_BYTES));

        // Near u64::MAX must not overflow or panic.
        let _ = estimate(&[cue_v2(1.0, u64::MAX - 10)], 0, 5.0, piece_4m);
        let _ = estimate(&[cue(1.0, u64::MAX - 10, 100)], 0, 5.0, piece_4m);
    }

    #[test]
    fn cluster_header_validates_id_known_and_bounds() {
        // Real Breaking Bad S01E01 first cluster header: ID 0x1F43B675, 3-byte size = 1_501_666.
        let real = [0x1F, 0x43, 0xB6, 0x75, 0x36, 0xE9, 0xE2, 0xE7, 0x83, 0x01, 0x0C, 0xFC];
        assert_eq!(cluster_header(&real), Ok((7, 1_501_666)));

        // Exact MAX_CLUSTER (32 MiB = 0x0200_0000) encoded as 4-byte EBML size: 0x12 0x00 0x00 0x00.
        let at_max = [0x1F, 0x43, 0xB6, 0x75, 0x12, 0x00, 0x00, 0x00];
        assert_eq!(cluster_header(&at_max), Ok((8, MAX_CLUSTER)));

        // MAX_CLUSTER + 1 -> rejected.
        let over_max = [0x1F, 0x43, 0xB6, 0x75, 0x12, 0x00, 0x00, 0x01];
        assert!(cluster_header(&over_max).is_err());

        // Zero size (0x80) -> rejected.
        let zero = [0x1F, 0x43, 0xB6, 0x75, 0x80];
        assert!(cluster_header(&zero).is_err());

        // Unknown sizes (1-byte 0xFF, 3-byte 0x3FFFFF, 8-byte 0x01FFFFFFFFFFFFFF) -> rejected even
        // when numeric value is <= MAX_CLUSTER.
        assert!(cluster_header(&[0x1F, 0x43, 0xB6, 0x75, 0xFF]).is_err());
        assert!(cluster_header(&[0x1F, 0x43, 0xB6, 0x75, 0x3F, 0xFF, 0xFF]).is_err());
        assert!(cluster_header(&[0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]).is_err());

        // Wrong element ID (INFO 0x1549A966) -> rejected.
        assert!(cluster_header(&[0x15, 0x49, 0xA9, 0x66, 0x90]).is_err());

        // Malformed / truncated / all-zero headers -> rejected.
        assert!(cluster_header(&[]).is_err());
        assert!(cluster_header(&[0u8; 16]).is_err());
        assert!(cluster_header(&[0x1F, 0x43, 0xB6, 0x75, 0x01, 0x00]).is_err());
    }

    #[test]
    fn match_cluster_blocks_handles_multi_cue_and_simultaneous_cues_without_drops_or_dups() {
        let scale = 0.001;
        let blocks = vec![
            mkv::ClusterBlock { time: 1234.0 * scale, duration: Some(1.0), text: "First".into() },
            mkv::ClusterBlock { time: 1235.0 * scale, duration: Some(1.0), text: "Adjacent tick".into() },
            mkv::ClusterBlock { time: 10.0, duration: Some(1.5), text: "Top sign".into() },
            mkv::ClusterBlock { time: 10.0, duration: Some(2.5), text: "Bottom speech".into() },
            mkv::ClusterBlock { time: 14.5, duration: None, text: "After".into() },
        ];

        // Exact-tick match tolerates float representation error without grabbing adjacent ticks.
        assert_eq!(
            match_cluster_blocks(&blocks, 1.234, scale),
            vec![Fetched { text: "First".into(), dur: Some(1.0) }]
        );
        assert_eq!(
            match_cluster_blocks(&blocks, 1.235, scale),
            vec![Fetched { text: "Adjacent tick".into(), dur: Some(1.0) }]
        );

        // Simultaneous blocks at 10.0 are both returned with their own durations.
        let sim = match_cluster_blocks(&blocks, 10.0, scale);
        assert_eq!(
            sim,
            vec![
                Fetched { text: "Top sign".into(), dur: Some(1.5) },
                Fetched { text: "Bottom speech".into(), dur: Some(2.5) },
            ]
        );
        assert!(match_cluster_blocks(&blocks, 99.0, scale).is_empty());

        // Pushing multi-cue and simultaneous results builds exact RawCues without drops/dups.
        let cues = vec![cue_v2(1.234, 100), cue_v2(10.0, 100), cue_v2(14.5, 100)];
        let mut out = Vec::new();
        for (i, c) in cues.iter().enumerate() {
            let got = match_cluster_blocks(&blocks, c.time, scale);
            push_fetched(&mut out, &cues, i, got);
        }
        assert_eq!(out.len(), 4);
        assert_eq!((out[0].text.as_str(), out[0].start, out[0].end), ("First", 1.234, 2.234));
        assert_eq!((out[1].text.as_str(), out[1].start, out[1].end), ("Top sign", 10.0, 11.5));
        assert_eq!((out[2].text.as_str(), out[2].start, out[2].end), ("Bottom speech", 10.0, 12.5));
        assert_eq!((out[3].text.as_str(), out[3].start, out[3].end), ("After", 14.5, 19.5));
    }

    fn parsed(span: u64, blocks: Vec<mkv::ClusterBlock>) -> ParsedCluster {
        ParsedCluster { span, blocks }
    }

    fn ferr(msg: &str) -> FetchErr {
        FetchErr { msg: msg.into(), warm_span: None }
    }

    #[test]
    fn parse_content_range_total_parses_valid_and_rejects_malformed() {
        assert_eq!(parse_content_range_total("bytes 0-65535/9322098604"), Some(9_322_098_604));
        assert_eq!(parse_content_range_total("Bytes 0-0/1"), Some(1));
        assert_eq!(parse_content_range_total("  bytes   10-20/100  "), Some(100));
        assert_eq!(parse_content_range_total("bytes 0-63/*"), None);
        assert_eq!(parse_content_range_total("bytes */100"), None);
        assert_eq!(parse_content_range_total("items 0-10/100"), None);
        assert_eq!(parse_content_range_total("bytes 10-5/100"), None);
        assert_eq!(parse_content_range_total("bytes 0-100/100"), None);
        assert_eq!(parse_content_range_total("bytes 0-0/0"), None);
        assert_eq!(parse_content_range_total(""), None);
        assert_eq!(parse_content_range_total("bytes nope"), None);
    }

    #[test]
    fn piece_tail_ranges_handles_single_multi_eof_plain_and_bounds() {
        let piece_4m = 4u64 << 20;
        let total = 9_322_098_604u64;

        // Plain HTTP or invalid inputs produce no warm-up ranges.
        assert!(piece_tail_ranges(0, 4096, PIECE_PLAIN, Some(total)).is_empty());
        assert!(piece_tail_ranges(0, 4096, 1024, Some(total)).is_empty());
        assert!(piece_tail_ranges(0, 0, piece_4m, Some(total)).is_empty());
        assert!(piece_tail_ranges(0, 16, piece_4m, Some(0)).is_empty());
        assert!(piece_tail_ranges(total, 16, piece_4m, Some(total)).is_empty());

        // Single piece (Breaking Bad piece 53: [222_298_112 ..= 226_492_415]).
        assert_eq!(
            piece_tail_ranges(222_355_353, 16, piece_4m, Some(total)),
            vec![(226_492_400, 16)]
        );

        // Multi-piece straddle (Breaking Bad piece 58 -> 59).
        assert_eq!(
            piece_tail_ranges(247_320_036, EST_CLUSTER_BYTES, piece_4m, Some(total)),
            vec![(247_463_920, 16), (251_658_224, 16)]
        );

        // EOF clamping: last piece shorter than 16 bytes (6 bytes into piece 1).
        let eof_short = piece_4m + 6;
        assert_eq!(
            piece_tail_ranges(piece_4m, EST_CLUSTER_BYTES, piece_4m, Some(eof_short)),
            vec![(piece_4m, 6)]
        );
        // Tiny 5-byte file: clamped to (0, 5).
        assert_eq!(piece_tail_ranges(0, 100, piece_4m, Some(5)), vec![(0, 5)]);
        // Near EOF with huge span does not emit phantom pieces beyond file_size.
        assert_eq!(
            piece_tail_ranges(total - 100, 16 << 20, piece_4m, Some(total)),
            vec![(total - 16, 16)]
        );

        // Without file_size, still produces exact un-clamped piece tails.
        assert_eq!(
            piece_tail_ranges(222_355_353, 16, piece_4m, None),
            vec![(226_492_400, 16)]
        );

        // Capped at MAX_WARM_PIECES even for a huge span.
        let capped = piece_tail_ranges(0, 100 * piece_4m, piece_4m, Some(200 * piece_4m));
        assert_eq!(capped.len(), MAX_WARM_PIECES);

        // Near u64::MAX must not overflow or panic.
        let _ = piece_tail_ranges(u64::MAX - 8, 1024, piece_4m, None);
    }

    #[tokio::test]
    async fn cluster_cache_coalesces_concurrent_loads_retries_errors_bounds_and_invalidates() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache = Arc::new(ClusterCache::new(2));
        let loads = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(tokio::sync::Notify::new());

        // Two concurrent reads for cluster 100 coalesce into one loader call.
        let (c1, c2) = (cache.clone(), cache.clone());
        let (l1, l2) = (loads.clone(), loads.clone());
        let (b1, b2) = (barrier.clone(), barrier.clone());
        let f1 = async move {
            c1.get_or_load(100, || async move {
                l1.fetch_add(1, Ordering::SeqCst);
                b1.notified().await;
                Ok(parsed(64, vec![mkv::ClusterBlock { time: 1.0, duration: None, text: "A".into() }]))
            })
            .await
        };
        let f2 = async move {
            tokio::task::yield_now().await;
            b2.notify_one();
            c2.get_or_load(100, || async move {
                l2.fetch_add(1, Ordering::SeqCst);
                Ok(parsed(64, vec![]))
            })
            .await
        };
        let (r1, r2) = tokio::join!(f1, f2);
        assert_eq!(r1.unwrap().blocks[0].text, "A");
        assert_eq!(r2.unwrap().blocks[0].text, "A");
        assert_eq!(loads.load(Ordering::SeqCst), 1);

        // Transient error (e.g. corrupt zero-gapped cluster body) is NOT cached; retry succeeds.
        let err = cache
            .get_or_load(200, || async {
                loads.fetch_add(1, Ordering::SeqCst);
                Err(ferr("corrupt cluster"))
            })
            .await;
        assert!(err.is_err());
        let ok = cache
            .get_or_load(200, || async {
                loads.fetch_add(1, Ordering::SeqCst);
                Ok(parsed(64, vec![mkv::ClusterBlock { time: 2.0, duration: None, text: "B".into() }]))
            })
            .await
            .unwrap();
        assert_eq!(ok.blocks[0].text, "B");
        assert_eq!(loads.load(Ordering::SeqCst), 3);

        // Touch 100 (LRU refresh so 200 is oldest), then load 300 -> 200 evicted, 100 kept.
        let hit = cache
            .get_or_load(100, || async {
                loads.fetch_add(1, Ordering::SeqCst);
                Err(ferr("must hit cache"))
            })
            .await
            .unwrap();
        assert_eq!(hit.blocks[0].text, "A");
        let c300 = cache
            .get_or_load(300, || async {
                loads.fetch_add(1, Ordering::SeqCst);
                Ok(parsed(64, vec![mkv::ClusterBlock { time: 3.0, duration: None, text: "C".into() }]))
            })
            .await
            .unwrap();
        assert_eq!(c300.blocks[0].text, "C");
        assert_eq!(cache.inner.lock().unwrap().entries.len(), 2);
        assert!(cache.inner.lock().unwrap().entries.contains_key(&100));
        assert!(cache.inner.lock().unwrap().entries.contains_key(&300));
        assert!(!cache.inner.lock().unwrap().entries.contains_key(&200));

        // invalidate() removes the cached entry so the next load re-fetches cleanly.
        cache.invalidate(100);
        cache.invalidate(999); // non-existent key is a safe no-op
        assert!(!cache.inner.lock().unwrap().entries.contains_key(&100));
        let reloaded = cache
            .get_or_load(100, || async {
                loads.fetch_add(1, Ordering::SeqCst);
                Ok(parsed(64, vec![mkv::ClusterBlock { time: 1.0, duration: None, text: "A2".into() }]))
            })
            .await
            .unwrap();
        assert_eq!(reloaded.blocks[0].text, "A2");
        assert_eq!(loads.load(Ordering::SeqCst), 5);
    }

    #[tokio::test]
    async fn fetch_warms_partial_piece_tails_and_recovers_from_zeros_for_v2_and_v4() {
        use axum::{
            extract::State,
            http::{header, HeaderMap, StatusCode},
            response::IntoResponse,
            routing::get,
            Router,
        };
        use std::sync::Mutex;

        // Minimal EBML encoder for building two valid clusters in a synthetic 3-piece file.
        fn ebml_size(n: usize, len: usize) -> Vec<u8> {
            let mut v = vec![0u8; len];
            let mut x = n as u64;
            for k in (0..len).rev() {
                v[k] = (x & 0xFF) as u8;
                x >>= 8;
            }
            v[0] |= 1u8 << (8 - len);
            v
        }
        fn el(id: &[u8], body: &[u8]) -> Vec<u8> {
            let len = (1..=8).find(|l| (body.len() as u64) < (1u64 << (7 * *l as u32)) - 1).unwrap();
            let mut out = id.to_vec();
            out.extend(ebml_size(body.len(), len));
            out.extend_from_slice(body);
            out
        }
        fn be_uint(n: u64) -> Vec<u8> {
            let b = n.to_be_bytes();
            b[b.iter().position(|x| *x != 0).unwrap_or(7)..].to_vec()
        }
        fn blk(track: u64, tc: i16, text: &str) -> Vec<u8> {
            let mut b = vec![0x80 | track as u8];
            b.extend(tc.to_be_bytes());
            b.push(0);
            b.extend_from_slice(text.as_bytes());
            b
        }
        fn make_cluster(cluster_ts: u64, pad: usize, tc: i16, dur: u64, text: &str) -> (Vec<u8>, usize) {
            let mut body = el(&[0xE7], &be_uint(cluster_ts));
            if pad > 0 {
                body.extend(el(&[0xA3], &blk(1, 0, &"V".repeat(pad))));
            }
            let rel = body.len();
            let mut bg = el(&[0xA1], &blk(13, tc, text));
            bg.extend(el(&[0x9B], &be_uint(dur)));
            body.extend(el(&[0xA0], &bg));
            // 4-byte ID + 4-byte explicit size so rel offset calculation is deterministic.
            let mut full = vec![0x1F, 0x43, 0xB6, 0x75];
            full.extend(ebml_size(body.len(), 4));
            full.extend(body);
            (full, rel)
        }

        let piece: usize = 65_536;
        let total = piece * 3;
        let mut data = vec![0u8; total];

        // Cluster 1 starts near the end of piece 0 (complete) and extends into piece 1 (initially partial):
        // its header is readable on attempt 0, while its body has a 0x00 hole mid-cluster!
        let c1_at = piece - 24;
        let (c1_bytes, _) = make_cluster(10_000, 64, 500, 2500, "Recovered mid-cluster");
        data[c1_at..c1_at + c1_bytes.len()].copy_from_slice(&c1_bytes);

        // Cluster 2 sits entirely inside piece 2 (initially partial): header itself is 0x00 on attempt 0.
        let c2_at = piece * 2;
        let (c2_bytes, c2_rel) = make_cluster(20_000, 16, 250, 1500, "Recovered header and v4");
        data[c2_at..c2_at + c2_bytes.len()].copy_from_slice(&c2_bytes);

        #[derive(Clone)]
        struct MockTorrServer {
            data: Arc<Vec<u8>>,
            piece: usize,
            /// Pieces listed here return 0x00 until a request touches the piece's final byte.
            partial: Arc<Mutex<HashSet<usize>>>,
            tail_hits: Arc<Mutex<Vec<(usize, usize)>>>,
        }

        async fn serve(State(st): State<MockTorrServer>, headers: HeaderMap) -> impl IntoResponse {
            let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).unwrap();
            let (s, e) = range.strip_prefix("bytes=").unwrap().split_once('-').unwrap();
            let start: usize = s.parse().unwrap();
            let end: usize = e.parse::<usize>().unwrap().min(st.data.len() - 1);
            let mut partial = st.partial.lock().unwrap();
            let first_p = start / st.piece;
            let last_p = end / st.piece;
            for p in first_p..=last_p {
                let p_end = ((p + 1) * st.piece).min(st.data.len()) - 1;
                if end >= p_end && start <= p_end && partial.remove(&p) {
                    st.tail_hits.lock().unwrap().push((start, end));
                }
            }
            let mut body = st.data[start..=end].to_vec();
            for (idx, b) in body.iter_mut().enumerate() {
                if partial.contains(&((start + idx) / st.piece)) {
                    *b = 0;
                }
            }
            let cr = format!("bytes {start}-{end}/{}", st.data.len());
            (StatusCode::PARTIAL_CONTENT, [(header::CONTENT_RANGE, cr)], body)
        }

        let partial = Arc::new(Mutex::new(HashSet::from([1usize, 2usize])));
        let tail_hits = Arc::new(Mutex::new(Vec::new()));
        let mock = MockTorrServer {
            data: Arc::new(data),
            piece,
            partial: partial.clone(),
            tail_hits: tail_hits.clone(),
        };
        let app = Router::new().route("/video.mkv", get(serve)).with_state(mock);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://{addr}/video.mkv");
        let (_, parsed_total) = read_range_with_total(&http, &url, 0, 16).await.unwrap();
        assert_eq!(parsed_total, Some(total as u64));

        let idx = Index {
            track: mkv::TextTrack { number: 13, name: String::new(), lang: "eng".into(), forced: false },
            cues: vec![],
            file: Arc::new(File {
                seg_data: 0,
                scale: 0.001,
                piece: piece as u64,
                file_size: parsed_total,
                tracks: vec![],
                cues_body: vec![],
            }),
        };
        let cache = ClusterCache::new(CLUSTER_CACHE_CAP);

        // 1. Mid-cluster 0x00 hole (piece 1 partial): must NOT cache corrupt body, warms piece 1 tail, recovers.
        let cue1 = mkv::CueRef { time: 10.5, duration: None, cluster: c1_at as u64, rel: None };
        let got1 = fetch_with_backoff(&http, &url, &idx, &cache, &cue1, Duration::ZERO).await.unwrap();
        assert_eq!(got1, vec![Fetched { text: "Recovered mid-cluster".into(), dur: Some(2.5) }]);

        // 2. Cluster header 0x00 hole (piece 2 partial): warms piece 2 tail, recovers.
        let cue2 = mkv::CueRef { time: 20.25, duration: None, cluster: c2_at as u64, rel: None };
        let got2 = fetch_with_backoff(&http, &url, &idx, &cache, &cue2, Duration::ZERO).await.unwrap();
        assert_eq!(got2, vec![Fetched { text: "Recovered header and v4".into(), dur: Some(1.5) }]);

        // 3. Matroska v4 (rel: Some) on partial piece 2: warms piece 2 tail and recovers via fast window path.
        partial.lock().unwrap().insert(2);
        let cue3 = mkv::CueRef { time: 20.25, duration: None, cluster: c2_at as u64, rel: Some(c2_rel as u64) };
        let got3 = fetch_with_backoff(&http, &url, &idx, &cache, &cue3, Duration::ZERO).await.unwrap();
        assert_eq!(got3, vec![Fetched { text: "Recovered header and v4".into(), dur: Some(1.5) }]);

        assert_eq!(
            *tail_hits.lock().unwrap(),
            vec![
                (piece * 2 - 16, piece * 2 - 1),
                (piece * 3 - 16, piece * 3 - 1),
                (piece * 3 - 16, piece * 3 - 1),
            ]
        );
        srv.abort();
    }

    #[test]
    fn cue_end_adds_the_duration_to_the_start() {
        // A real cue of the test film: start 83.208 s, CueDuration 1250 ticks (1.25 s), next at 84.459 s.
        assert!((cue_end(83.208, Some(1.25), Some(84.459)) - 84.458).abs() < 1e-9);
        // No duration: up to the next cue, but never more than five seconds.
        assert_eq!(cue_end(10.0, None, Some(12.5)), 12.5);
        assert_eq!(cue_end(10.0, None, Some(100.0)), 15.0);
        assert_eq!(cue_end(10.0, None, None), 15.0);
        // A zero duration is no duration at all.
        assert_eq!(cue_end(10.0, Some(0.0), Some(11.0)), 11.0);
        // Simultaneous next cue does not collapse end == start.
        assert_eq!(cue_end(10.0, None, Some(10.0)), 15.0);
        let sim = vec![cue(10.0, 1, 0), cue(10.0, 2, 0), cue(12.5, 3, 0)];
        assert_eq!(next_strictly_later(&sim, 0), Some(12.5));
        assert_eq!(cue_end(sim[0].time, None, next_strictly_later(&sim, 0)), 12.5);
        assert_eq!(cue_end(sim[1].time, None, next_strictly_later(&sim, 1)), 12.5);
    }

    #[tokio::test]
    async fn get_or_cache_ok_retries_after_error_and_caches_success() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cell: tokio::sync::OnceCell<Result<Arc<Index>, String>> = tokio::sync::OnceCell::new();
        let calls = AtomicUsize::new(0);

        let first = get_or_cache_ok(&cell, || {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            async move {
                if n == 0 {
                    Err("transient network error".into())
                } else {
                    unreachable!()
                }
            }
        })
        .await;
        assert!(first.is_err());
        assert!(!cell.initialized());

        let mk_idx = || Index {
            track: mkv::TextTrack { number: 3, name: "EN".into(), lang: "eng".into(), forced: false },
            cues: vec![cue(1.0, 0, 0)],
            file: Arc::new(File {
                seg_data: 0,
                scale: 0.001,
                piece: 4096,
                file_size: None,
                tracks: vec![],
                cues_body: vec![],
            }),
        };

        let second = get_or_cache_ok(&cell, || {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(mk_idx()) }
        })
        .await
        .unwrap();
        assert_eq!(second.track.number, 3);
        assert!(cell.initialized());

        // Subsequent call must reuse cached Index without running the loader again.
        let third = get_or_cache_ok(&cell, || {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Err("should not be called".into()) }
        })
        .await
        .unwrap();
        assert_eq!(third.track.number, 3);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn flush_db_and_status_derive_counts_from_actual_db_rows() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::init(&c).unwrap();
        c.execute("INSERT INTO media(id,kind,source_url,title,updated_at) VALUES('m1','file','u','t',0)", []).unwrap();
        store::begin_embedded(&c, "m1", 3, "ENG", 10).unwrap();

        // Batch 1 normalized to 0 valid cues: next_cue advances for resume, stored remains 0 -> status is "none", never "ready".
        let (owned, stored, until) = flush_db(&c, "m1", 3, &[], 5).unwrap();
        assert!(owned);
        assert_eq!(stored, 0);
        assert_eq!(until, 0.0);
        assert_eq!(status_for_stored("m1", stored).state, "none");

        // Batch 2 stores 1 readable cue -> stored = 1, until = 2.0 -> status becomes "ready".
        let cues = store::normalize(vec![RawCue { start: 1.0, end: 2.0, text: "Hello".into() }]);
        let (owned, stored, until) = flush_db(&c, "m1", 3, &cues, 10).unwrap();
        assert!(owned);
        assert_eq!(stored, 1);
        assert_eq!(until, 2.0);
        assert_eq!(status_for_stored("m1", stored).state, "ready");
        assert_eq!(stored_cue_stats_db(&c, "m1").unwrap(), (1, 2.0));
        assert_eq!(store::embedded_load_info(&c, "m1").unwrap(), Some((3, "ENG".into(), 10, 10)));
    }

    #[tokio::test]
    async fn fetch_reports_zero_filled_range_distinct_from_corrupt_mkv() {
        use axum::{
            extract::State,
            http::{header, HeaderMap, StatusCode},
            response::IntoResponse,
            routing::get,
            Router,
        };

        async fn serve_bytes(State(data): State<Arc<Vec<u8>>>, headers: HeaderMap) -> impl IntoResponse {
            let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).unwrap();
            let (s, e) = range.strip_prefix("bytes=").unwrap().split_once('-').unwrap();
            let start: usize = s.parse().unwrap();
            let end: usize = e.parse::<usize>().unwrap().min(data.len() - 1);
            let cr = format!("bytes {start}-{end}/{}", data.len());
            (StatusCode::PARTIAL_CONTENT, [(header::CONTENT_RANGE, cr)], data[start..=end].to_vec())
        }

        let piece: u64 = 65_536;
        let zeros = Arc::new(vec![0u8; piece as usize]);
        let garbage = Arc::new(vec![0x55u8; piece as usize]);
        let app = Router::new()
            .route("/zeros.mkv", get(serve_bytes).with_state(zeros))
            .route("/garbage.mkv", get(serve_bytes).with_state(garbage));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let make_idx = |piece_len: u64| Index {
            track: mkv::TextTrack { number: 4, name: String::new(), lang: "eng".into(), forced: false },
            cues: vec![],
            file: Arc::new(File {
                seg_data: 0,
                scale: 0.001,
                piece: piece_len,
                file_size: Some(piece),
                tracks: vec![],
                cues_body: vec![],
            }),
        };
        let cache = ClusterCache::new(CLUSTER_CACHE_CAP);
        let cue_v4 = mkv::CueRef { time: 1561.0, duration: None, cluster: 0, rel: Some(0) };
        let cue_v2 = mkv::CueRef { time: 1561.0, duration: None, cluster: 0, rel: None };

        // TorrServer-style (piece > PIECE_PLAIN) all-zero Range response gives actionable cache hint for both v4 and v2.
        let ts_idx = make_idx(piece);
        let err_v4 = fetch_with_backoff(&http, &format!("http://{addr}/zeros.mkv"), &ts_idx, &cache, &cue_v4, Duration::ZERO)
            .await
            .unwrap_err();
        assert!(err_v4.contains("TorrServer") && err_v4.contains("нули") && err_v4.contains("кеш"), "got: {err_v4}");

        let err_v2 = fetch_with_backoff(&http, &format!("http://{addr}/zeros.mkv"), &ts_idx, &cache, &cue_v2, Duration::ZERO)
            .await
            .unwrap_err();
        assert!(err_v2.contains("TorrServer") && err_v2.contains("нули"), "got: {err_v2}");

        // Plain HTTP all-zero response gives generic empty-data message (no TorrServer mention).
        let plain_idx = make_idx(PIECE_PLAIN);
        let err_plain = fetch_with_backoff(&http, &format!("http://{addr}/zeros.mkv"), &plain_idx, &cache, &cue_v4, Duration::ZERO)
            .await
            .unwrap_err();
        assert!(err_plain.contains("пустые данные") && !err_plain.contains("TorrServer"), "got: {err_plain}");

        // Non-zero mismatched bytes keep the normal block/cluster error.
        let err_bad = fetch_with_backoff(&http, &format!("http://{addr}/garbage.mkv"), &ts_idx, &cache, &cue_v4, Duration::ZERO)
            .await
            .unwrap_err();
        assert_eq!(err_bad, "блок субтитров не найден");

        srv.abort();
    }

    /// Manual read-only smoke test against a live HTTP MKV stream:
    /// `SMARTSUBS_MKV_SMOKE_URL="http://localhost:8090/stream/..." cargo test --manifest-path src-tauri/Cargo.toml live_mkv_stream_reads_cues_and_lines -- --ignored --nocapture`
    #[ignore = "requires SMARTSUBS_MKV_SMOKE_URL pointing to a live HTTP MKV stream"]
    #[tokio::test]
    async fn live_mkv_stream_reads_cues_and_lines() {
        let url = std::env::var("SMARTSUBS_MKV_SMOKE_URL").expect("set SMARTSUBS_MKV_SMOKE_URL");
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let (head_bytes, file_size) = read_range_with_total(&http, &url, 0, 64 * 1024).await.unwrap();
        assert!(file_size.is_some(), "expected Content-Range total file_size");
        let mut head = mkv::parse_head(&head_bytes).unwrap();
        if head.cues.is_none() {
            if let Some(more) = head.more {
                let body = body_at(&http, &url, more, &head_bytes, MAX_INFO).await.unwrap();
                mkv::merge_seek_head(&mut head, &body);
            }
        }
        let scale = match head.info {
            Some((at, _)) => mkv::parse_scale(&body_at(&http, &url, at, &head_bytes, MAX_INFO).await.unwrap()),
            None => mkv::parse_scale(&[]),
        };
        let tracks = mkv::parse_tracks(&body_at(&http, &url, head.tracks.unwrap().0, &head_bytes, MAX_TRACKS).await.unwrap());
        let picked = mkv::pick_track(&tracks);
        let track = picked[0].clone();
        let cues_body = body_at(&http, &url, head.cues.unwrap().0, &head_bytes, MAX_CUES).await.unwrap();
        let cues = mkv::parse_cues(&cues_body, head.seg_data, track.number, scale);
        assert!(cues.len() >= 20, "expected >= 20 cues, got {}", cues.len());
        let piece = if torrserver::target(&url).is_some() { PIECE_FALLBACK } else { PIECE_PLAIN };
        let (est_all, est_head) = estimate(&cues, 0, HEAD_SECS, piece);
        eprintln!(
            "track #{} ({}) file_size={:?} cues={} rel_none={} est_all={}MiB est_head={}MiB",
            track.number,
            track_label(&track),
            file_size,
            cues.len(),
            cues.iter().filter(|c| c.rel.is_none()).count(),
            est_all >> 20,
            est_head >> 20
        );

        let file = Arc::new(File { seg_data: head.seg_data, scale, piece, file_size, tracks, cues_body });
        let idx = Index { track, cues, file };
        let cache = ClusterCache::new(CLUSTER_CACHE_CAP);
        let take_n = idx.cues.len().min(10);
        for (i, c) in idx.cues.iter().take(take_n).enumerate() {
            let got = fetch(&http, &url, &idx, &cache, c)
                .await
                .unwrap_or_else(|e| panic!("cue #{i} at {:.3}s (cluster {}) failed: {e}", c.time, c.cluster));
            assert!(!got.is_empty(), "cue #{i} at {:.3}s returned no lines", c.time);
            for m in got {
                eprintln!(
                    "  #{i} [{:.3}s dur={:?}] {}",
                    c.time,
                    m.dur,
                    m.text.replace('\r', "").replace('\n', " / ")
                );
            }
        }
    }
}
