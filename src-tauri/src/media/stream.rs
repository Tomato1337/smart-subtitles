use super::probe::Probe;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StreamCaps {
    pub vaapi_ok: bool,
    pub vaapi_tonemap_ok: bool,
    pub libplacebo_ok: bool,
    pub hevc8_ok: bool,
    pub hevc10_ok: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoMode {
    Copy,
    CopyHevc,
    Vaapi,
    VaapiPlacebo,
    VaapiTonemapCpu,
    X264,
}

fn is_8bit_420(pix_fmt: &str) -> bool {
    matches!(pix_fmt, "yuv420p" | "yuvj420p" | "nv12")
}

fn is_10bit_420(pix_fmt: &str) -> bool {
    matches!(pix_fmt, "yuv420p10le" | "p010le" | "yuv420p10be")
}

pub fn video_mode(p: &Probe, caps: StreamCaps) -> VideoMode {
    let v = &p.video;
    if v.codec == "h264" && is_8bit_420(&v.pix_fmt) && !v.hdr {
        return VideoMode::Copy;
    }
    if v.codec == "hevc" && !v.dv_no_base {
        if is_8bit_420(&v.pix_fmt) && !v.hdr && caps.hevc8_ok {
            return VideoMode::CopyHevc;
        }
        if (is_10bit_420(&v.pix_fmt) || is_8bit_420(&v.pix_fmt)) && caps.hevc10_ok {
            return VideoMode::CopyHevc;
        }
    }
    if caps.vaapi_ok {
        let needs_10bit_or_hdr = v.hdr || is_10bit_420(&v.pix_fmt);
        if !needs_10bit_or_hdr || caps.vaapi_tonemap_ok {
            VideoMode::Vaapi
        } else if caps.libplacebo_ok {
            VideoMode::VaapiPlacebo
        } else {
            VideoMode::VaapiTonemapCpu
        }
    } else {
        VideoMode::X264
    }
}

pub fn stream_args(url: &str, start: f64, audio_index: u32, p: &Probe, mode: VideoMode, vaapi_dev: &str) -> Vec<String> {
    let mut a: Vec<String> = vec!["-hide_banner".into(), "-loglevel".into(), "error".into()];
    // nv12 and yuv420p encoders reject odd target widths.
    let w = (p.video.width.min(1920) & !1).max(2);
    match mode {
        VideoMode::Vaapi => {
            a.extend(["-hwaccel", "vaapi", "-hwaccel_device", vaapi_dev, "-hwaccel_output_format", "vaapi"].map(String::from));
        }
        VideoMode::VaapiPlacebo | VideoMode::VaapiTonemapCpu => {
            a.extend([
                "-init_hw_device",
                &format!("vaapi=va:{vaapi_dev}"),
                "-filter_hw_device",
                "va",
                "-hwaccel",
                "vaapi",
                "-hwaccel_device",
                "va",
            ].map(String::from));
        }
        VideoMode::Copy | VideoMode::CopyHevc | VideoMode::X264 => {}
    }
    a.extend(["-copyts".into(), "-ss".into(), start.to_string()]);
    super::push_input(&mut a, url);
    a.extend(["-map".into(), format!("0:{}", p.video.index), "-map".into(), format!("0:{audio_index}")]);
    a.extend(["-c:a", "aac", "-b:a", "192k", "-ac", "2", "-sn", "-dn", "-map_metadata", "-1", "-map_chapters", "-1"].map(String::from));
    match mode {
        VideoMode::Copy => a.extend(["-c:v", "copy"].map(String::from)),
        VideoMode::CopyHevc => a.extend(["-c:v", "copy", "-tag:v", "hvc1"].map(String::from)),
        VideoMode::Vaapi => {
            let tm = if p.video.hdr { "tonemap_vaapi=format=nv12:t=bt709:m=bt709:p=bt709," } else { "" };
            a.extend([
                "-vf".into(),
                format!("{tm}scale_vaapi=w={w}:h=-2:format=nv12"),
                "-c:v".into(), "h264_vaapi".into(),
                "-b:v".into(), "8M".into(), "-maxrate".into(), "10M".into(), "-bufsize".into(), "16M".into(),
                "-g".into(), "48".into(),
            ]);
        }
        VideoMode::VaapiPlacebo => {
            let vf = if p.video.hdr {
                format!("libplacebo=w={w}:h=-2:downscaler=bilinear:upscaler=bilinear:dithering=none:deband=false:peak_detect=false:tonemapping=auto:colorspace=bt709:color_primaries=bt709:color_trc=bt709:format=nv12,hwupload")
            } else {
                format!("libplacebo=w={w}:h=-2:downscaler=bilinear:upscaler=bilinear:dithering=none:deband=false:format=nv12,hwupload")
            };
            a.extend([
                "-vf".into(),
                vf,
                "-c:v".into(), "h264_vaapi".into(),
                "-b:v".into(), "8M".into(), "-maxrate".into(), "10M".into(), "-bufsize".into(), "16M".into(),
                "-g".into(), "48".into(),
            ]);
        }
        VideoMode::VaapiTonemapCpu => {
            let vf = if p.video.hdr {
                format!("zscale=w={w}:h=-2:f=bilinear,zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=nv12,hwupload")
            } else {
                format!("scale={w}:-2:flags=fast_bilinear,format=nv12,hwupload")
            };
            a.extend([
                "-vf".into(),
                vf,
                "-c:v".into(), "h264_vaapi".into(),
                "-b:v".into(), "8M".into(), "-maxrate".into(), "10M".into(), "-bufsize".into(), "16M".into(),
                "-g".into(), "48".into(),
            ]);
        }
        VideoMode::X264 => {
            let vf = if p.video.hdr {
                format!("zscale=w={w}:h=-2:f=bilinear,zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p")
            } else {
                format!("scale={w}:-2,format=yuv420p")
            };
            a.extend([
                "-vf".into(),
                vf,
                "-c:v".into(), "libx264".into(), "-preset".into(), "veryfast".into(),
                "-crf".into(), "21".into(), "-g".into(), "48".into(),
            ]);
        }
    }
    a.extend(["-avoid_negative_ts", "disabled", "-f", "mp4", "-movflags", "frag_keyframe+empty_moov+default_base_moof+frag_discont", "pipe:1"].map(String::from));
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::probe::VideoInfo;

    fn probe(codec: &str, pix: &str, w: u32, hdr: bool) -> Probe {
        Probe {
            duration: 100.0,
            video: VideoInfo {
                index: 0,
                codec: codec.into(),
                pix_fmt: pix.into(),
                width: w,
                color_transfer: if hdr { "smpte2084".into() } else { "bt709".into() },
                hdr,
                dv_no_base: false,
            },
            audio: vec![],
        }
    }
    const TAIL: &str = "-c:a aac -b:a 192k -ac 2 -sn -dn -map_metadata -1 -map_chapters -1";
    const OUT: &str = "-avoid_negative_ts disabled -f mp4 -movflags frag_keyframe+empty_moov+default_base_moof+frag_discont pipe:1";

    #[test]
    fn mode_selection() {
        let full_vaapi = StreamCaps { vaapi_ok: true, vaapi_tonemap_ok: true, ..Default::default() };
        let no_vaapi = StreamCaps::default();
        assert_eq!(video_mode(&probe("h264", "yuv420p", 1920, false), full_vaapi), VideoMode::Copy);
        assert_eq!(video_mode(&probe("hevc", "yuv420p10le", 3840, true), full_vaapi), VideoMode::Vaapi);
        assert_eq!(video_mode(&probe("hevc", "yuv420p10le", 3840, true), no_vaapi), VideoMode::X264);
        assert_eq!(video_mode(&probe("h264", "yuv420p10le", 1920, false), full_vaapi), VideoMode::Vaapi);
    }

    #[test]
    fn hevc_hdr_passthrough_and_apple_silicon_fallbacks() {
        let hevc_caps = StreamCaps { vaapi_ok: true, vaapi_tonemap_ok: false, libplacebo_ok: true, hevc8_ok: true, hevc10_ok: true };
        // HDR10 / DV Profile 8.1 HEVC copies directly with hvc1 tag when WebView supports HEVC 10-bit.
        assert_eq!(video_mode(&probe("hevc", "yuv420p10le", 3832, true), hevc_caps), VideoMode::CopyHevc);
        assert_eq!(video_mode(&probe("hevc", "yuv420p", 1920, false), hevc_caps), VideoMode::CopyHevc);

        // DV Profile 5 (no HDR10 base layer) must tone-map via libplacebo rather than direct copy.
        let mut dv5 = probe("hevc", "yuv420p10le", 3840, true);
        dv5.video.dv_no_base = true;
        assert_eq!(video_mode(&dv5, hevc_caps), VideoMode::VaapiPlacebo);

        // When HEVC passthrough is unavailable and VAAPI lacks tonemap_vaapi (e.g. Apple Silicon), use libplacebo or CPU tonemap.
        let no_hevc_placebo = StreamCaps { vaapi_ok: true, vaapi_tonemap_ok: false, libplacebo_ok: true, hevc8_ok: false, hevc10_ok: false };
        assert_eq!(video_mode(&probe("hevc", "yuv420p10le", 3840, true), no_hevc_placebo), VideoMode::VaapiPlacebo);
        let no_hevc_cpu_tm = StreamCaps { vaapi_ok: true, vaapi_tonemap_ok: false, libplacebo_ok: false, hevc8_ok: false, hevc10_ok: false };
        assert_eq!(video_mode(&probe("hevc", "yuv420p10le", 3840, true), no_hevc_cpu_tm), VideoMode::VaapiTonemapCpu);
    }

    #[test]
    fn copy_args() {
        let p = probe("h264", "yuv420p", 1920, false);
        let s = stream_args("U", 898.898, 2, &p, VideoMode::Copy, "/dev/dri/renderD128").join(" ");
        assert_eq!(s, format!("-hide_banner -loglevel error -copyts -ss 898.898 -i U -map 0:0 -map 0:2 {TAIL} -c:v copy {OUT}"));
    }

    #[test]
    fn copy_hevc_args() {
        let p = probe("hevc", "yuv420p10le", 3832, true);
        let s = stream_args("U", 60.0, 3, &p, VideoMode::CopyHevc, "/dev/dri/renderD128").join(" ");
        assert_eq!(s, format!("-hide_banner -loglevel error -copyts -ss 60 -i U -map 0:0 -map 0:3 {TAIL} -c:v copy -tag:v hvc1 {OUT}"));
    }

    #[test]
    fn vaapi_hdr_args() {
        let p = probe("hevc", "yuv420p10le", 3840, true);
        let s = stream_args("U", 0.0, 1, &p, VideoMode::Vaapi, "/dev/dri/renderD128").join(" ");
        assert_eq!(s, format!(
            "-hide_banner -loglevel error -hwaccel vaapi -hwaccel_device /dev/dri/renderD128 -hwaccel_output_format vaapi -copyts -ss 0 -i U -map 0:0 -map 0:1 {TAIL} -vf tonemap_vaapi=format=nv12:t=bt709:m=bt709:p=bt709,scale_vaapi=w=1920:h=-2:format=nv12 -c:v h264_vaapi -b:v 8M -maxrate 10M -bufsize 16M -g 48 {OUT}"));
    }

    #[test]
    fn vaapi_placebo_hdr_args() {
        let p = probe("hevc", "yuv420p10le", 3840, true);
        let s = stream_args("U", 0.0, 1, &p, VideoMode::VaapiPlacebo, "/dev/dri/renderD128").join(" ");
        assert!(s.contains("-init_hw_device vaapi=va:/dev/dri/renderD128 -filter_hw_device va -hwaccel vaapi -hwaccel_device va"));
        assert!(s.contains("libplacebo=w=1920:h=-2:"));
        assert!(s.contains("tonemapping=auto:colorspace=bt709:color_primaries=bt709:color_trc=bt709:format=nv12,hwupload"));
        assert!(s.contains("-c:v h264_vaapi"));
    }

    #[test]
    fn x264_args_sdr_small() {
        let p = probe("mpeg4", "yuv420p", 1280, false);
        let s = stream_args("U", 5.0, 1, &p, VideoMode::X264, "d").join(" ");
        assert_eq!(s, format!("-hide_banner -loglevel error -copyts -ss 5 -i U -map 0:0 -map 0:1 {TAIL} -vf scale=1280:-2,format=yuv420p -c:v libx264 -preset veryfast -crf 21 -g 48 {OUT}"));
    }

    #[test]
    fn x264_args_hdr_tonemaps() {
        let p = probe("hevc", "yuv420p10le", 3840, true);
        let s = stream_args("U", 0.0, 1, &p, VideoMode::X264, "d").join(" ");
        assert!(s.contains("tonemap=hable"));
        assert!(s.contains("zscale=w=1920:h=-2"));
        assert!(s.contains("-c:v libx264"));
    }

    #[test]
    fn odd_widths_round_to_even_and_http_gets_protocol_whitelist() {
        let p_odd = probe("hevc", "yuv420p", 853, false);
        let x264 = stream_args("https://cdn.example/v.mkv", 0.0, 1, &p_odd, VideoMode::X264, "/dev/dri/renderD128").join(" ");
        assert!(x264.contains(&format!("-protocol_whitelist {} -i https://cdn.example/v.mkv", crate::media::REMOTE_PROTOCOL_WHITELIST)));
        assert!(x264.contains("-vf scale=852:-2,format=yuv420p"));

        let p_tiny = probe("hevc", "yuv420p10le", 1, true);
        let vaapi = stream_args("http://127.0.0.1:8095/s", 0.0, 1, &p_tiny, VideoMode::Vaapi, "/dev/dri/renderD128").join(" ");
        assert!(vaapi.contains("scale_vaapi=w=2:h=-2:format=nv12"));
        assert!(vaapi.contains(&format!("-protocol_whitelist {} -i http://127.0.0.1:8095/s", crate::media::REMOTE_PROTOCOL_WHITELIST)));
    }
}
