/** A buffered interval as `[start, end]` in media time. */
export type Range = [number, number]

export type MseVideoCaps = {
  /** WebView MSE can decode 8-bit HEVC (`hvc1` Main). */
  hevc: boolean
  /** WebView MSE can decode 10-bit HEVC (`hvc1` Main 10 — HDR10 / HLG / DV 8.1 / 10-bit SDR). */
  hevc10: boolean
}

const AVC = [0x61, 0x76, 0x63, 0x43] // 'avcC'
const HVC = [0x68, 0x76, 0x63, 0x43] // 'hvcC'
const HEV1 = [0x68, 0x65, 0x76, 0x31] // 'hev1'
const HVC1 = [0x68, 0x76, 0x63, 0x31] // 'hvc1'
const AAC = 'mp4a.40.2'
const PROFILE_SPACE = ['', 'A', 'B', 'C'] as const

function findTag(b: Uint8Array, tag: readonly number[]): number {
  for (let k = 0; k + 3 < b.length; k++) {
    if (b[k] === tag[0] && b[k + 1] === tag[1] && b[k + 2] === tag[2] && b[k + 3] === tag[3]) return k
  }
  return -1
}

function reverseBits32(n: number): number {
  let x = n >>> 0
  let r = 0
  for (let bit = 0; bit < 32; bit++) {
    r = ((r << 1) | (x & 1)) >>> 0
    x >>>= 1
  }
  return r >>> 0
}

export function isHevcCodec(codec: string): boolean {
  return /codecs="[^"]*(hvc1|hev1)\./i.test(codec)
}

/** Probes the active WebView's MSE support for 8-bit and 10-bit HEVC (including HDR10/HLG/DV 8.1). */
export function detectMseVideoCaps(): MseVideoCaps {
  if (typeof MediaSource === 'undefined' || typeof MediaSource.isTypeSupported !== 'function') {
    return { hevc: false, hevc10: false }
  }
  return {
    hevc: MediaSource.isTypeSupported(`video/mp4; codecs="hvc1.1.6.L120.90,${AAC}"`),
    hevc10: MediaSource.isTypeSupported(`video/mp4; codecs="hvc1.2.4.L150.B0,${AAC}"`),
  }
}

export function toRanges(tr: TimeRanges): Range[] {
  const rs: Range[] = []
  for (let i = 0; i < tr.length; i++) rs.push([tr.start(i), tr.end(i)])
  return rs
}

/** Range containing t (start - slack <= t <= end), or null. */
export function rangeAt(rs: Range[], t: number, slack = 0): Range | null {
  for (const r of rs) if (r[0] - slack <= t && t <= r[1]) return r
  return null
}

/**
  * Builds the MSE MIME codec string from the fMP4 init segment:
  * - H.264 (`avcC`): `video/mp4; codecs="avc1.PPCCLL,mp4a.40.2"`
  * - HEVC (`hvcC`, ISO/IEC 14496-15 Annex E.3): `video/mp4; codecs="hvc1.<space><profile>.<compatRevHex>.<L|H><level>.<constraints>,mp4a.40.2"`
  * Returns null when neither box (or its header bytes) has arrived yet.
  */
export function codecFromInit(b: Uint8Array): string | null {
  const avc = findTag(b, AVC)
  if (avc >= 0) {
    if (avc + 7 >= b.length) return null
    const hex = [b[avc + 5], b[avc + 6], b[avc + 7]].map((x) => x.toString(16).padStart(2, '0')).join('')
    return `video/mp4; codecs="avc1.${hex},${AAC}"`
  }

  const hvc = findTag(b, HVC)
  if (hvc >= 0) {
    if (hvc + 16 >= b.length) return null
    const byte1 = b[hvc + 5]
    const space = PROFILE_SPACE[(byte1 >> 6) & 0x3] ?? ''
    const tier = ((byte1 >> 5) & 0x1) ? 'H' : 'L'
    const profileIdc = byte1 & 0x1f
    const compat = ((b[hvc + 6] << 24) | (b[hvc + 7] << 16) | (b[hvc + 8] << 8) | b[hvc + 9]) >>> 0
    const compatHex = reverseBits32(compat).toString(16).toUpperCase()
    const levelIdc = b[hvc + 16]
    const constraints: number[] = []
    for (let j = 0; j < 6; j++) constraints.push(b[hvc + 10 + j])
    while (constraints.length > 0 && constraints[constraints.length - 1] === 0) constraints.pop()
    const cStr = constraints.map((x) => `.${x.toString(16).toUpperCase().padStart(2, '0')}`).join('')
    const sampleTag = findTag(b, HVC1) >= 0 ? 'hvc1' : findTag(b, HEV1) >= 0 ? 'hev1' : 'hvc1'
    return `video/mp4; codecs="${sampleTag}.${space}${profileIdc}.${compatHex}.${tier}${levelIdc}${cStr},${AAC}"`
  }

  return null
}

/** Parts of `rs` outside [t - back, t + ahead], as ranges to pass to SourceBuffer.remove. */
export function evictions(rs: Range[], t: number, back: number, ahead: number): Range[] {
  const lo = t - back
  const hi = t + ahead
  const out: Range[] = []
  for (const [a, b] of rs) {
    if (a < lo) out.push([a, Math.min(b, lo)])
    if (b > hi) out.push([Math.max(a, hi), b])
  }
  return out
}

/**
 * The next SourceBuffer append taken off the front of `queue` (mutated): whole chunks merged up to
 * `max` bytes, or the first `max` bytes of a larger chunk. Splitting anywhere is safe, MSE parses a
 * byte stream and a segment may span appends. Null when the queue is empty.
 */
export function takeAppend(queue: Uint8Array<ArrayBuffer>[], max: number): Uint8Array<ArrayBuffer> | null {
  const first = queue[0]
  if (first === undefined) return null
  if (first.length > max) {
    queue[0] = first.subarray(max)
    return first.subarray(0, max)
  }
  let bytes = 0
  let count = 0
  while (count < queue.length && bytes + queue[count].length <= max) bytes += queue[count++].length
  const parts = queue.splice(0, count)
  if (parts.length === 1) return parts[0]
  const out = new Uint8Array(bytes)
  let at = 0
  for (const c of parts) {
    out.set(c, at)
    at += c.length
  }
  return out
}
