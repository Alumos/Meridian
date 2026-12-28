//! Text subtitle tracks of a Matroska file, read through small byte ranges.
//!
//! The file head gives the `SeekHead`, which points at `Info`, `Tracks` and `Cues`. When the
//! muxer indexed the subtitle track (mkvmerge does by default), each `CuePoint` locates one
//! subtitle block, so the whole track comes out of one small read per cue instead of the
//! whole file. Pure parsing only; the caller does the reads.

use std::fmt::Write as _;
use std::io::Read as _;

use bytes::Bytes;

/// Bytes read from the start of the file to find the `SeekHead`, `Info` and `Tracks`.
pub const HEAD_BYTES: u64 = 256 * 1024;
/// Bytes read at a cue position; a larger block is read again at its full size.
pub const BLOCK_WINDOW: u64 = 2048;
/// A cue's relative position counts from the cluster's data, which starts after the
/// cluster's 4-byte ID and 1–8 byte size; the block is searched within this skew.
const MAX_SKEW: usize = 16;

const ID_EBML: u64 = 0x1A45_DFA3;
const ID_SEGMENT: u64 = 0x1853_8067;
const ID_SEEK_HEAD: u64 = 0x114D_9B74;
const ID_SEEK: u64 = 0x4DBB;
const ID_SEEK_ID: u64 = 0x53AB;
const ID_SEEK_POSITION: u64 = 0x53AC;
const ID_INFO: u64 = 0x1549_A966;
const ID_TIMESTAMP_SCALE: u64 = 0x2A_D7B1;
const ID_TRACKS: u64 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u64 = 0xAE;
const ID_TRACK_NUMBER: u64 = 0xD7;
const ID_TRACK_TYPE: u64 = 0x83;
const ID_CODEC_ID: u64 = 0x86;
const ID_CODEC_PRIVATE: u64 = 0x63A2;
const ID_NAME: u64 = 0x536E;
const ID_LANGUAGE: u64 = 0x22_B59C;
const ID_LANGUAGE_BCP47: u64 = 0x22_B59D;
const ID_FLAG_FORCED: u64 = 0x55AA;
const ID_CONTENT_ENCODINGS: u64 = 0x6D80;
const ID_CONTENT_ENCODING: u64 = 0x6240;
const ID_CONTENT_COMPRESSION: u64 = 0x5034;
const ID_CONTENT_COMP_ALGO: u64 = 0x4254;
const ID_CONTENT_COMP_SETTINGS: u64 = 0x4255;
const ID_CONTENT_ENCRYPTION: u64 = 0x5035;
const ID_CUES: u64 = 0x1C53_BB6B;
const ID_CUE_POINT: u64 = 0xBB;
const ID_CUE_TIME: u64 = 0xB3;
const ID_CUE_TRACK_POSITIONS: u64 = 0xB7;
const ID_CUE_TRACK: u64 = 0xF7;
const ID_CUE_CLUSTER_POSITION: u64 = 0xF1;
const ID_CUE_RELATIVE_POSITION: u64 = 0xF0;
const ID_CUE_DURATION: u64 = 0xB2;
const ID_CLUSTER: u64 = 0x1F43_B675;
const ID_ATTACHMENTS: u64 = 0x1941_A469;
const ID_CHAPTERS: u64 = 0x1043_A770;
const ID_TAGS: u64 = 0x1254_C367;
const ID_CRC32: u64 = 0xBF;
const ID_VOID: u8 = 0xEC;
const ID_VOID_ELEMENT: u64 = ID_VOID as u64;
const ID_BLOCK_GROUP: u64 = 0xA0;
const ID_BLOCK: u64 = 0xA1;
const ID_BLOCK_DURATION: u64 = 0x9B;
const ID_SIMPLE_BLOCK: u64 = 0xA3;

const TRACK_TYPE_SUBTITLE: u64 = 17;
const DEFAULT_TIMESTAMP_SCALE: u64 = 1_000_000;

/// Why a file's text subtitles cannot be read this way.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MkvError {
    #[error("不是 Matroska 文件")]
    NotMatroska,
    #[error("文件头里找不到字幕轨信息")]
    NoTracks,
    #[error("文件没有索引（Cues），无法单独读取字幕")]
    NoCues,
    #[error("Matroska 结构损坏")]
    Malformed,
}

/// Reads an EBML variable-length integer; with `marker` the length marker bit is kept
/// (element IDs), without it the value is returned (sizes). `None` past the end.
fn vint(buf: &[u8], pos: usize, marker: bool) -> Option<(u64, usize)> {
    let first = *buf.get(pos)?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return None;
    }
    let bytes = buf.get(pos..pos + len)?;
    let mut value = if marker {
        u64::from(first)
    } else {
        u64::from(first) & ((1_u64 << (8 - len)) - 1)
    };
    for b in &bytes[1..] {
        value = (value << 8) | u64::from(*b);
    }
    Some((value, len))
}

/// One element header: ID, data offset and data size (`None` when the size is unknown).
#[derive(Debug, Clone, Copy)]
struct Header {
    id: u64,
    data: usize,
    size: Option<u64>,
}

fn header(buf: &[u8], pos: usize) -> Option<Header> {
    let (id, id_len) = vint(buf, pos, true)?;
    let (size, size_len) = vint(buf, pos + id_len, false)?;
    let unknown = size == (1_u64 << (7 * size_len)) - 1;
    Some(Header {
        id,
        data: pos + id_len + size_len,
        size: (!unknown).then_some(size),
    })
}

/// Children of a master element whose data is `buf[start..end]`, stopping at the end of
/// the buffer or the first truncated child.
fn children(buf: &[u8], start: usize, end: usize) -> impl Iterator<Item = (u64, &[u8])> {
    let end = end.min(buf.len());
    let mut pos = start;
    std::iter::from_fn(move || {
        if pos >= end {
            return None;
        }
        let h = header(buf, pos)?;
        let size = usize::try_from(h.size?).ok()?;
        let data = buf.get(h.data..h.data.checked_add(size)?)?;
        pos = h.data + size;
        Some((h.id, data))
    })
}

/// Attachments up to this size are cheap enough to read past.
const SMALL_ATTACHMENTS: u64 = 1024 * 1024;

/// Turns large attachments (embedded fonts, mostly) into filler, so that `ffprobe` jumps over
/// them instead of reading them whole. Nothing moves: only the element's header changes.
///
/// `bytes` lie at `at` in the file. `next` is where the next element starts: at first the start
/// of the file, later wherever a read jumped to, and `None` once the pictures begin.
pub(crate) fn hide_large_attachments(bytes: Bytes, at: u64, next: &mut Option<u64>) -> Bytes {
    let mut hidden: Option<Vec<u8>> = None;
    while let Some(pos) = next
        .and_then(|next| next.checked_sub(at))
        .and_then(|pos| usize::try_from(pos).ok())
        .filter(|pos| *pos < bytes.len())
    {
        // A header cut in two by the end of `bytes` ends the search as well.
        *next = header(&bytes, pos).and_then(|h| {
            let data = at + h.data as u64;
            match h.id {
                ID_SEGMENT => return Some(data),
                ID_ATTACHMENTS => {
                    let size = h.size.filter(|size| *size > SMALL_ATTACHMENTS);
                    if let Some(size) = size {
                        // One byte of ID, then as long a size as the old header has room for.
                        let room = h.data - pos - 1;
                        let digits = room.min(8);
                        let filler = size + (room - digits) as u64;
                        let marked = (1_u64 << (7 * digits)) | filler;
                        let header = &mut hidden.get_or_insert_with(|| bytes.to_vec())[pos..];
                        header[0] = ID_VOID;
                        header[1..=digits].copy_from_slice(&marked.to_be_bytes()[8 - digits..]);
                    }
                }
                ID_EBML | ID_SEEK_HEAD | ID_INFO | ID_TRACKS | ID_CUES | ID_CHAPTERS | ID_TAGS
                | ID_CRC32 | ID_VOID_ELEMENT => {}
                _ => return None,
            }
            data.checked_add(h.size?)
        });
    }
    hidden.map_or(bytes, Bytes::from)
}

fn uint(data: &[u8]) -> u64 {
    data.iter()
        .take(8)
        .fold(0, |acc, b| (acc << 8) | u64::from(*b))
}

fn text(data: &[u8]) -> String {
    String::from_utf8_lossy(data)
        .trim_end_matches('\0')
        .trim()
        .to_owned()
}

/// Where the parts of the file needed for subtitles are, as absolute byte offsets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Layout {
    /// Start of the segment's data; every position inside the segment counts from here.
    pub segment_data: u64,
    pub info: Option<u64>,
    pub tracks: Option<u64>,
    pub cues: Option<u64>,
}

/// Finds the segment and its `SeekHead` in the first [`HEAD_BYTES`] of the file.
///
/// # Errors
/// [`MkvError::NotMatroska`] when the head is not an EBML/Matroska file.
pub fn parse_layout(head: &[u8]) -> Result<Layout, MkvError> {
    let ebml = header(head, 0)
        .filter(|h| h.id == ID_EBML)
        .ok_or(MkvError::NotMatroska)?;
    let ebml_size = usize::try_from(ebml.size.ok_or(MkvError::NotMatroska)?)
        .map_err(|_| MkvError::NotMatroska)?;
    let segment = header(head, ebml.data + ebml_size)
        .filter(|h| h.id == ID_SEGMENT)
        .ok_or(MkvError::NotMatroska)?;
    let seg = segment.data;
    let mut layout = Layout {
        segment_data: seg as u64,
        ..Layout::default()
    };
    let mut pos = seg;
    // Top-level elements up to the first cluster; an unknown-size element ends the walk.
    while let Some(h) = header(head, pos) {
        let at = Some(pos as u64);
        match h.id {
            ID_SEEK_HEAD => {
                let end = h.size.map_or(head.len(), |s| {
                    h.data
                        .saturating_add(usize::try_from(s).unwrap_or(usize::MAX))
                });
                for (id, seek) in children(head, h.data, end) {
                    if id != ID_SEEK {
                        continue;
                    }
                    let (mut target, mut position) = (None, None);
                    for (cid, data) in children(seek, 0, seek.len()) {
                        match cid {
                            ID_SEEK_ID => target = Some(uint(data)),
                            ID_SEEK_POSITION => position = Some(uint(data) + seg as u64),
                            _ => {}
                        }
                    }
                    match target {
                        Some(ID_INFO) => layout.info = layout.info.or(position),
                        Some(ID_TRACKS) => layout.tracks = layout.tracks.or(position),
                        Some(ID_CUES) => layout.cues = layout.cues.or(position),
                        _ => {}
                    }
                }
            }
            ID_INFO => layout.info = layout.info.or(at),
            ID_TRACKS => layout.tracks = layout.tracks.or(at),
            ID_CUES => layout.cues = layout.cues.or(at),
            ID_CLUSTER => break,
            _ => {}
        }
        let Some(size) = h.size else { break };
        pos = h
            .data
            .saturating_add(usize::try_from(size).unwrap_or(usize::MAX));
    }
    Ok(layout)
}

/// Header length and data size of the element starting `buf`, to know how much to read.
#[must_use]
pub fn element_extent(buf: &[u8]) -> Option<(u64, u64)> {
    let h = header(buf, 0)?;
    Some((h.data as u64, h.size?))
}

/// Data of the element starting `buf` when it has `id` and is fully inside `buf`.
fn element_data(buf: &[u8], id: u64) -> Option<&[u8]> {
    let h = header(buf, 0).filter(|h| h.id == id)?;
    buf.get(h.data..h.data + usize::try_from(h.size?).ok()?)
}

/// `TimestampScale` (nanoseconds per tick) from the `Info` element starting `buf`.
#[must_use]
pub fn timestamp_scale(info: &[u8]) -> u64 {
    element_data(info, ID_INFO)
        .and_then(|data| {
            children(data, 0, data.len())
                .find(|(id, _)| *id == ID_TIMESTAMP_SCALE)
                .map(|(_, d)| uint(d))
        })
        .filter(|s| *s > 0)
        .unwrap_or(DEFAULT_TIMESTAMP_SCALE)
}

/// Text subtitle formats that can be read block by block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextCodec {
    /// `S_TEXT/UTF8`: `SubRip` cue text.
    Srt,
    /// `S_TEXT/ASS`, or `S_TEXT/SSA` written out as ASS.
    Ass,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Compression {
    None,
    Zlib,
    /// Bytes stripped from the start of every frame.
    HeaderStripping(Vec<u8>),
}

/// A text subtitle track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextTrack {
    pub number: u64,
    /// Place of the track among all tracks, which is its stream index in `ffprobe`.
    pub position: usize,
    codec: TextCodec,
    /// ISO 639-2 (`eng`) or BCP 47 (`en-US`) language, when tagged.
    pub language: Option<String>,
    pub name: Option<String>,
    pub forced: bool,
    /// ASS header (`[Script Info]` … `[Events]` `Format:`), empty for `SubRip`.
    pub header: String,
    compression: Compression,
}

/// Text subtitle tracks in the `Tracks` element starting `buf`. Encrypted tracks and
/// compression other than zlib or header stripping are left out.
#[must_use]
pub fn text_tracks(tracks: &[u8]) -> Vec<TextTrack> {
    let Some(data) = element_data(tracks, ID_TRACKS) else {
        return Vec::new();
    };
    children(data, 0, data.len())
        .filter(|(id, _)| *id == ID_TRACK_ENTRY)
        .enumerate()
        .filter_map(|(position, (_, entry))| track_entry(entry, position))
        .collect()
}

fn track_entry(entry: &[u8], position: usize) -> Option<TextTrack> {
    let (mut number, mut kind, mut codec_id) = (0, 0, String::new());
    let (mut private, mut name, mut language, mut bcp47) = (Vec::new(), None, None, None);
    let mut forced = false;
    let mut compression = Compression::None;
    for (id, data) in children(entry, 0, entry.len()) {
        match id {
            ID_TRACK_NUMBER => number = uint(data),
            ID_TRACK_TYPE => kind = uint(data),
            ID_CODEC_ID => codec_id = text(data),
            ID_CODEC_PRIVATE => private = data.to_vec(),
            ID_NAME => name = Some(text(data)).filter(|s| !s.is_empty()),
            ID_LANGUAGE => language = Some(text(data)).filter(|s| !s.is_empty()),
            ID_LANGUAGE_BCP47 => bcp47 = Some(text(data)).filter(|s| !s.is_empty()),
            ID_FLAG_FORCED => forced = uint(data) == 1,
            ID_CONTENT_ENCODINGS => compression = content_encoding(data)?,
            _ => {}
        }
    }
    let codec = match codec_id.as_str() {
        "S_TEXT/UTF8" | "S_TEXT/ASCII" => TextCodec::Srt,
        "S_TEXT/ASS" | "S_ASS" | "S_TEXT/SSA" | "S_SSA" => TextCodec::Ass,
        _ => return None,
    };
    if kind != TRACK_TYPE_SUBTITLE || number == 0 {
        return None;
    }
    let header = match codec {
        TextCodec::Srt => String::new(),
        TextCodec::Ass => ass_header(&String::from_utf8_lossy(&private)),
    };
    Some(TextTrack {
        number,
        position,
        codec,
        language: bcp47.or(language).filter(|l| l != "und"),
        name,
        forced,
        header,
        compression,
    })
}

/// The track's compression, or `None` when its frames cannot be decoded here.
fn content_encoding(encodings: &[u8]) -> Option<Compression> {
    let mut out = Compression::None;
    for (_, encoding) in
        children(encodings, 0, encodings.len()).filter(|(id, _)| *id == ID_CONTENT_ENCODING)
    {
        for (id, data) in children(encoding, 0, encoding.len()) {
            match id {
                ID_CONTENT_ENCRYPTION => return None,
                ID_CONTENT_COMPRESSION => {
                    let (mut algo, mut settings) = (0, Vec::new());
                    for (cid, d) in children(data, 0, data.len()) {
                        match cid {
                            ID_CONTENT_COMP_ALGO => algo = uint(d),
                            ID_CONTENT_COMP_SETTINGS => settings = d.to_vec(),
                            _ => {}
                        }
                    }
                    out = match algo {
                        0 => Compression::Zlib,
                        3 => Compression::HeaderStripping(settings),
                        _ => return None,
                    };
                }
                _ => {}
            }
        }
    }
    Some(out)
}

/// The ASS header from `CodecPrivate`, upgraded from SSA when needed and ending with the
/// `[Events]` `Format:` line that matches [`ass_dialogue`].
fn ass_header(private: &str) -> String {
    let mut out = String::new();
    for line in private.trim_start_matches('\u{feff}').lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("[events]") {
            break;
        }
        if trimmed.eq_ignore_ascii_case("[v4 styles]") {
            out.push_str("[V4+ Styles]\n");
            continue;
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out.push_str(
        "\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
    );
    out
}

/// Where one indexed subtitle block is, in segment-relative ticks and bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CueRef {
    pub time: u64,
    /// Cluster position, relative to the segment data.
    pub cluster: u64,
    /// Block position inside the cluster's data.
    pub relative: Option<u64>,
    pub duration: Option<u64>,
}

impl CueRef {
    /// Absolute offset at or just before the block (see [`MAX_SKEW`]).
    #[must_use]
    pub fn offset(&self, layout: &Layout) -> u64 {
        layout.segment_data + self.cluster + self.relative.unwrap_or(0)
    }
}

/// Every `CuePoint` of `track` in the `Cues` element starting `buf`, in file order.
#[must_use]
pub fn cues_for(cues: &[u8], track: u64) -> Vec<CueRef> {
    let Some(data) = element_data(cues, ID_CUES) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (_, point) in children(data, 0, data.len()).filter(|(id, _)| *id == ID_CUE_POINT) {
        let mut time = None;
        for (id, d) in children(point, 0, point.len()) {
            match id {
                ID_CUE_TIME => time = Some(uint(d)),
                ID_CUE_TRACK_POSITIONS => {
                    let mut cue = (None, None, None, None);
                    for (cid, v) in children(d, 0, d.len()) {
                        match cid {
                            ID_CUE_TRACK => cue.0 = Some(uint(v)),
                            ID_CUE_CLUSTER_POSITION => cue.1 = Some(uint(v)),
                            ID_CUE_RELATIVE_POSITION => cue.2 = Some(uint(v)),
                            ID_CUE_DURATION => cue.3 = Some(uint(v)),
                            _ => {}
                        }
                    }
                    if let (Some(t), Some(time), Some(cluster)) = (cue.0, time, cue.1)
                        && t == track
                    {
                        out.push(CueRef {
                            time,
                            cluster,
                            relative: cue.2,
                            duration: cue.3,
                        });
                    }
                }
                _ => {}
            }
        }
    }
    out.sort_by_key(|c| (c.cluster, c.relative));
    out.dedup();
    out
}

/// A subtitle block's frame and duration in ticks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub data: Vec<u8>,
    pub duration: Option<u64>,
}

/// What a read at a cue position found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockRead {
    Found(Frame),
    /// The block starts here but runs past the window; read this many bytes from the same offset.
    NeedBytes(u64),
    Missing,
}

/// Finds `track`'s block in a window read at [`CueRef::offset`].
#[must_use]
pub fn find_block(window: &[u8], track: u64) -> BlockRead {
    for skew in 0..=MAX_SKEW.min(window.len()) {
        let Some(h) = header(window, skew) else {
            continue;
        };
        let Some(size) = h.size.and_then(|s| usize::try_from(s).ok()) else {
            continue;
        };
        if h.id != ID_SIMPLE_BLOCK && h.id != ID_BLOCK_GROUP {
            continue;
        }
        // Check the track before trusting the size, so a false match is skipped.
        let block_at = if h.id == ID_SIMPLE_BLOCK {
            Some(h.data)
        } else {
            header(window, h.data)
                .filter(|b| b.id == ID_BLOCK)
                .map(|b| b.data)
        };
        let Some((number, _)) = block_at.and_then(|at| vint(window, at, false)) else {
            continue;
        };
        if number != track {
            continue;
        }
        let end = h.data + size;
        if end > window.len() {
            return BlockRead::NeedBytes(end as u64);
        }
        let data = &window[h.data..end];
        let frame = if h.id == ID_SIMPLE_BLOCK {
            block_frame(data).map(|data| Frame {
                data,
                duration: None,
            })
        } else {
            let mut frame = None;
            let mut duration = None;
            for (id, d) in children(data, 0, data.len()) {
                match id {
                    ID_BLOCK => frame = block_frame(d),
                    ID_BLOCK_DURATION => duration = Some(uint(d)),
                    _ => {}
                }
            }
            frame.map(|data| Frame { data, duration })
        };
        if let Some(frame) = frame {
            return BlockRead::Found(frame);
        }
    }
    BlockRead::Missing
}

/// The frame of an unlaced block (track number, 16-bit timecode, flags, frame).
fn block_frame(block: &[u8]) -> Option<Vec<u8>> {
    let (_, len) = vint(block, 0, false)?;
    let flags = *block.get(len + 2)?;
    // Subtitle blocks are never laced; a laced one is not a subtitle block.
    (flags & 0x06 == 0).then(|| block.get(len + 3..).map(<[u8]>::to_vec))?
}

impl TextTrack {
    /// The frame as text, undoing the track's compression.
    #[must_use]
    pub fn decode(&self, frame: &[u8]) -> Option<String> {
        let bytes = match &self.compression {
            Compression::None => frame.to_vec(),
            Compression::HeaderStripping(prefix) => [prefix.as_slice(), frame].concat(),
            Compression::Zlib => {
                let mut out = Vec::new();
                flate2::read::ZlibDecoder::new(frame)
                    .take(1 << 20)
                    .read_to_end(&mut out)
                    .ok()?;
                out
            }
        };
        let text = String::from_utf8_lossy(&bytes)
            .trim_end_matches('\0')
            .replace("\r\n", "\n");
        (!text.trim().is_empty()).then_some(text)
    }

    /// One cue as a line of the output document: a `Dialogue:` line for ASS, an SRT block
    /// numbered `number` for `SubRip`.
    #[must_use]
    pub fn render_cue(
        &self,
        number: usize,
        start_ms: u64,
        end_ms: u64,
        text: &str,
    ) -> Option<String> {
        match self.codec {
            TextCodec::Ass => ass_dialogue(text, start_ms, end_ms),
            TextCodec::Srt => {
                let mut out = String::new();
                let _ = write!(
                    out,
                    "{number}\n{} --> {}\n{}\n\n",
                    srt_time(start_ms),
                    srt_time(end_ms),
                    text.trim()
                );
                Some(out)
            }
        }
    }

    /// File extension of the output document.
    #[must_use]
    pub const fn format(&self) -> &'static str {
        match self.codec {
            TextCodec::Srt => "srt",
            TextCodec::Ass => "ass",
        }
    }
}

/// Matroska ASS frames are `ReadOrder, Layer, Style, Name, MarginL, MarginR, MarginV,
/// Effect, Text`; the timing lives in the block.
fn ass_dialogue(frame: &str, start_ms: u64, end_ms: u64) -> Option<String> {
    let mut fields = frame.splitn(9, ',');
    let _read_order = fields.next()?;
    let layer = fields.next()?;
    let rest: Vec<&str> = fields.collect();
    if rest.len() != 7 {
        return None;
    }
    Some(format!(
        "Dialogue: {layer},{},{},{}\n",
        ass_time(start_ms),
        ass_time(end_ms),
        rest.join(",").trim_end_matches(['\r', '\n'])
    ))
}

fn ass_time(ms: u64) -> String {
    let cs = ms / 10;
    format!(
        "{}:{:02}:{:02}.{:02}",
        cs / 360_000,
        (cs / 6000) % 60,
        (cs / 100) % 60,
        cs % 100
    )
}

fn srt_time(ms: u64) -> String {
    crate::subtitle::format_timestamp(ms, ',')
}

/// Milliseconds of `ticks` at `scale` nanoseconds per tick.
#[must_use]
pub fn ticks_ms(ticks: u64, scale: u64) -> u64 {
    u64::try_from(u128::from(ticks) * u128::from(scale) / 1_000_000).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(id: u64, data: &[u8]) -> Vec<u8> {
        let id_bytes: Vec<u8> = id
            .to_be_bytes()
            .into_iter()
            .skip_while(|b| *b == 0)
            .collect();
        let mut out = id_bytes;
        // 8-byte sizes, like some muxers write.
        out.push(0x01);
        out.extend_from_slice(&(data.len() as u64).to_be_bytes()[1..]);
        out.extend_from_slice(data);
        out
    }

    fn u(id: u64, v: u64) -> Vec<u8> {
        el(id, &v.to_be_bytes())
    }

    fn track(number: u64, codec: &str, lang: &str, private: &str) -> Vec<u8> {
        [
            u(ID_TRACK_NUMBER, number),
            u(ID_TRACK_TYPE, TRACK_TYPE_SUBTITLE),
            el(ID_CODEC_ID, codec.as_bytes()),
            el(ID_LANGUAGE, lang.as_bytes()),
            el(ID_CODEC_PRIVATE, private.as_bytes()),
        ]
        .concat()
    }

    /// Element IDs and data offsets of the segment's children, up to the first cluster.
    fn top_level(file: &[u8]) -> Vec<(u64, usize)> {
        let mut pos = header(file, 0)
            .map(|h| h.data + usize::try_from(h.size.unwrap()).unwrap())
            .unwrap();
        pos = header(file, pos).unwrap().data;
        let mut found = Vec::new();
        loop {
            let h = header(file, pos).unwrap();
            pos = h.data + usize::try_from(h.size.unwrap()).unwrap();
            found.push((h.id, pos));
            if h.id == ID_CLUSTER {
                return found;
            }
        }
    }

    #[test]
    fn large_attachments_become_filler_of_the_same_length() {
        let large = vec![7_u8; 3 * 1024 * 1024];
        let long_size = el(ID_ATTACHMENTS, &large);
        // The same with the four-byte size mkvmerge writes.
        let mut short_size = ID_ATTACHMENTS.to_be_bytes()[4..].to_vec();
        short_size.extend((0x1000_0000 | u32::try_from(large.len()).unwrap()).to_be_bytes());
        short_size.extend(&large);
        let small = el(ID_ATTACHMENTS, &[7; 1000]);
        for (attachments, expected) in [
            (long_size, ID_VOID_ELEMENT),
            (short_size, ID_VOID_ELEMENT),
            (small, ID_ATTACHMENTS),
        ] {
            let segment = [
                el(ID_TRACKS, &vec![1; 150_000]),
                attachments,
                el(ID_CLUSTER, &[2; 5000]),
            ]
            .concat();
            let file = [el(ID_EBML, &[]), el(ID_SEGMENT, &segment)].concat();

            // Read in ranges, as a probe does; one of them out of order. The attachments start
            // in the second.
            let mut next = Some(0);
            let mut got = file.clone();
            for at in [0, 2_000_000, 100_000, 200_000, file.len() - 5012] {
                if at >= file.len() {
                    continue;
                }
                let end = (at + 100_000).min(file.len());
                let bytes = Bytes::copy_from_slice(&file[at..end]);
                let bytes = hide_large_attachments(bytes, at as u64, &mut next);
                got.splice(at..end, bytes);
                assert_eq!(got.len(), file.len());
            }
            assert_eq!(next, None, "the search ends at the first cluster");
            let (before, after) = (top_level(&file), top_level(&got));
            assert_eq!(after[1].0, expected);
            assert_eq!(after[1].1, before[1].1, "what follows stays where it was");
            assert_eq!((after[0], after[2]), (before[0], before[2]));
        }

        // Added to a finished file they are at its end, behind the index.
        let index = el(ID_CUES, &[3; 1000]);
        let tail = [index.clone(), el(ID_ATTACHMENTS, &large)].concat();
        let got = hide_large_attachments(Bytes::from(tail), 9_000_000, &mut Some(9_000_000));
        assert_eq!(header(&got, index.len()).unwrap().id, ID_VOID_ELEMENT);

        let mut next = Some(0);
        let other = Bytes::from_static(b"\0\0\0\x18ftypmp42 not matroska at all");
        assert_eq!(hide_large_attachments(other.clone(), 0, &mut next), other);
        assert_eq!(next, None);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn layout_tracks_cues_and_blocks_round_trip() {
        let tracks = el(
            ID_TRACKS,
            &[
                el(ID_TRACK_ENTRY, &[u(ID_TRACK_NUMBER, 1), u(ID_TRACK_TYPE, 1), el(ID_CODEC_ID, b"V_MPEGH/ISO/HEVC")].concat()),
                el(ID_TRACK_ENTRY, &track(3, "S_TEXT/UTF8", "eng", "")),
                el(
                    ID_TRACK_ENTRY,
                    &track(4, "S_TEXT/ASS", "jpn", "[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\nStyle: Default\n\n[Events]\nFormat: Layer, Start\n"),
                ),
            ]
            .concat(),
        );
        let info = el(ID_INFO, &u(ID_TIMESTAMP_SCALE, 1_000_000));

        // Cluster data: one SimpleBlock of track 3 and one BlockGroup of track 4.
        let simple = el(
            ID_SIMPLE_BLOCK,
            &[&[0x83, 0, 0, 0x80][..], b"Hello there."].concat(),
        );
        let group = el(
            ID_BLOCK_GROUP,
            &[
                el(
                    ID_BLOCK,
                    &[
                        &[0x84, 0, 10, 0][..],
                        b"7,0,Default,,0,0,0,,Hi, you.".as_slice(),
                    ]
                    .concat(),
                ),
                u(ID_BLOCK_DURATION, 1500),
            ]
            .concat(),
        );
        let cluster_data = [simple.clone(), group.clone()].concat();
        let cluster = el(ID_CLUSTER, &cluster_data);

        let seek = |id: u64, pos: u64| {
            el(
                ID_SEEK,
                &[u(ID_SEEK_ID, id), u(ID_SEEK_POSITION, pos)].concat(),
            )
        };
        // Layout inside the segment: SeekHead, Info, Tracks, Cues, Cluster.
        let seek_len = seek(ID_INFO, 0).len() * 3 + 12;
        let info_pos = seek_len as u64;
        let tracks_pos = info_pos + info.len() as u64;
        let cue_point = |t: u64, track: u64, rel: u64| {
            el(
                ID_CUE_POINT,
                &[
                    u(ID_CUE_TIME, t),
                    el(
                        ID_CUE_TRACK_POSITIONS,
                        &[
                            u(ID_CUE_TRACK, track),
                            u(ID_CUE_CLUSTER_POSITION, 0),
                            u(ID_CUE_RELATIVE_POSITION, rel),
                        ]
                        .concat(),
                    ),
                ]
                .concat(),
            )
        };
        let cues_tmp = el(
            ID_CUES,
            &[cue_point(1000, 3, 0), cue_point(2000, 4, 0)].concat(),
        );
        let cues_pos = tracks_pos + tracks.len() as u64;
        let cluster_pos = cues_pos + cues_tmp.len() as u64;
        let cues = el(
            ID_CUES,
            &[
                el(
                    ID_CUE_POINT,
                    &[
                        u(ID_CUE_TIME, 1000),
                        el(
                            ID_CUE_TRACK_POSITIONS,
                            &[
                                u(ID_CUE_TRACK, 3),
                                u(ID_CUE_CLUSTER_POSITION, cluster_pos),
                                u(ID_CUE_RELATIVE_POSITION, 0),
                            ]
                            .concat(),
                        ),
                    ]
                    .concat(),
                ),
                el(
                    ID_CUE_POINT,
                    &[
                        u(ID_CUE_TIME, 2000),
                        el(
                            ID_CUE_TRACK_POSITIONS,
                            &[
                                u(ID_CUE_TRACK, 4),
                                u(ID_CUE_CLUSTER_POSITION, cluster_pos),
                                u(ID_CUE_RELATIVE_POSITION, simple.len() as u64),
                            ]
                            .concat(),
                        ),
                    ]
                    .concat(),
                ),
            ]
            .concat(),
        );
        assert_eq!(cues.len(), cues_tmp.len());
        let seek_head = el(
            ID_SEEK_HEAD,
            &[
                seek(ID_INFO, info_pos),
                seek(ID_TRACKS, tracks_pos),
                seek(ID_CUES, cues_pos),
            ]
            .concat(),
        );
        assert_eq!(seek_head.len(), seek_len);
        let segment = el(
            ID_SEGMENT,
            &[
                seek_head,
                info.clone(),
                tracks.clone(),
                cues.clone(),
                cluster,
            ]
            .concat(),
        );
        let file = [el(ID_EBML, &u(0x4282, 0)), segment].concat();

        let layout = parse_layout(&file).expect("layout");
        let at = |pos: u64| &file[usize::try_from(pos).unwrap()..];
        assert_eq!(timestamp_scale(at(layout.info.unwrap())), 1_000_000);

        let found = text_tracks(at(layout.tracks.unwrap()));
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].codec, TextCodec::Srt);
        assert_eq!((found[0].position, found[1].position), (1, 2));
        assert_eq!(found[0].language.as_deref(), Some("eng"));
        assert!(found[1].header.starts_with("[Script Info]"));
        assert!(found[1].header.ends_with("Effect, Text\n"));

        let srt_cues = cues_for(at(layout.cues.unwrap()), 3);
        assert_eq!(srt_cues.len(), 1);
        let BlockRead::Found(frame) = find_block(at(srt_cues[0].offset(&layout)), 3) else {
            panic!("srt block");
        };
        assert_eq!(
            found[0].decode(&frame.data).as_deref(),
            Some("Hello there.")
        );

        let ass_cue = cues_for(at(layout.cues.unwrap()), 4)[0];
        let window = &at(ass_cue.offset(&layout))[..40];
        assert!(matches!(find_block(window, 4), BlockRead::NeedBytes(_)));
        let BlockRead::Found(frame) = find_block(at(ass_cue.offset(&layout)), 4) else {
            panic!("ass block");
        };
        assert_eq!(frame.duration, Some(1500));
        let text = found[1].decode(&frame.data).unwrap();
        assert_eq!(
            found[1].render_cue(1, 2000, 3500, &text).as_deref(),
            Some("Dialogue: 0,0:00:02.00,0:00:03.50,Default,,0,0,0,,Hi, you.\n")
        );
        assert_eq!(
            found[0]
                .render_cue(2, 3_723_004, 3_724_000, "Hello")
                .as_deref(),
            Some("2\n01:02:03,004 --> 01:02:04,000\nHello\n\n")
        );
    }

    #[test]
    fn header_stripping_and_zlib_are_undone() {
        let mut t = TextTrack {
            number: 1,
            position: 0,
            codec: TextCodec::Srt,
            language: None,
            name: None,
            forced: false,
            header: String::new(),
            compression: Compression::HeaderStripping(b"Hel".to_vec()),
        };
        assert_eq!(t.decode(b"lo").as_deref(), Some("Hello"));
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut z, b"zipped").unwrap();
        t.compression = Compression::Zlib;
        assert_eq!(t.decode(&z.finish().unwrap()).as_deref(), Some("zipped"));
    }

    #[test]
    fn non_matroska_is_rejected() {
        assert_eq!(
            parse_layout(b"\x00\x00\x00\x20ftypisom"),
            Err(MkvError::NotMatroska)
        );
        assert_eq!(ticks_ms(90_000, 1_000_000), 90_000);
        assert_eq!(ticks_ms(3, 500_000), 1);
    }
}
