//! Minimal Matroska (EBML) reader for the parts of an MKV that hold embedded subtitles: the
//! SeekHead/Tracks/Cues headers and the text of one block. There is no I/O here: the caller reads
//! byte ranges and hands them in, so every function stays pure and testable.

use anyhow::anyhow;
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

// Top level.
const EBML: u64 = 0x1A45_DFA3;
const SEGMENT: u64 = 0x1853_8067;
// Segment children.
const SEEK_HEAD: u64 = 0x114D_9B74;
const SEEK: u64 = 0x4DBB;
const SEEK_ID: u64 = 0x53AB;
const SEEK_POSITION: u64 = 0x53AC;
const INFO: u64 = 0x1549_A966;
const TIMESTAMP_SCALE: u64 = 0x2AD7_B1;
const TRACKS: u64 = 0x1654_AE6B;
const CUES: u64 = 0x1C53_BB6B;
pub const CLUSTER: u64 = 0x1F43_B675;
const CLUSTER_TIMESTAMP: u64 = 0xE7;
// TrackEntry.
const TRACK_ENTRY: u64 = 0xAE;
const TRACK_NUMBER: u64 = 0xD7;
const TRACK_TYPE: u64 = 0x83;
const CODEC_ID: u64 = 0x86;
const NAME: u64 = 0x536E;
const LANGUAGE: u64 = 0x22B5_9C;
const LANGUAGE_BCP47: u64 = 0x22B5_9D;
const FLAG_FORCED: u64 = 0x55AA;
// Cues.
const CUE_POINT: u64 = 0xBB;
const CUE_TIME: u64 = 0xB3;
const CUE_TRACK_POSITIONS: u64 = 0xB7;
const CUE_TRACK: u64 = 0xF7;
const CUE_CLUSTER_POSITION: u64 = 0xF1;
const CUE_RELATIVE_POSITION: u64 = 0xF0;
const CUE_DURATION: u64 = 0xB2;
// Blocks.
const BLOCK_GROUP: u64 = 0xA0;
const BLOCK: u64 = 0xA1;
const BLOCK_DURATION: u64 = 0x9B;
const SIMPLE_BLOCK: u64 = 0xA3;

/// A single text block is a few KiB; anything bigger is a false match on a neighbouring byte.
const MAX_BLOCK: u64 = 64 << 10;
const TRACK_TYPE_SUBTITLE: u64 = 17;
const CODE_ID_UTF8: &str = "S_TEXT/UTF8";
/// TimestampScale when Info has none: 1 000 000 ns = 1 ms per tick.
const DEFAULT_SCALE_NS: u64 = 1_000_000;

/// Positions of the head elements, all absolute file offsets.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Head {
    /// Offset of the first Segment child: the Segment header ends here.
    pub seg_data: u64,
    /// `(offset, element size)`, the size 0 when only SeekHead named the element.
    pub info: Option<(u64, u64)>,
    pub tracks: Option<(u64, u64)>,
    pub cues: Option<(u64, u64)>,
    /// A second SeekHead further in the file, whose entries the caller merges.
    pub more: Option<u64>,
}

/// One text subtitle track of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextTrack {
    pub number: u64,
    pub name: String,
    /// `LanguageBCP47` when present, else `Language`, else `"eng"` (Matroska's default).
    pub lang: String,
    pub forced: bool,
}

/// One cue of `Cues`: where its block starts and when.
#[derive(Debug, Clone, PartialEq)]
pub struct CueRef {
    pub time: f64,
    pub duration: Option<f64>,
    /// Absolute offset of the Cluster element holding the block.
    pub cluster: u64,
    /// Block offset from the Cluster data start (`cluster + 4 + size vint`), absent in Matroska v2.
    pub rel: Option<u64>,
}

/// One non-laced text block extracted from a Matroska Cluster body.
#[derive(Debug, Clone, PartialEq)]
pub struct ClusterBlock {
    pub time: f64,
    pub duration: Option<f64>,
    pub text: String,
}

/// Parsed EBML element header at offset 0 of a slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ElemHeader {
    pub id: u64,
    /// Offset of the first body byte (header byte length).
    pub body: usize,
    pub size: u64,
    /// `false` when the EBML size is all-ones ("unknown").
    pub known: bool,
}

/// Reads an EBML variable-length integer at `b[i]`. `keep_marker` keeps the length marker bits,
/// which is what element IDs need; sizes are read without it. Returns `(value, bytes used)`.
pub fn vint(b: &[u8], i: usize, keep_marker: bool) -> Option<(u64, usize)> {
    let first = *b.get(i)?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    let end = i.checked_add(len)?;
    if len > 8 || end > b.len() {
        return None;
    }
    let mut v = if keep_marker { first as u64 } else { (first as u64) & (0xFF >> len) };
    for k in 1..len {
        v = (v << 8) | b[i + k] as u64;
    }
    Some((v, len))
}

/// An all-ones size means "unknown": the element runs to the end of the file.
fn unknown_size(v: u64, len: usize) -> bool {
    v == (1u64 << (7 * len)) - 1
}

fn header(b: &[u8], i: usize) -> Option<ElemHeader> {
    let (id, n) = vint(b, i, true)?;
    let size_at = i.checked_add(n)?;
    let (size, m) = vint(b, size_at, false)?;
    let body = size_at.checked_add(m)?;
    Some(ElemHeader { id, body, size, known: !unknown_size(size, m) })
}

/// Parses an EBML element header at the start of `b`.
pub fn elem_header(b: &[u8]) -> Option<ElemHeader> {
    header(b, 0)
}

/// Complete child elements of `b` as `(id, body)`; walking stops at a truncated or unknown-size one.
fn kids(b: &[u8]) -> Vec<(u64, &[u8])> {
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        let Some(h) = header(b, i) else { break };
        if !h.known {
            break;
        }
        let Some(size) = usize::try_from(h.size).ok() else { break };
        let Some(end) = h.body.checked_add(size) else { break };
        let Some(body) = b.get(h.body..end) else { break };
        out.push((h.id, body));
        i = end;
    }
    out
}

fn uint(b: &[u8]) -> u64 {
    b.iter().fold(0u64, |a, x| (a << 8) | *x as u64)
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim_end_matches('\0').to_string()
}

fn not_mkv() -> anyhow::Error {
    anyhow!("не Matroska")
}

/// Reads the first 64 KiB of the file: where the Segment data, Info, Tracks and Cues are.
pub fn parse_head(buf: &[u8]) -> anyhow::Result<Head> {
    let (id, _) = vint(buf, 0, true).ok_or_else(not_mkv)?;
    let mut i = 0usize;
    if id == EBML {
        let h = header(buf, 0).ok_or_else(not_mkv)?;
        if !h.known {
            return Err(not_mkv());
        }
        let h_size = usize::try_from(h.size).map_err(|_| not_mkv())?;
        i = h.body.checked_add(h_size).ok_or_else(not_mkv)?;
    }
    let (id, n) = vint(buf, i, true).ok_or_else(not_mkv)?;
    if id != SEGMENT {
        return Err(not_mkv());
    }
    let size_at = i.checked_add(n).ok_or_else(not_mkv)?;
    let (_, m) = vint(buf, size_at, false).ok_or_else(not_mkv)?;
    let seg_off = size_at.checked_add(m).ok_or_else(not_mkv)?;
    let seg_data = u64::try_from(seg_off).map_err(|_| not_mkv())?;

    let mut head = Head { seg_data, ..Default::default() };
    let mut i = seg_off;
    while i < buf.len() {
        let Some(h) = header(buf, i) else { break };
        if !h.known {
            break;
        }
        let Some(size) = usize::try_from(h.size).ok() else { break };
        let Some(end) = h.body.checked_add(size) else { break };
        let Some(body) = buf.get(h.body..end) else { break };
        match h.id {
            CLUSTER => break,
            INFO => head.info = Some((i as u64, h.size)),
            TRACKS => head.tracks = Some((i as u64, h.size)),
            CUES => head.cues = Some((i as u64, h.size)),
            SEEK_HEAD => merge_seek_head(&mut head, body),
            _ => {}
        }
        i = end;
    }
    Ok(head)
}

/// Fills the positions SeekHead names; a directly found element keeps its size. Also used for the
/// second SeekHead a first one points at.
pub fn merge_seek_head(head: &mut Head, body: &[u8]) {
    for (id, seek) in kids(body) {
        if id != SEEK {
            continue;
        }
        let k = kids(seek);
        let Some((want, pos)) = k
            .iter()
            .find(|(i, _)| *i == SEEK_ID)
            .and_then(|(_, b)| vint(b, 0, true))
            .zip(k.iter().find(|(i, _)| *i == SEEK_POSITION).map(|(_, b)| uint(b)))
        else {
            continue;
        };
        let Some(at) = head.seg_data.checked_add(pos) else { continue };
        let slot = match want.0 {
            INFO => &mut head.info,
            TRACKS => &mut head.tracks,
            CUES => &mut head.cues,
            SEEK_HEAD => {
                head.more = Some(at);
                continue;
            }
            _ => continue,
        };
        if slot.is_none() {
            *slot = Some((at, 0));
        }
    }
}

/// Seconds per timestamp tick (`TimestampScale / 1e9`); 1 ms when the element is absent.
pub fn parse_scale(info_body: &[u8]) -> f64 {
    let ns = kids(info_body)
        .into_iter()
        .find(|(id, _)| *id == TIMESTAMP_SCALE)
        .map(|(_, b)| uint(b))
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_SCALE_NS);
    ns as f64 / 1e9
}

/// Text subtitle tracks of a Tracks element, in Matroska order.
pub fn parse_tracks(tracks_body: &[u8]) -> Vec<TextTrack> {
    let mut out = vec![];
    for (id, body) in kids(tracks_body) {
        if id != TRACK_ENTRY {
            continue;
        }
        let k = kids(body);
        let get = |want: u64| k.iter().find(|(i, _)| *i == want).map(|(_, b)| *b);
        if get(TRACK_TYPE).map(uint) != Some(TRACK_TYPE_SUBTITLE) {
            continue;
        }
        if get(CODEC_ID).map(text).as_deref() != Some(CODE_ID_UTF8) {
            continue;
        }
        let lang = get(LANGUAGE_BCP47)
            .map(text)
            .or_else(|| get(LANGUAGE).map(text))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "eng".into());
        out.push(TextTrack {
            number: get(TRACK_NUMBER).map(uint).unwrap_or(0),
            name: get(NAME).map(text).unwrap_or_default(),
            lang,
            forced: get(FLAG_FORCED).map(uint).unwrap_or(0) != 0,
        });
    }
    out
}

/// English tracks, best first: the plain ones, then SDH/forced/commentary/signs, Matroska order kept.
pub fn pick_track(tracks: &[TextTrack]) -> Vec<&TextTrack> {
    static NOISY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)sdh|forced|commentary|signs").unwrap());
    let noisy = &*NOISY;
    let (mut plain, mut marked) = (vec![], vec![]);
    for t in tracks {
        if t.forced || !t.lang.to_lowercase().starts_with("en") {
            continue;
        }
        if noisy.is_match(&t.name) {
            marked.push(t);
        } else {
            plain.push(t);
        }
    }
    plain.extend(marked);
    plain
}

/// Every cue of `track` that names a cluster (with or without `CueRelativePosition`), sorted by time.
pub fn parse_cues(cues_body: &[u8], seg_data: u64, track: u64, scale: f64) -> Vec<CueRef> {
    let mut out: Vec<(u64, CueRef)> = vec![];
    for (id, body) in kids(cues_body) {
        if id != CUE_POINT {
            continue;
        }
        let k = kids(body);
        let Some(time_ticks) = k.iter().find(|(i, _)| *i == CUE_TIME).map(|(_, b)| uint(b)) else { continue };
        for (_, positions) in k.iter().filter(|(i, _)| *i == CUE_TRACK_POSITIONS) {
            let p = kids(positions);
            let get = |want: u64| p.iter().find(|(i, _)| *i == want).map(|(_, b)| uint(b));
            if get(CUE_TRACK) != Some(track) {
                continue;
            }
            let Some(cluster) = get(CUE_CLUSTER_POSITION) else { continue };
            let Some(abs_cluster) = seg_data.checked_add(cluster) else { continue };
            let rel = get(CUE_RELATIVE_POSITION);
            out.push((
                time_ticks,
                CueRef {
                    time: time_ticks as f64 * scale,
                    duration: get(CUE_DURATION).map(|d| d as f64 * scale),
                    cluster: abs_cluster,
                    rel,
                },
            ));
        }
    }
    out.sort_by(|a, b| a.1.time.total_cmp(&b.1.time).then_with(|| a.0.cmp(&b.0)));
    let mut seen: HashSet<(u64, Option<u64>, Option<u64>)> = HashSet::new();
    out.retain(|(ticks, c)| {
        let key = match c.rel {
            Some(r) => (c.cluster, Some(r), None),
            None => (c.cluster, None, Some(*ticks)),
        };
        seen.insert(key)
    });
    out.into_iter().map(|(_, c)| c).collect()
}

struct Located<'a> {
    /// Length of the Cluster size vint this block was found with (1..=8).
    l: usize,
    /// Declared total length of the block element, header included.
    total: u64,
    /// Declared body length.
    size: u64,
    /// The window from the body start on, possibly cut short by the window end.
    avail: &'a [u8],
    group: bool,
}

/// The block-element body starts `l - 1` bytes into `win`, because `win` begins five bytes before
/// the element position and the Cluster size vint is `l` bytes long.
fn locate<'a>(win: &'a [u8], track: u64) -> Option<Located<'a>> {
    for l in 1..=8usize {
        let i = l - 1;
        let Some((id, n)) = vint(win, i, true) else { continue };
        if id != BLOCK_GROUP && id != SIMPLE_BLOCK {
            continue;
        }
        let Some(size_at) = i.checked_add(n) else { continue };
        let Some((size, m)) = vint(win, size_at, false) else { continue };
        // The offsets before the real one can land on video payload, where a stray 0xA0/0xA3 and a
        // matching track byte would be a false match; a text block is never this big.
        if size == 0 || size > MAX_BLOCK {
            continue;
        }
        let Some(body) = size_at.checked_add(m) else { continue };
        let Some(avail) = win.get(body..) else { continue };
        let group = id == BLOCK_GROUP;
        // Track number: the block's first vint, inside the group's Block child when there is one.
        let mut at = 0usize;
        if group {
            let Some(off) = find_child(avail, BLOCK) else { continue };
            at = off;
        }
        match vint(avail, at, false) {
            Some((t, _)) if t == track => {}
            _ => continue,
        }
        let Some(hdr_len) = u64::try_from(n + m).ok() else { continue };
        let Some(total) = hdr_len.checked_add(size) else { continue };
        return Some(Located { l, total, size, avail, group });
    }
    None
}

/// Offset of the body of the first child `want` inside `b`, reading headers only, so a child whose
/// body is cut by the window still counts.
fn find_child(b: &[u8], want: u64) -> Option<usize> {
    let mut i = 0;
    while i < b.len() {
        let (id, n) = vint(b, i, true)?;
        let size_at = i.checked_add(n)?;
        let (size, m) = vint(b, size_at, false)?;
        let body = size_at.checked_add(m)?;
        if id == want {
            return Some(body);
        }
        let step = usize::try_from(size).ok()?;
        i = body.checked_add(step)?;
    }
    None
}

/// `(l, total bytes of the element)` when the header at the cue position is a block of `track`:
/// the caller re-reads `total` bytes from `cluster + 4 + l + rel` when the window cut the text.
pub fn block_span(win: &[u8], track: u64) -> Option<(usize, u64)> {
    let e = locate(win, track)?;
    Some((e.l, e.total))
}

/// Parses a Matroska Block / SimpleBlock payload for `track`, rejecting laced or truncated blocks.
fn parse_block_data(block: &[u8], track: u64) -> Option<(i16, String)> {
    let (t, n) = vint(block, 0, false)?;
    if t != track {
        return None;
    }
    let frame = block.get(n..)?;
    // 2 bytes of signed big-endian relative timecode, then the flags byte (bits 1-2 = lacing).
    let flags = *frame.get(2)?;
    if flags & 0x06 != 0 {
        return None;
    }
    let tc = i16::from_be_bytes([frame[0], frame[1]]);
    Some((tc, String::from_utf8_lossy(&frame[3..]).into_owned()))
}

/// Distinguishes zero-filled holes (e.g. TorrServer returning 0x00 for an evicted/partial piece)
/// from arbitrary malformed or truncated Matroska data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClusterError {
    ZeroHole,
    Corrupt,
}

/// True when `buf` is non-empty and either all zero bytes or starts with at least 16 zero bytes
/// (impossible for a valid EBML element header, typical of TorrServer cache/piece zero-holes).
pub fn starts_with_zero_hole(buf: &[u8]) -> bool {
    !buf.is_empty() && (buf.iter().all(|&b| b == 0) || (buf.len() >= 16 && buf[..16].iter().all(|&b| b == 0)))
}

fn bad_cluster() -> anyhow::Error {
    anyhow!("повреждённый или неполный кластер Matroska")
}

/// Extracts every non-laced block of `track` from a Cluster body, classifying zero-filled holes
/// separately from corrupt/truncated EBML.
pub fn parse_cluster_blocks_checked(cluster_body: &[u8], track: u64, scale: f64) -> Result<Vec<ClusterBlock>, ClusterError> {
    if starts_with_zero_hole(cluster_body) {
        return Err(ClusterError::ZeroHole);
    }
    let mut cluster_ts: u64 = 0;
    let mut raw: Vec<(i16, Option<u64>, String)> = Vec::new();
    let mut i = 0usize;
    while i < cluster_body.len() {
        let Some(h) = header(cluster_body, i) else {
            return Err(if starts_with_zero_hole(&cluster_body[i..]) {
                ClusterError::ZeroHole
            } else {
                ClusterError::Corrupt
            });
        };
        if !h.known {
            return Err(ClusterError::Corrupt);
        }
        let size = usize::try_from(h.size).map_err(|_| ClusterError::Corrupt)?;
        let end = h.body.checked_add(size).ok_or(ClusterError::Corrupt)?;
        let body = cluster_body.get(h.body..end).ok_or(ClusterError::Corrupt)?;
        i = end;
        match h.id {
            CLUSTER_TIMESTAMP => cluster_ts = uint(body),
            SIMPLE_BLOCK => {
                let Some((t, n)) = vint(body, 0, false) else {
                    return Err(if starts_with_zero_hole(body) {
                        ClusterError::ZeroHole
                    } else {
                        ClusterError::Corrupt
                    });
                };
                let frame = body.get(n..).ok_or(ClusterError::Corrupt)?;
                if frame.len() < 3 {
                    return Err(ClusterError::Corrupt);
                }
                if t == track {
                    if let Some((tc, text)) = parse_block_data(body, track) {
                        raw.push((tc, None, text));
                    }
                }
            }
            BLOCK_GROUP => {
                let mut block: Option<&[u8]> = None;
                let mut dur: Option<u64> = None;
                let mut j = 0usize;
                while j < body.len() {
                    let Some(ch) = header(body, j) else {
                        return Err(if starts_with_zero_hole(&body[j..]) {
                            ClusterError::ZeroHole
                        } else {
                            ClusterError::Corrupt
                        });
                    };
                    if !ch.known {
                        return Err(ClusterError::Corrupt);
                    }
                    let csize = usize::try_from(ch.size).map_err(|_| ClusterError::Corrupt)?;
                    let cend = ch.body.checked_add(csize).ok_or(ClusterError::Corrupt)?;
                    let cbody = body.get(ch.body..cend).ok_or(ClusterError::Corrupt)?;
                    j = cend;
                    match ch.id {
                        BLOCK if block.is_none() => {
                            let Some((t, n)) = vint(cbody, 0, false) else {
                                return Err(if starts_with_zero_hole(cbody) {
                                    ClusterError::ZeroHole
                                } else {
                                    ClusterError::Corrupt
                                });
                            };
                            if cbody.get(n..).is_none_or(|f| f.len() < 3) {
                                return Err(ClusterError::Corrupt);
                            }
                            if t == track {
                                block = Some(cbody);
                            } else {
                                break;
                            }
                        }
                        BLOCK_DURATION => dur = Some(uint(cbody)),
                        _ => {}
                    }
                }
                if let Some(b) = block {
                    if let Some((tc, text)) = parse_block_data(b, track) {
                        raw.push((tc, dur, text));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(raw
        .into_iter()
        .map(|(tc, dur, text)| {
            let abs_ticks = if tc >= 0 {
                cluster_ts.saturating_add(tc as u64)
            } else {
                cluster_ts.saturating_sub(tc.unsigned_abs() as u64)
            };
            ClusterBlock {
                time: abs_ticks as f64 * scale,
                duration: dur.map(|d| d as f64 * scale),
                text,
            }
        })
        .collect())
}

/// Extracts every non-laced block of `track` from a Cluster body, skipping other tracks by element
/// headers. Absolute timestamps combine Cluster `Timestamp` (`0xE7`) with each block's signed `i16`
/// relative timecode without overflow. Returns `Err` if walking does not cleanly reach the end of
/// `cluster_body` (e.g. a zero-filled partial torrent piece or truncated EBML element).
pub fn parse_cluster_blocks(cluster_body: &[u8], track: u64, scale: f64) -> anyhow::Result<Vec<ClusterBlock>> {
    parse_cluster_blocks_checked(cluster_body, track, scale).map_err(|_| bad_cluster())
}

/// The line stored at the cue position: `(cluster size vint length, BlockDuration ticks, text)`.
pub fn block_in_window(win: &[u8], track: u64) -> Option<(usize, Option<u64>, String)> {
    let e = locate(win, track)?;
    let size = usize::try_from(e.size).ok()?;
    let body = e.avail.get(..size)?;
    let (block, duration) = if e.group {
        let k = kids(body);
        let block = k.iter().find(|(i, _)| *i == BLOCK).map(|(_, b)| *b)?;
        (block, k.iter().find(|(i, _)| *i == BLOCK_DURATION).map(|(_, b)| uint(b)))
    } else {
        (body, None)
    };
    let (_, text) = parse_block_data(block, track)?;
    Some((e.l, duration, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EBML_ID: &[u8] = &[0x1A, 0x45, 0xDF, 0xA3];
    const SEG_ID: &[u8] = &[0x18, 0x53, 0x80, 0x67];
    const SEEK_HEAD_ID: &[u8] = &[0x11, 0x4D, 0x9B, 0x74];
    const SEEK_ID_ID: &[u8] = &[0x4D, 0xBB];
    const SEEK_WANT: &[u8] = &[0x53, 0xAB];
    const SEEK_POS: &[u8] = &[0x53, 0xAC];
    const INFO_ID: &[u8] = &[0x15, 0x49, 0xA9, 0x66];
    const SCALE_ID: &[u8] = &[0x2A, 0xD7, 0xB1];
    const TRACKS_ID: &[u8] = &[0x16, 0x54, 0xAE, 0x6B];
    const ENTRY_ID: &[u8] = &[0xAE];
    const NUM_ID: &[u8] = &[0xD7];
    const TYPE_ID: &[u8] = &[0x83];
    const CODEC_ID_B: &[u8] = &[0x86];
    const NAME_ID: &[u8] = &[0x53, 0x6E];
    const LANG_ID: &[u8] = &[0x22, 0xB5, 0x9C];
    const FORCED_ID: &[u8] = &[0x55, 0xAA];
    const CUES_ID: &[u8] = &[0x1C, 0x53, 0xBB, 0x6B];
    const POINT_ID: &[u8] = &[0xBB];
    const TIME_ID: &[u8] = &[0xB3];
    const POS_ID: &[u8] = &[0xB7];
    const TRACK_ID: &[u8] = &[0xF7];
    const CLUSTER_POS: &[u8] = &[0xF1];
    const REL_POS: &[u8] = &[0xF0];
    const DUR_ID: &[u8] = &[0xB2];
    const CLUSTER_ID: &[u8] = &[0x1F, 0x43, 0xB6, 0x75];
    const CLUSTER_TS_ID: &[u8] = &[0xE7];
    const GROUP_ID: &[u8] = &[0xA0];
    const BLOCK_ID: &[u8] = &[0xA1];
    const BLOCK_DUR_ID: &[u8] = &[0x9B];
    const SIMPLE_ID: &[u8] = &[0xA3];

    fn size(n: usize, len: usize) -> Vec<u8> {
        let mut v = vec![0u8; len];
        let mut x = n as u64;
        for k in (0..len).rev() {
            v[k] = (x & 0xFF) as u8;
            x >>= 8;
        }
        v[0] |= 1u8 << (8 - len);
        v
    }

    fn el_sized(id: &[u8], body: &[u8], len: usize) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend(size(body.len(), len));
        out.extend_from_slice(body);
        out
    }

    fn el(id: &[u8], body: &[u8]) -> Vec<u8> {
        let len = (1..=8).find(|l| (body.len() as u64) < (1u64 << (7 * *l as u32)) - 1).unwrap();
        el_sized(id, body, len)
    }

    fn uint(n: u64) -> Vec<u8> {
        let b = n.to_be_bytes();
        b[b.iter().position(|x| *x != 0).unwrap_or(7)..].to_vec()
    }

    fn tvint(n: u64) -> u8 {
        0x80 | n as u8
    }

    /// A text block: track vint, 2-byte signed big-endian timecode, flags, then the line.
    fn block_signed(track: u64, tc: i16, flags: u8, text: &str) -> Vec<u8> {
        let mut b = vec![tvint(track)];
        b.extend(tc.to_be_bytes());
        b.push(flags);
        b.extend_from_slice(text.as_bytes());
        b
    }

    /// A text block: track vint, 2-byte timecode, flags, then the line.
    fn block(track: u64, tc: u16, flags: u8, text: &str) -> Vec<u8> {
        let mut b = vec![tvint(track)];
        b.extend(tc.to_be_bytes());
        b.push(flags);
        b.extend_from_slice(text.as_bytes());
        b
    }

    /// Cluster body with a video SimpleBlock and a track-3 BlockGroup; also the group's relative position.
    fn cluster(tc: u16, text: &str) -> (Vec<u8>, usize) {
        let mut body = el(SIMPLE_ID, &block(1, tc, 0x80, "video"));
        let rel = body.len();
        let mut group = el(BLOCK_ID, &block(3, tc, 0, text));
        group.extend(el(BLOCK_DUR_ID, &uint(1500)));
        body.extend(el(GROUP_ID, &group));
        (body, rel)
    }

    struct File {
        bytes: Vec<u8>,
        seg_data: u64,
        info: usize,
        tracks: usize,
        cluster1: usize,
        cluster2: usize,
        cues: usize,
        rel1: usize,
        rel2: usize,
        info_len: usize,
        tracks_len: usize,
    }

    /// A whole synthetic file: EBML header, Segment (8-byte size) with SeekHead, Info, Tracks,
    /// two clusters with 8-byte sizes and Cues.
    fn build() -> File {
        let ebml = el(EBML_ID, &[]);
        let info = el(INFO_ID, &el(SCALE_ID, &uint(1_000_000)));
        let mut tracks_body = vec![];
        for entry in [
            vec![el(NUM_ID, &uint(1)), el(TYPE_ID, &uint(1)), el(CODEC_ID_B, b"V_MPEG4/ISO/AVC")].concat(),
            vec![el(NUM_ID, &uint(2)), el(TYPE_ID, &uint(17)), el(CODEC_ID_B, b"S_TEXT/UTF8"), el(LANG_ID, b"rus")].concat(),
            // No Language element at all: Matroska's default is "eng".
            vec![el(NUM_ID, &uint(3)), el(TYPE_ID, &uint(17)), el(CODEC_ID_B, b"S_TEXT/UTF8"), el(NAME_ID, b"US")].concat(),
            vec![
                el(NUM_ID, &uint(4)),
                el(TYPE_ID, &uint(17)),
                el(CODEC_ID_B, b"S_TEXT/UTF8"),
                el(LANG_ID, b"eng"),
                el(FORCED_ID, &uint(1)),
            ]
            .concat(),
        ] {
            tracks_body.extend(el(ENTRY_ID, &entry));
        }
        let tracks = el(TRACKS_ID, &tracks_body);
        let (c1, rel1) = cluster(0, "Hello");
        let (c2, rel2) = cluster(4000, "Bye");
        let cluster1 = el_sized(CLUSTER_ID, &c1, 8);
        let cluster2 = el_sized(CLUSTER_ID, &c2, 8);

        let seg_data = ebml.len() + 4 + 8;
        // SeekHead first, with fixed 8-byte positions, so a second pass keeps every offset.
        let seek_head = |info_at: usize, tracks_at: usize, cues_at: usize| {
            let seek = |want: &[u8], at: usize| {
                el(SEEK_ID_ID, &[el(SEEK_WANT, want), el(SEEK_POS, &(at as u64).to_be_bytes())].concat())
            };
            el(
                SEEK_HEAD_ID,
                &[seek(INFO_ID, info_at), seek(TRACKS_ID, tracks_at), seek(CUES_ID, cues_at)].concat(),
            )
        };
        let sh_len = seek_head(0, 0, 0).len();
        let info_at = sh_len;
        let tracks_at = info_at + info.len();
        let cluster1_at = tracks_at + tracks.len();
        let cluster2_at = cluster1_at + cluster1.len();
        let cues_at = cluster2_at + cluster2.len();

        let point = |time: u64, track: u64, cluster_at: usize, rel: Option<usize>, duration: Option<u64>| {
            let mut pos = vec![el(TRACK_ID, &uint(track)), el(CLUSTER_POS, &uint(cluster_at as u64))];
            if let Some(rel) = rel {
                pos.push(el(REL_POS, &uint(rel as u64)));
            }
            if let Some(d) = duration {
                pos.push(el(DUR_ID, &uint(d)));
            }
            el(POINT_ID, &[el(TIME_ID, &uint(time)), el(POS_ID, &pos.concat())].concat())
        };
        let cues_body = [
            point(1000, 3, cluster1_at, Some(rel1), Some(1000)),
            point(5000, 3, cluster2_at, Some(rel2), None),
            point(2000, 1, cluster1_at, Some(0), None),
            // Matroska v2 cue without CueRelativePosition: kept with rel = None.
            point(3000, 3, cluster1_at, None, None),
        ]
        .concat();
        let cues = el(CUES_ID, &cues_body);

        let seg_body = [seek_head(info_at, tracks_at, cues_at), info.clone(), tracks.clone(), cluster1.clone(), cluster2.clone(), cues]
            .concat();
        let bytes = [ebml, el_sized(SEG_ID, &seg_body, 8)].concat();
        File {
            bytes,
            seg_data: seg_data as u64,
            info: info_at,
            tracks: tracks_at,
            cluster1: cluster1_at,
            cluster2: cluster2_at,
            cues: cues_at,
            rel1,
            rel2,
            info_len: info.len(),
            tracks_len: tracks.len(),
        }
    }

    #[test]
    fn head_names_the_segment_and_its_elements() {
        let f = build();
        let head = parse_head(&f.bytes).unwrap();
        assert_eq!(head.seg_data, f.seg_data);
        // Found directly, so the size is known too (5 = 4-byte element ID + 1-byte size).
        let body_len = |len: usize| (len - 5) as u64;
        assert_eq!(head.info, Some((f.seg_data + f.info as u64, body_len(f.info_len))));
        assert_eq!(head.tracks, Some((f.seg_data + f.tracks as u64, body_len(f.tracks_len))));
        // Cues lie past the first cluster, so only SeekHead knows them: no size.
        assert_eq!(head.cues, Some((f.seg_data + f.cues as u64, 0)));
        assert_eq!(head.more, None);
        assert!(parse_head(b"not an mkv at all").is_err());
    }

    #[test]
    fn tracks_are_text_only_and_english_ones_are_picked() {
        let f = build();
        let head = parse_head(&f.bytes).unwrap();
        let at = head.tracks.unwrap().0 as usize;
        let tracks_body = &f.bytes[at + 5..at + 5 + head.tracks.unwrap().1 as usize];
        assert_eq!(parse_scale(&[]), 0.001);
        let tracks = parse_tracks(tracks_body);
        assert_eq!(tracks.len(), 3);
        assert_eq!(tracks[0].number, 2);
        assert_eq!(tracks[0].lang, "rus");
        assert_eq!(tracks[1].number, 3);
        assert_eq!(tracks[1].lang, "eng");
        assert_eq!(tracks[1].name, "US");
        assert!(tracks[2].forced);
        let picked = pick_track(&tracks);
        assert_eq!(picked.iter().map(|t| t.number).collect::<Vec<_>>(), vec![3]);
    }

    #[test]
    fn noisy_names_come_last() {
        let tracks = vec![
            TextTrack { number: 1, name: "SDH".into(), lang: "en".into(), forced: false },
            TextTrack { number: 2, name: "US".into(), lang: "eng".into(), forced: false },
            TextTrack { number: 3, name: "Signs".into(), lang: "en-US".into(), forced: false },
        ];
        assert_eq!(pick_track(&tracks).iter().map(|t| t.number).collect::<Vec<_>>(), vec![2, 1, 3]);
    }

    #[test]
    fn cues_carry_absolute_clusters_in_time_order() {
        let f = build();
        let head = parse_head(&f.bytes).unwrap();
        let at = head.cues.unwrap().0 as usize;
        let body = &f.bytes[at + 5..];
        let cues = parse_cues(body, f.seg_data, 3, 0.001);
        assert_eq!(cues.len(), 3);
        assert_eq!(cues[0].time, 1.0);
        assert_eq!(cues[0].duration, Some(1.0));
        assert_eq!(cues[0].cluster, f.seg_data + f.cluster1 as u64);
        assert_eq!(cues[0].rel, Some(f.rel1 as u64));
        assert_eq!(cues[1].time, 3.0);
        assert_eq!(cues[1].duration, None);
        assert_eq!(cues[1].cluster, f.seg_data + f.cluster1 as u64);
        assert_eq!(cues[1].rel, None);
        assert_eq!(cues[2].time, 5.0);
        assert_eq!(cues[2].duration, None);
        assert_eq!(cues[2].cluster, f.seg_data + f.cluster2 as u64);
        assert_eq!(cues[2].rel, Some(f.rel2 as u64));
        // No cue of the video track got through.
        let video = parse_cues(body, f.seg_data, 1, 0.001);
        assert_eq!(video.len(), 1);
        assert_eq!(video[0].time, 2.0);
        assert_eq!(video[0].rel, Some(0));
    }

    #[test]
    fn block_text_and_duration_from_a_window() {
        let f = build();
        let cues = {
            let head = parse_head(&f.bytes).unwrap();
            let at = head.cues.unwrap().0 as usize;
            parse_cues(&f.bytes[at + 5..], f.seg_data, 3, 0.001)
        };
        let cue = &cues[0];
        let base = (cue.cluster + cue.rel.unwrap()) as usize;
        let win = &f.bytes[base + 5..(base + 12 + 4096).min(f.bytes.len())];
        assert_eq!(block_in_window(win, 3), Some((8, Some(1500), "Hello".to_string())));
        assert_eq!(block_span(win, 3), Some((8, block_span_len(&f, &cues[0]))));

        // The same window for the video SimpleBlock is not track 3.
        let video = &f.bytes[(f.seg_data as usize + f.cluster1) + 5..];
        assert_eq!(block_in_window(video, 3), None);
        assert_eq!(block_in_window(video, 1), Some((8, None, "video".to_string())));
    }

    /// Total bytes of the track-3 block element of `cue`, read straight from its header.
    fn block_span_len(f: &File, cue: &CueRef) -> u64 {
        let at = (cue.cluster + cue.rel.unwrap()) as usize + 12;
        let (_, n) = vint(&f.bytes, at, true).unwrap();
        let (size, m) = vint(&f.bytes, at + n, false).unwrap();
        (n + m) as u64 + size
    }

    #[test]
    fn a_window_cut_before_the_text_still_finds_the_span() {
        let f = build();
        let cues = {
            let head = parse_head(&f.bytes).unwrap();
            let at = head.cues.unwrap().0 as usize;
            parse_cues(&f.bytes[at + 5..], f.seg_data, 3, 0.001)
        };
        let base = (cues[0].cluster + cues[0].rel.unwrap()) as usize;
        // Only the first 10 bytes of the element: header and block header, no text.
        let win = &f.bytes[base + 5..base + 12 + 10];
        assert_eq!(block_in_window(win, 3), None);
        assert_eq!(block_span(win, 3), Some((8, block_span_len(&f, &cues[0]))));
    }

    #[test]
    fn laced_blocks_are_rejected() {
        let mut body = el(BLOCK_ID, &block(3, 0, 0x06, "a\0b"));
        body.extend(el(BLOCK_DUR_ID, &uint(10)));
        let mut win = vec![0u8; 7];
        win.extend(el(GROUP_ID, &body));
        assert_eq!(block_in_window(&win, 3), None);
    }

    #[test]
    fn v2_cues_without_rel_keep_distinct_times_and_dedup_same_time_in_cluster() {
        let point = |time: u64, track: u64, cluster_at: u64, rel: Option<u64>| {
            let mut pos = vec![el(TRACK_ID, &uint(track)), el(CLUSTER_POS, &uint(cluster_at))];
            if let Some(r) = rel {
                pos.push(el(REL_POS, &uint(r)));
            }
            el(POINT_ID, &[el(TIME_ID, &uint(time)), el(POS_ID, &pos.concat())].concat())
        };
        let cues_body = [
            // Out of order, multiple distinct cues in the same cluster (200), plus a duplicate
            // simultaneous entry at 1500 ms and cues in another cluster (500).
            point(2500, 13, 200, None),
            point(1500, 13, 200, None),
            point(1500, 13, 200, None),
            point(4000, 13, 500, None),
            // Same timestamp as above in a different cluster is distinct.
            point(1500, 13, 500, None),
            // Different track ignored.
            point(1000, 1, 200, None),
            // v4 cues in the same cluster at same timestamp but distinct rel stay separate;
            // duplicate (cluster, Some(rel)) is deduped.
            point(6000, 13, 900, Some(10)),
            point(6000, 13, 900, Some(40)),
            point(6000, 13, 900, Some(10)),
        ]
        .concat();

        let cues = parse_cues(&cues_body, 52, 13, 0.001);
        assert_eq!(
            cues,
            vec![
                CueRef { time: 1.5, duration: None, cluster: 252, rel: None },
                CueRef { time: 1.5, duration: None, cluster: 552, rel: None },
                CueRef { time: 2.5, duration: None, cluster: 252, rel: None },
                CueRef { time: 4.0, duration: None, cluster: 552, rel: None },
                CueRef { time: 6.0, duration: None, cluster: 952, rel: Some(10) },
                CueRef { time: 6.0, duration: None, cluster: 952, rel: Some(40) },
            ]
        );
    }

    #[test]
    fn parse_cluster_blocks_extracts_multi_cue_simultaneous_and_signed_timecodes() {
        let bg = |track: u64, tc: i16, flags: u8, text: &str, dur: Option<u64>, dur_first: bool| {
            let mut body = Vec::new();
            if dur_first {
                if let Some(d) = dur {
                    body.extend(el(BLOCK_DUR_ID, &uint(d)));
                }
                body.extend(el(BLOCK_ID, &block_signed(track, tc, flags, text)));
            } else {
                body.extend(el(BLOCK_ID, &block_signed(track, tc, flags, text)));
                if let Some(d) = dur {
                    body.extend(el(BLOCK_DUR_ID, &uint(d)));
                }
            }
            el(GROUP_ID, &body)
        };

        let mut cluster_body = Vec::new();
        // Unknown/metadata element before Timestamp (e.g. Void 0xEC) should be skipped.
        cluster_body.extend(el(&[0xEC], &[0xAA; 16]));
        cluster_body.extend(el(CLUSTER_TS_ID, &uint(10_000)));
        // Video SimpleBlock & audio BlockGroup on other tracks should be skipped cleanly.
        cluster_body.extend(el(SIMPLE_ID, &block_signed(1, 0, 0x80, &"V".repeat(128))));
        cluster_body.extend(bg(2, 100, 0, "audio", Some(200), false));
        // Negative signed i16 relative timecode: 10_000 - 250 = 9_750 ms.
        cluster_body.extend(bg(13, -250, 0, "Earlier line", Some(1200), false));
        // Simultaneous cues at 10_500 ms: one BlockGroup (duration before block) and one SimpleBlock.
        cluster_body.extend(bg(13, 500, 0, "Top sign", Some(2000), true));
        cluster_body.extend(el(SIMPLE_ID, &block_signed(13, 500, 0, "Bottom speech")));
        // Laced blocks for track 13 (Xiph 0x02, Fixed 0x04, EBML 0x06) must be skipped.
        cluster_body.extend(el(SIMPLE_ID, &block_signed(13, 600, 0x02, "laced-xiph")));
        cluster_body.extend(bg(13, 700, 0x04, "laced-fixed", Some(500), false));
        cluster_body.extend(bg(13, 800, 0x06, "laced-ebml", Some(500), false));
        // Positive timecode later in same cluster.
        cluster_body.extend(bg(13, 3200, 0, "Later line", Some(3550), false));

        let blocks = parse_cluster_blocks(&cluster_body, 13, 0.001).unwrap();
        assert_eq!(blocks.len(), 4);
        let expect = [
            (9.75, Some(1.2), "Earlier line"),
            (10.5, Some(2.0), "Top sign"),
            (10.5, None, "Bottom speech"),
            (13.2, Some(3.55), "Later line"),
        ];
        for (got, (t, dur, text)) in blocks.iter().zip(expect) {
            assert!((got.time - t).abs() < 1e-12, "time: {} vs {t}", got.time);
            match (got.duration, dur) {
                (Some(a), Some(b)) => assert!((a - b).abs() < 1e-12, "dur: {a} vs {b}"),
                (None, None) => {}
                other => panic!("duration mismatch: {other:?}"),
            }
            assert_eq!(got.text, text);
        }
    }

    #[test]
    fn parse_cluster_blocks_clamps_underflow_and_rejects_corrupt_or_zero_gapped_bodies() {
        // Negative relative timecode larger than cluster_ts clamps to 0.0 (including i16::MIN).
        let mut underflow = Vec::new();
        underflow.extend(el(CLUSTER_TS_ID, &uint(100)));
        // Valid Void (0xEC) filled with zero bytes must NOT trigger a false corruption error.
        underflow.extend(el(&[0xEC], &[0u8; 32]));
        underflow.extend(el(SIMPLE_ID, &block_signed(13, -500, 0, "clamped")));
        underflow.extend(el(SIMPLE_ID, &block_signed(13, i16::MIN, 0, "min-i16")));
        let blocks = parse_cluster_blocks(&underflow, 13, 0.001).unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].time, 0.0);
        assert_eq!(blocks[0].text, "clamped");
        assert_eq!(blocks[1].time, 0.0);
        assert_eq!(blocks[1].text, "min-i16");

        // Huge cluster_ts near i64::MAX / u64::MAX with positive i16::MAX must never panic.
        let mut huge = Vec::new();
        huge.extend(el(CLUSTER_TS_ID, &u64::MAX.to_be_bytes()));
        huge.extend(el(SIMPLE_ID, &block_signed(13, i16::MAX, 0, "max")));
        let blocks = parse_cluster_blocks(&huge, 13, 0.001).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].text, "max");
        assert!(blocks[0].time.is_finite());

        // Mid-cluster 0x00 hole (TorrServer partial piece) must return Err so it never caches.
        let mut zero_gap = Vec::new();
        zero_gap.extend(el(CLUSTER_TS_ID, &uint(1000)));
        zero_gap.extend(el(SIMPLE_ID, &block_signed(1, 0, 0x80, "video")));
        zero_gap.extend_from_slice(&[0u8; 64]);
        assert!(parse_cluster_blocks(&zero_gap, 13, 0.001).is_err());
        assert_eq!(parse_cluster_blocks_checked(&zero_gap, 13, 0.001), Err(ClusterError::ZeroHole));
        assert_eq!(parse_cluster_blocks_checked(&[0u8; 64], 13, 0.001), Err(ClusterError::ZeroHole));

        // Truncated SimpleBlock payload (missing flags byte) -> Err (Corrupt, not ZeroHole).
        let mut trunc_sb = Vec::new();
        trunc_sb.extend(el(CLUSTER_TS_ID, &uint(1000)));
        trunc_sb.extend(el(SIMPLE_ID, &[tvint(13), 0x00]));
        assert!(parse_cluster_blocks(&trunc_sb, 13, 0.001).is_err());
        assert_eq!(parse_cluster_blocks_checked(&trunc_sb, 13, 0.001), Err(ClusterError::Corrupt));

        // Zero-filled SimpleBlock body (invalid track vint 0x00) -> ZeroHole.
        let mut zero_sb = Vec::new();
        zero_sb.extend(el(CLUSTER_TS_ID, &uint(1000)));
        zero_sb.extend(el(SIMPLE_ID, &[0u8; 16]));
        assert!(parse_cluster_blocks(&zero_sb, 13, 0.001).is_err());
        assert_eq!(parse_cluster_blocks_checked(&zero_sb, 13, 0.001), Err(ClusterError::ZeroHole));

        // Unknown-size child inside BlockGroup -> Err.
        let mut bad_bg = Vec::new();
        bad_bg.extend(el(CLUSTER_TS_ID, &uint(1000)));
        bad_bg.extend(el(GROUP_ID, &[0xA1, 0xFF, 0x00]));
        assert!(parse_cluster_blocks(&bad_bg, 13, 0.001).is_err());

        // Huge/overflowing element size -> Err (no panic).
        let mut huge_el = Vec::new();
        huge_el.extend(el(CLUSTER_TS_ID, &uint(1000)));
        huge_el.extend_from_slice(SIMPLE_ID);
        huge_el.extend_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE]);
        assert!(parse_cluster_blocks(&huge_el, 13, 0.001).is_err());

        // Unknown-size child at cluster level -> Err.
        let mut unk = Vec::new();
        unk.extend(el(CLUSTER_TS_ID, &uint(1000)));
        unk.extend_from_slice(&[0xA3, 0xFF, tvint(13), 0, 0, 0, b'x']);
        assert!(parse_cluster_blocks(&unk, 13, 0.001).is_err());
    }

    #[test]
    fn elem_header_reports_known_and_unknown_sizes() {
        let hdr = el(CLUSTER_ID, &[0u8; 42]);
        assert_eq!(
            elem_header(&hdr),
            Some(ElemHeader { id: CLUSTER, body: 5, size: 42, known: true })
        );
        // 1-byte unknown size (0xFF -> value 127, known = false).
        let unk1 = [0x1F, 0x43, 0xB6, 0x75, 0xFF];
        assert_eq!(
            elem_header(&unk1),
            Some(ElemHeader { id: CLUSTER, body: 5, size: 127, known: false })
        );
        // 8-byte unknown size.
        let unk8 = [0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
        assert_eq!(
            elem_header(&unk8),
            Some(ElemHeader { id: CLUSTER, body: 12, size: (1u64 << 56) - 1, known: false })
        );
        // Truncated or zero-byte header -> None.
        assert_eq!(elem_header(&[]), None);
        assert_eq!(elem_header(&[0u8; 16]), None);
        assert_eq!(elem_header(&[0x1F, 0x43, 0xB6, 0x75]), None);
    }

    #[test]
    fn malformed_ebml_sizes_and_offsets_do_not_overflow_or_panic() {
        assert_eq!(vint(&[0x80], usize::MAX, true), None);

        let mut huge_ebml = EBML_ID.to_vec();
        huge_ebml.extend_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE]);
        huge_ebml.extend_from_slice(SEG_ID);
        huge_ebml.push(0x80);
        assert!(parse_head(&huge_ebml).is_err());

        let point = el(
            POINT_ID,
            &[
                el(TIME_ID, &uint(10)),
                el(
                    POS_ID,
                    &[el(TRACK_ID, &uint(3)), el(CLUSTER_POS, &[0xFF; 8]), el(REL_POS, &uint(0))]
                        .concat(),
                ),
            ]
            .concat(),
        );
        assert!(parse_cues(&point, 100, 3, 0.001).is_empty());

        let seek_head_body = el(
            &[0x4D, 0xBB],
            &[el(SEEK_WANT, CUES_ID), el(SEEK_POS, &[0xFF; 8])].concat(),
        );
        let mut head = Head { seg_data: 64, ..Default::default() };
        merge_seek_head(&mut head, &seek_head_body);
        assert!(head.cues.is_none());

        let mut win = vec![0u8; 7];
        win.extend_from_slice(GROUP_ID);
        win.push(0x8A);
        win.extend_from_slice(&[0x42, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE, 0x00]);
        assert_eq!(block_in_window(&win, 3), None);
    }
}
