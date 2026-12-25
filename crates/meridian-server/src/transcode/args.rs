//! Picks the transcoding target and builds the `ffmpeg` command line (pure functions).

use meridian_db::MediaStreamRecord;
use serde::Serialize;

/// Segment length when the video is re-encoded (key frames are forced on the boundary).
const ENCODED_SEGMENT_SECS: f64 = 4.0;
/// Segment length when the video is copied, so that most sources have a key frame in each.
const COPIED_SEGMENT_SECS: f64 = 6.0;
/// Added to every output timestamp: B-frames would otherwise push the first ones below zero, and
/// `ffmpeg` would then shift only the runs that start at the beginning of the file.
pub const TIMESTAMP_BASE: f64 = 10.0;
/// Decoder frame threads multiply memory use, 4K pictures most of all; past four they barely
/// speed anything up.
const DECODER_THREADS: &str = "4";
/// x264 keeps getting faster up to about eight threads (1080p veryfast: 4 → 8 is 35% quicker)
/// and needs little memory for them.
const ENCODER_THREADS: std::ops::RangeInclusive<usize> = 4..=8;
/// Containers the transcoder opens. Leaves out playlist formats, which can point at other files.
const FORMATS: &str =
    "matroska,webm,mov,mp4,m4a,mpegts,mpeg,avi,asf,flv,ogg,rm,wtv,dv,hevc,h264,vc1,mpegvideo";

/// One output resolution with its video bitrates, best first.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Tier {
    pub height: u32,
    pub kbps: [u32; 3],
}

/// Offered output resolutions, largest first.
pub const TIERS: [Tier; 4] = [
    Tier {
        height: 2160,
        kbps: [40_000, 25_000, 16_000],
    },
    Tier {
        height: 1080,
        kbps: [12_000, 8_000, 5_000],
    },
    Tier {
        height: 720,
        kbps: [6_000, 4_000, 2_500],
    },
    Tier {
        height: 480,
        kbps: [2_500, 1_500, 800],
    },
];

/// How the source encodes brightness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hdr {
    Sdr,
    /// HDR10, HDR10+ or Dolby Vision with an HDR10 base layer.
    Pq,
    /// HLG, or Dolby Vision without a compatible base layer; only the CPU filter maps these.
    Other,
}

/// What the transcoder needs to know about a video stream.
#[derive(Debug, Clone)]
pub struct Video {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: Option<f32>,
    pub hdr: Hdr,
    pub interlaced: bool,
    /// Browsers decode this stream as it is, given support for the codec.
    plain: bool,
    dolby_only: bool,
}

impl Video {
    /// Reads the probed stream; `None` without usable dimensions.
    #[must_use]
    pub fn from_stream(stream: &MediaStreamRecord) -> Option<Self> {
        let width = u32::try_from(stream.width?).ok().filter(|w| *w >= 16)?;
        let height = u32::try_from(stream.height?).ok().filter(|h| *h >= 16)?;
        let dolby_only = stream.dv_profile == Some(5);
        let range = stream.dynamic_range.as_deref().unwrap_or_default();
        let hdr = if dolby_only {
            Hdr::Other
        } else {
            match stream.color_transfer.as_deref() {
                Some("smpte2084") => Hdr::Pq,
                Some("arib-std-b67") => Hdr::Other,
                _ if matches!(range, "DV" | "HLG") => Hdr::Other,
                _ if range.contains("HDR") => Hdr::Pq,
                _ => Hdr::Sdr,
            }
        };
        let pixels = stream.details.pixel_format.as_deref();
        let codec = stream.codec_name.to_ascii_lowercase();
        let plain = !stream.details.is_interlaced
            && pixels.is_none_or(|p| p.starts_with("yuv420p") || p.starts_with("yuvj420p"))
            && (codec != "h264" || stream.bit_depth.unwrap_or(8) == 8);
        Some(Self {
            codec,
            width,
            height,
            fps: stream.frame_rate.filter(|f| f.is_finite() && *f > 0.0),
            hdr,
            interlaced: stream.details.is_interlaced,
            plain,
            dolby_only,
        })
    }

    /// A plain HEVC film, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn sample(width: u32, height: u32, hdr: Hdr) -> Self {
        Self {
            codec: "hevc".into(),
            width,
            height,
            fps: Some(23.976),
            hdr,
            interlaced: false,
            plain: true,
            dolby_only: false,
        }
    }

    /// The video can go into the stream unchanged for a browser that decodes `accepted` codecs.
    #[must_use]
    pub fn can_copy(&self, accepted: &[String]) -> bool {
        self.plain
            && !self.dolby_only
            && matches!(self.codec.as_str(), "h264" | "hevc")
            && accepted.contains(&self.codec)
    }
}

/// Limits the viewer asked for; all empty means automatic.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Limits {
    pub height: Option<u32>,
    pub video_kbps: Option<u32>,
    pub max_fps: Option<u32>,
}

/// Output picture of a re-encode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Target {
    pub width: u32,
    pub height: u32,
    pub kbps: u32,
    /// Set when frames have to be dropped.
    pub fps: Option<u32>,
    frame_rate: f64,
}

impl Target {
    /// Fits the source into the wanted resolution without enlarging it. `source_kbps` keeps the
    /// output from growing far past a small source.
    #[must_use]
    pub fn new(video: &Video, limits: Limits, auto_height: u32, source_kbps: Option<u32>) -> Self {
        let box_height = limits.height.unwrap_or(auto_height).clamp(144, 2160);
        let box_width = box_height * 16 / 9;
        let scale = (f64::from(box_width) / f64::from(video.width))
            .min(f64::from(box_height) / f64::from(video.height))
            .min(1.0);
        let (width, height) = (even(video.width, scale), even(video.height, scale));

        let source_fps = f64::from(video.fps.unwrap_or(30.0));
        let fps = limits
            .max_fps
            .map(|fps| fps.clamp(10, 120))
            .filter(|fps| source_fps > f64::from(*fps) + 0.5);
        let frame_rate = fps.map_or(source_fps, f64::from);

        // Rate by what the picture really measures: a 3840x1600 film belongs to the 4K tier.
        let class = height.max(width * 9 / 16);
        let tier = TIERS
            .iter()
            .rev()
            .find(|tier| tier.height + 16 >= class)
            .unwrap_or(&TIERS[0]);
        let kbps = limits.video_kbps.unwrap_or_else(|| {
            let base = if frame_rate > 35.0 {
                tier.kbps[0]
            } else {
                tier.kbps[1]
            };
            source_kbps.map_or(base, |source| base.min(source.saturating_mul(2)))
        });
        Self {
            width,
            height,
            kbps: kbps.clamp(500, 60_000),
            fps,
            frame_rate,
        }
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Bounded by a 2160p box.
fn even(size: u32, scale: f64) -> u32 {
    let half = (f64::from(size) * scale / 2.0).round() as u32;
    (half * 2).max(2)
}

/// A picture subtitle (PGS, `VobSub`) drawn into the video; players get no such track otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Burn {
    /// Position of the track among the subtitle tracks.
    pub position: usize,
    /// The picture its coordinates refer to; `None` leaves it to `ffmpeg`.
    pub canvas: Option<(u32, u32)>,
}

impl Burn {
    /// The track with the stream index `wanted`, if that one consists of pictures.
    #[must_use]
    pub fn pick(streams: &[MediaStreamRecord], wanted: i32) -> Option<Self> {
        let mut tracks: Vec<_> = streams
            .iter()
            .filter(|s| s.stream_type == "subtitle")
            .collect();
        tracks.sort_by_key(|s| s.stream_index);
        let position = tracks.iter().position(|s| s.stream_index == wanted)?;
        let track = tracks[position];
        let size = |n: Option<i32>| n.and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0);
        let canvas = size(track.width).zip(size(track.height));
        let canvas = match track.codec_name.as_str() {
            // The size is often unknown, as it only comes with the first line. `ffmpeg` would then
            // take that of the video, but discs draw these for 1080p, 4K ones included.
            "hdmv_pgs_subtitle" => canvas.or(Some((1920, 1080))),
            "dvd_subtitle" | "dvb_subtitle" | "xsub" => canvas,
            _ => return None,
        };
        Some(Self { position, canvas })
    }
}

/// Where the source is read from.
#[derive(Debug, Clone)]
pub enum Input {
    Local(String),
    /// Meridian's own signed play address on the loopback interface.
    Http {
        url: String,
        user_agent: &'static str,
    },
}

/// H.264 encoder options this GPU accepted during detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct EncoderMode {
    /// The fixed-function encoder, the only one on many recent Intel GPUs.
    pub low_power: bool,
    /// Fixed quality instead of a bitrate, for drivers without rate control.
    pub constant_quality: bool,
}

/// The encoder modes to try, best first.
pub const ENCODER_MODES: [EncoderMode; 4] = [
    EncoderMode {
        low_power: false,
        constant_quality: false,
    },
    EncoderMode {
        low_power: true,
        constant_quality: false,
    },
    EncoderMode {
        low_power: false,
        constant_quality: true,
    },
    EncoderMode {
        low_power: true,
        constant_quality: true,
    },
];

/// A usable GPU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gpu {
    pub device: String,
    pub mode: EncoderMode,
}

/// How the video gets through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pipeline {
    /// Unchanged; only the audio is converted.
    Copy,
    /// On the GPU, with HDR mapped by the GPU (`gpu_tone`) or by the CPU.
    Gpu {
        gpu: Gpu,
        gpu_tone: bool,
    },
    Software,
}

impl Pipeline {
    /// The ways to convert `video`, best first; each next one needs less from the hardware.
    #[must_use]
    pub fn candidates(video: &Video, gpu: Option<&Gpu>) -> Vec<Self> {
        let mut out = Vec::with_capacity(3);
        if let Some(gpu) = gpu {
            // First what needs no help from the CPU; SDR has no second way.
            let tones: &[bool] = match video.hdr {
                Hdr::Sdr => &[true],
                Hdr::Pq => &[true, false],
                Hdr::Other => &[false],
            };
            out.extend(tones.iter().map(|&gpu_tone| Self::Gpu {
                gpu: gpu.clone(),
                gpu_tone,
            }));
        }
        out.push(Self::Software);
        out
    }

    #[must_use]
    pub const fn segment_secs(&self) -> f64 {
        if matches!(self, Self::Copy) {
            COPIED_SEGMENT_SECS
        } else {
            ENCODED_SEGMENT_SECS
        }
    }

    /// Short name for the API and the log.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::Gpu { gpu_tone: true, .. } => "gpu",
            Self::Gpu {
                gpu_tone: false, ..
            } => "gpu_cpu_tone",
            Self::Software => "software",
        }
    }
}

/// One `ffmpeg` run.
#[derive(Debug)]
pub struct Run<'a> {
    pub input: &'a Input,
    pub video: &'a Video,
    pub target: &'a Target,
    pub pipeline: &'a Pipeline,
    /// Position of the audio track among the audio tracks.
    pub audio: Option<usize>,
    pub burn: Option<Burn>,
    /// Number of the first segment and the source position it starts at, in seconds.
    pub first_segment: u32,
    pub start_secs: f64,
    pub segment_secs: f64,
    pub dir: &'a str,
    /// Prefix of the files this run writes, apart from those of other runs in the same folder.
    pub tag: &'a str,
}

/// The `ffmpeg` arguments for `run`.
#[must_use]
pub fn build(run: &Run<'_>) -> Vec<String> {
    let mut a = Args::default();
    a.add("-nostdin -hide_banner -loglevel error -probesize 10000000 -analyzeduration 5000000");
    a.add("-format_whitelist").push(FORMATS);
    if let Pipeline::Gpu { gpu, .. } = run.pipeline {
        a.add("-init_hw_device")
            .push(format!("vaapi=gpu:{}", gpu.device));
        a.add("-hwaccel vaapi -hwaccel_device gpu -hwaccel_output_format vaapi");
        a.add("-filter_hw_device gpu");
    }
    // On the GPU as well: every decoder thread holds pictures, and `ffmpeg` makes one per core.
    a.add("-threads").push(DECODER_THREADS);
    if matches!(run.pipeline, Pipeline::Copy) {
        // Start at the key frame before the position, with the audio from the same place.
        a.add("-noaccurate_seek");
    }
    if let Some((width, height)) = run.burn.and_then(|burn| burn.canvas) {
        a.add("-canvas_size").push(format!("{width}x{height}"));
    }
    if run.start_secs > 0.0 {
        a.add("-ss").push(format!("{:.3}", run.start_secs));
    }
    match run.input {
        Input::Local(path) => {
            a.add("-protocol_whitelist file -i")
                .push(format!("file:{path}"));
        }
        Input::Http { url, user_agent } => {
            a.add("-protocol_whitelist http,https,httpproxy,tcp,tls -rw_timeout 20000000");
            a.add("-reconnect 1 -reconnect_streamed 1 -reconnect_on_network_error 1");
            a.add("-reconnect_delay_max 5 -user_agent")
                .push(*user_agent);
            a.add("-i").push(url.as_str());
        }
    }
    if let Some(burn) = run.burn {
        a.add("-filter_complex").push(burned(run, burn));
        a.add("-map [v]");
    } else {
        a.add("-map 0:V:0");
    }
    if let Some(audio) = run.audio {
        a.add("-map").push(format!("0:a:{audio}"));
        a.add("-c:a aac -ac 2 -ar 48000 -b:a 192k -af aresample=async=1");
    }
    a.add("-sn -dn -map_metadata -1 -map_chapters -1");
    video_args(&mut a, run);

    let offset = run.start_secs + TIMESTAMP_BASE;
    a.add("-output_ts_offset").push(format!("{offset:.3}"));
    a.add("-muxdelay 0 -muxpreload 0 -max_muxing_queue_size 2048 -f hls -hls_time")
        .push(run.segment_secs.to_string());
    a.add("-hls_segment_type mpegts -hls_flags temp_file -hls_list_size 2 -start_number")
        .push(run.first_segment.to_string());
    a.add("-hls_segment_filename")
        .push(format!("{}/{}%d.ts", run.dir, run.tag));
    a.push(format!("{}/{}run.m3u8", run.dir, run.tag));
    a.0
}

fn video_args(a: &mut Args, run: &Run<'_>) {
    let target = run.target;
    let segment = run.segment_secs;
    if matches!(run.pipeline, Pipeline::Copy) {
        a.add("-c:v copy");
        return;
    }
    if run.burn.is_none() {
        a.add("-vf").push(filters(run));
    }
    let rate = format!("{}k", target.kbps);
    let buffer = format!("{}k", target.kbps * 2);
    match run.pipeline {
        Pipeline::Gpu { gpu, .. } => {
            a.add("-c:v h264_vaapi -profile:v high");
            if gpu.mode.low_power {
                a.add("-low_power 1");
            }
            if gpu.mode.constant_quality {
                a.add("-rc_mode CQP -qp 24");
            } else {
                a.add("-rc_mode VBR -b:v").push(rate.as_str());
                a.add("-maxrate").push(rate).add("-bufsize").push(buffer);
            }
        }
        Pipeline::Software | Pipeline::Copy => {
            let preset = if target.height > 1080 {
                "superfast"
            } else {
                "veryfast"
            };
            a.add("-c:v libx264 -preset").push(preset);
            let cores = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
            let threads = cores.clamp(*ENCODER_THREADS.start(), *ENCODER_THREADS.end());
            a.add("-threads").push(threads.to_string());
            a.add("-profile:v high -crf 22 -sc_threshold 0 -forced-idr 1");
            a.add("-maxrate").push(rate).add("-bufsize").push(buffer);
        }
    }
    a.add("-g")
        .push(format!("{:.0}", (target.frame_rate * segment).ceil()));
    a.add("-force_key_frames")
        .push(format!("expr:gte(t,n_forced*{segment})"));
}

/// The filters with a subtitle on top, after HDR was mapped so that it keeps its brightness. All of
/// its canvas goes inside the picture: a film without black bars would otherwise lose lines that
/// stood on them. The GPU does the scaling and blending itself; only the subtitle is uploaded.
fn burned(run: &Run<'_>, burn: Burn) -> String {
    let main = filters(run);
    let position = burn.position;
    let (subtitle, overlay) = if matches!(run.pipeline, Pipeline::Gpu { .. }) {
        (
            "format=bgra,hwupload".to_owned(),
            "overlay_vaapi=w='min(W,H*overlay_iw/overlay_ih)':h='min(H,W*overlay_ih/overlay_iw)'",
        )
    } else {
        let Target { width, height, .. } = run.target;
        (
            format!("scale={width}:{height}:force_original_aspect_ratio=decrease"),
            "overlay=format=yuv420",
        )
    };
    format!(
        "[0:V:0]{main}[main];[0:s:{position}]{subtitle}[sub];\
         [main][sub]{overlay}:x=(W-w)/2:y=(H-h)/2:eof_action=pass[v]"
    )
}

fn filters(run: &Run<'_>) -> String {
    // Output tagged and encoded as ordinary BT.709 video.
    const CPU_TONE: &str = "tonemapx=tonemap=bt2390:desat=0:peak=100:t=bt709:m=bt709:p=bt709:r=tv";
    let Target { width, height, .. } = *run.target;
    let resize = width != run.video.width || height != run.video.height;
    let hdr = run.video.hdr != Hdr::Sdr;
    let mut chain: Vec<String> = Vec::new();
    let gpu_tone = match run.pipeline {
        Pipeline::Gpu { gpu_tone, .. } => Some(*gpu_tone),
        _ => None,
    };
    if gpu_tone.is_some() {
        // Frames the GPU could not decode are uploaded; the others pass through.
        chain.push("format=nv12|p010|vaapi".into());
        chain.push("hwupload".into());
    }
    if run.video.interlaced {
        chain.push(if gpu_tone.is_some() {
            "deinterlace_vaapi=auto=1".into()
        } else {
            "yadif=deint=interlaced".into()
        });
    }
    if let Some(fps) = run.target.fps {
        chain.push(format!("fps={fps}"));
    }
    if let Some(gpu_tone) = gpu_tone {
        let format = if hdr { "p010" } else { "nv12" };
        chain.push(format!("scale_vaapi=w={width}:h={height}:format={format}"));
        if hdr && gpu_tone {
            chain.push("tonemap_vaapi=format=nv12:p=bt709:t=bt709:m=bt709".into());
        } else if hdr {
            chain.push("hwdownload".into());
            // VAAPI surfaces download as P010; `tonemapx` DV reshaping then needs planar 10-bit.
            chain.push("format=p010le".into());
            chain.push("format=yuv420p10le".into());
            chain.push(format!("{CPU_TONE}:format=nv12"));
            chain.push("hwupload".into());
        }
    } else {
        if resize {
            chain.push(format!("scale={width}:{height}:flags=bicubic"));
        }
        if hdr {
            chain.push(format!("{CPU_TONE}:format=yuv420p"));
        } else {
            chain.push("format=yuv420p".into());
        }
    }
    chain.join(",")
}

/// Arguments that encode a short test picture on `device`.
#[must_use]
pub fn encoder_test(device: &str, mode: EncoderMode) -> Vec<String> {
    let mut a = Args::default();
    a.add("-nostdin -hide_banner -loglevel verbose -init_hw_device")
        .push(format!("vaapi=gpu:{device}"));
    a.add("-filter_hw_device gpu -f lavfi -i testsrc2=s=640x360:r=30:d=0.4");
    a.add("-vf format=nv12,hwupload -c:v h264_vaapi -profile:v high");
    if mode.low_power {
        a.add("-low_power 1");
    }
    if mode.constant_quality {
        a.add("-rc_mode CQP -qp 24");
    } else {
        a.add("-rc_mode VBR -b:v 2000k -maxrate 2000k -bufsize 4000k");
    }
    a.add("-f null -");
    a.0
}

#[derive(Default)]
struct Args(Vec<String>);

impl Args {
    /// Appends space-separated words.
    fn add(&mut self, words: &str) -> &mut Self {
        self.0.extend(words.split(' ').map(str::to_owned));
        self
    }

    /// Appends one argument as it is.
    fn push(&mut self, arg: impl Into<String>) -> &mut Self {
        self.0.push(arg.into());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(width: u32, height: u32, hdr: Hdr) -> Video {
        Video::sample(width, height, hdr)
    }

    fn gpu() -> Gpu {
        Gpu {
            device: "/dev/dri/renderD128".into(),
            mode: ENCODER_MODES[1],
        }
    }

    fn vf(video: &Video, pipeline: &Pipeline, limits: Limits) -> String {
        let target = Target::new(video, limits, 1080, None);
        filters(&Run {
            input: &Input::Local("/media/a.mkv".into()),
            video,
            target: &target,
            pipeline,
            audio: Some(0),
            burn: None,
            first_segment: 0,
            start_secs: 0.0,
            segment_secs: 4.0,
            dir: "/tmp/x",
            tag: "",
        })
    }

    #[test]
    fn fits_wide_films_into_the_box_and_rates_them_by_width() {
        let film = video(3840, 1600, Hdr::Pq);
        let full = Target::new(
            &film,
            Limits {
                height: Some(2160),
                ..Limits::default()
            },
            1080,
            None,
        );
        assert_eq!((full.width, full.height, full.kbps), (3840, 1600, 25_000));
        let auto = Target::new(&film, Limits::default(), 1080, None);
        assert_eq!((auto.width, auto.height, auto.kbps), (1920, 800, 8_000));
    }

    #[test]
    fn never_enlarges_and_keeps_small_sources_small() {
        let small = video(852, 479, Hdr::Sdr);
        let target = Target::new(&small, Limits::default(), 1080, Some(700));
        assert_eq!((target.width, target.height), (852, 480));
        assert_eq!(target.kbps, 1_400);
        assert_eq!(target.fps, None);
    }

    #[test]
    fn drops_frames_only_above_the_limit() {
        let mut fast = video(1920, 1080, Hdr::Sdr);
        fast.fps = Some(59.94);
        let limit = |fps| Limits {
            max_fps: Some(fps),
            ..Limits::default()
        };
        assert_eq!(Target::new(&fast, limit(60), 1080, None).fps, None);
        let half = Target::new(&fast, limit(30), 1080, None);
        assert_eq!((half.fps, half.kbps), (Some(30), 8_000));
        assert_eq!(
            Target::new(&fast, Limits::default(), 1080, None).kbps,
            12_000
        );
    }

    #[test]
    fn tone_maps_on_the_gpu_first_then_on_the_cpu() {
        let film = video(3840, 2160, Hdr::Pq);
        let all = Pipeline::candidates(&film, Some(&gpu()));
        assert_eq!(
            all.iter().map(Pipeline::name).collect::<Vec<_>>(),
            ["gpu", "gpu_cpu_tone", "software"]
        );
        let on_gpu = vf(&film, &all[0], Limits::default());
        assert!(on_gpu.contains("tonemap_vaapi") && !on_gpu.contains("hwdownload"));
        let mixed = vf(&film, &all[1], Limits::default());
        assert!(mixed.contains("hwdownload,format=p010le,format=yuv420p10le,tonemapx="));
        assert!(mixed.ends_with("format=nv12,hwupload"));
        let software = vf(&film, &all[2], Limits::default());
        assert!(software.starts_with("scale=1920:1080") && software.contains("tonemapx"));

        let hlg = Pipeline::candidates(&video(3840, 2160, Hdr::Other), Some(&gpu()));
        assert_eq!(hlg[0].name(), "gpu_cpu_tone");
    }

    #[test]
    fn sdr_is_not_tone_mapped() {
        let film = video(1920, 1080, Hdr::Sdr);
        for pipeline in Pipeline::candidates(&film, Some(&gpu())) {
            assert!(!vf(&film, &pipeline, Limits::default()).contains("tonemap"));
        }
        assert_eq!(
            vf(&film, &Pipeline::Software, Limits::default()),
            "format=yuv420p"
        );
    }

    #[test]
    fn copies_only_what_the_browser_accepts() {
        let film = video(1920, 1080, Hdr::Sdr);
        assert!(film.can_copy(&["h264".into(), "hevc".into()]));
        assert!(!film.can_copy(&["h264".into()]));
        let mut dolby = film.clone();
        dolby.dolby_only = true;
        assert!(!dolby.can_copy(&["hevc".into()]));
        let mut mpeg2 = film;
        mpeg2.codec = "mpeg2video".into();
        assert!(!mpeg2.can_copy(&["mpeg2video".into()]));
    }

    #[test]
    fn seeks_before_opening_and_shifts_timestamps_back() {
        let film = video(1920, 1080, Hdr::Sdr);
        let target = Target::new(&film, Limits::default(), 1080, None);
        let args = build(&Run {
            input: &Input::Local("/media/-odd name.mkv".into()),
            video: &film,
            target: &target,
            pipeline: &Pipeline::Software,
            audio: Some(1),
            burn: None,
            first_segment: 15,
            start_secs: 60.0,
            segment_secs: 4.0,
            dir: "/tmp/x",
            tag: "",
        });
        let at = |name: &str| args.iter().position(|a| a == name).unwrap();
        assert!(at("-ss") < at("-i"));
        assert_eq!(args[at("-i") + 1], "file:/media/-odd name.mkv");
        assert_eq!(args[at("-output_ts_offset") + 1], "70.000");
        assert_eq!(args[at("-start_number") + 1], "15");
        assert!(args.iter().any(|a| a == "0:a:1"));
    }

    fn subtitle(index: i32, codec: &str, size: Option<(i32, i32)>) -> MediaStreamRecord {
        MediaStreamRecord {
            id: uuid::Uuid::nil(),
            media_file_id: uuid::Uuid::nil(),
            stream_index: index,
            stream_type: "subtitle".to_owned(),
            codec_name: codec.to_owned(),
            codec_profile: None,
            language: None,
            title: None,
            width: size.map(|s| s.0),
            height: size.map(|s| s.1),
            frame_rate: None,
            bit_depth: None,
            color_transfer: None,
            dynamic_range: None,
            dv_profile: None,
            channels: None,
            channel_layout: None,
            is_default: false,
            is_forced: false,
            is_text_subtitle: false,
            details: meridian_db::StreamDetails::default(),
        }
    }

    #[test]
    fn burns_only_picture_subtitles_and_knows_their_canvas() {
        let streams = [
            subtitle(5, "hdmv_pgs_subtitle", None),
            subtitle(3, "subrip", None),
            subtitle(4, "dvd_subtitle", Some((720, 576))),
            subtitle(6, "hdmv_pgs_subtitle", Some((0, 0))),
        ];
        let burn = |position, canvas| Some(Burn { position, canvas });
        assert_eq!(Burn::pick(&streams, 3), None);
        assert_eq!(Burn::pick(&streams, 4), burn(1, Some((720, 576))));
        assert_eq!(Burn::pick(&streams, 5), burn(2, Some((1920, 1080))));
        assert_eq!(Burn::pick(&streams, 6), burn(3, Some((1920, 1080))));
        assert_eq!(Burn::pick(&streams, 9), None);
    }

    #[test]
    fn draws_the_subtitle_on_the_gpu_after_tone_mapping() {
        let film = video(3840, 1600, Hdr::Pq);
        let target = Target::new(&film, Limits::default(), 1080, None);
        let args = |pipeline: &Pipeline, burn| {
            build(&Run {
                input: &Input::Local("/media/a.mkv".into()),
                video: &film,
                target: &target,
                pipeline,
                audio: Some(0),
                burn,
                first_segment: 0,
                start_secs: 60.0,
                segment_secs: 4.0,
                dir: "/tmp/x",
                tag: "",
            })
        };
        let burn = Some(Burn {
            position: 2,
            canvas: Some((1920, 1080)),
        });
        let all = Pipeline::candidates(&film, Some(&gpu()));
        let on_gpu = args(&all[0], burn);
        let at = |name: &str| on_gpu.iter().position(|a| a == name).unwrap();
        assert!(at("-canvas_size") < at("-i"));
        assert_eq!(on_gpu[at("-canvas_size") + 1], "1920x1080");
        assert_eq!(on_gpu[at("-map") + 1], "[v]");
        assert!(!on_gpu.iter().any(|a| a == "-vf" || a == "0:V:0"));
        let graph = &on_gpu[at("-filter_complex") + 1];
        assert!(!graph.contains("hwdownload") && !graph.contains("scale="));
        assert!(
            graph.contains(
                "m=bt709[main];[0:s:2]format=bgra,hwupload[sub];[main][sub]overlay_vaapi="
            )
        );
        assert!(graph.ends_with("[v]"));

        let software = args(&Pipeline::Software, burn);
        let graph = software.iter().find(|a| a.contains("[sub]")).unwrap();
        assert!(graph.contains("scale=1920:800:force_original_aspect_ratio=decrease[sub]"));
        assert!(graph.contains("overlay=") && !graph.contains("vaapi"));

        let plain = args(&all[0], None);
        assert!(plain.iter().any(|a| a == "-vf") && !plain.iter().any(|a| a.contains("[v]")));
    }
}
