//! Bounded, fail-closed probes. The ffprobe normalizer remains the single output contract.

use serde_json::{Value, json};

use super::reader::AsyncRangeReader;

const WINDOW: usize = 128 * 1024;
const MAX_MOOV: usize = 768 * 1024;
const INCOMPLETE: &str = "metadata incomplete or unsupported";
type Checked<T> = Option<T>;

use super::{be16, be32, be64, is_native_mp4_ext};

pub(super) async fn probe_native(
    reader: &mut AsyncRangeReader,
    filename: &str,
) -> Result<Value, &'static str> {
    if is_native_mp4_ext(filename) {
        probe_mp4(reader).await
    } else {
        Err("unsupported native container")
    }
}

fn bitrate(bytes: u64, units: u64, scale: u64) -> Checked<i64> {
    let rate = (u128::from(bytes) * 8 * u128::from(scale)).checked_div(u128::from(units))?;
    i64::try_from(rate).ok().filter(|&v| v > 0)
}

fn micros(units: u64, scale: u64) -> Checked<u64> {
    let n = u128::from(units) * 1_000_000 + u128::from(scale / 2);
    u64::try_from(n.checked_div(u128::from(scale))?)
        .ok()
        .filter(|&v| v > 0)
}

fn box_header(b: &[u8]) -> Checked<([u8; 4], u64, usize)> {
    let kind = b.get(4..8)?.try_into().ok()?;
    let (size, header) = match be32(b, 0)? {
        0 => return None,
        1 => (be64(b, 8)?, 16),
        n => (u64::from(n), 8),
    };
    (size >= header as u64).then_some((kind, size, header))
}

// Names are checked and unique at each level; accepting unfamiliar extensions can hide
// HDR/DV metadata, alternate sample descriptions, extra tracks, chapters or stream tags.
fn boxes<'a>(mut b: &'a [u8], allowed: &[[u8; 4]]) -> Checked<Vec<([u8; 4], &'a [u8])>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let (kind, size, header) = box_header(b)?;
        if !allowed.contains(&kind) || (kind != *b"trak" && out.iter().any(|(k, _)| *k == kind)) {
            return None;
        }
        let (atom, next) = b.split_at_checked(usize::try_from(size).ok()?)?;
        out.push((kind, &atom[header..]));
        b = next;
    }
    Some(out)
}

fn get<'a>(boxes: &[([u8; 4], &'a [u8])], kind: [u8; 4]) -> Checked<&'a [u8]> {
    boxes.iter().find_map(|(k, b)| (*k == kind).then_some(*b))
}

async fn probe_mp4(reader: &mut AsyncRangeReader) -> Result<Value, &'static str> {
    let len = reader.len();
    let mut window = reader.read(0, window_size(len)?).await?;
    let mut base = 0;
    let mut pos = 0;
    let (mut ftyp, mut mdat, mut movie) = (false, None, None);
    while pos < len {
        if len - pos < 8 {
            return Err(INCOMPLETE);
        }
        let rel = usize::try_from(pos - base).map_err(|_| INCOMPLETE)?;
        if window
            .get(rel..)
            .is_none_or(|b| b.len() < 16.min(window_size(len - pos).unwrap_or(0)))
        {
            base = pos;
            window = reader.read(pos, window_size(len - pos)?).await?;
        }
        let rel = usize::try_from(pos - base).map_err(|_| INCOMPLETE)?;
        let (kind, size, header) = box_header(&window[rel..]).ok_or(INCOMPLETE)?;
        let end = pos
            .checked_add(size)
            .filter(|&n| n <= len)
            .ok_or(INCOMPLETE)?;
        match &kind {
            b"ftyp" if !ftyp && pos == 0 => {
                let end = usize::try_from(size).map_err(|_| INCOMPLETE)?;
                let b = window.get(header..end).ok_or(INCOMPLETE)?;
                if b.len() < 8
                    || b.len() % 4 != 0
                    || !matches!(&b[..4], b"isom" | b"mp41" | b"mp42" | b"avc1")
                {
                    return Err(INCOMPLETE);
                }
                ftyp = true;
            }
            b"free" | b"skip" | b"wide" if ftyp => {}
            b"mdat" if ftyp && mdat.is_none() => mdat = Some((pos + header as u64, end)),
            b"moov" if ftyp && movie.is_none() => {
                let size = usize::try_from(size)
                    .ok()
                    .filter(|&n| n <= MAX_MOOV)
                    .ok_or(INCOMPLETE)?;
                let atom = match window.get(rel..rel + size) {
                    Some(_) => window.slice(rel..rel + size),
                    None => reader.read(pos, size).await?,
                };
                movie = Some(atom.slice(header..));
            }
            _ => return Err(INCOMPLETE),
        }
        pos = end;
    }
    let (raw, first_sample) =
        read_movie(&movie.ok_or(INCOMPLETE)?, mdat.ok_or(INCOMPLETE)?, len).ok_or(INCOMPLETE)?;
    let (first_offset, first_size) = first_sample;
    let rel = first_offset
        .checked_sub(base)
        .and_then(|n| usize::try_from(n).ok());
    let sample = match rel.and_then(|n| window.get(n..n.checked_add(first_size)?).map(|_| n)) {
        Some(n) => window.slice(n..n + first_size),
        None => reader.read(first_offset, first_size).await?,
    };
    first_avc_sample(&sample).ok_or(INCOMPLETE)?;
    Ok(raw)
}

fn window_size(remaining: u64) -> Result<usize, &'static str> {
    usize::try_from(remaining.min(WINDOW as u64))
        .ok()
        .filter(|&n| n != 0)
        .ok_or(INCOMPLETE)
}

// Version 0/1 full-box duration fields, selecting offsets from their layout.
fn times(b: &[u8], track: bool) -> Checked<(u32, u64, usize)> {
    let (pos, wide) = match *b.first()? {
        0 => (12, false),
        1 => (20, true),
        _ => return None,
    };
    let scale = be32(b, pos)?;
    let duration_pos = pos + if track { 8 } else { 4 };
    let (duration, next) = if wide {
        (be64(b, duration_pos)?, duration_pos + 8)
    } else {
        (u64::from(be32(b, duration_pos)?), duration_pos + 4)
    };
    (scale > 0 && duration > 0 && duration != u64::MAX && duration != u64::from(u32::MAX))
        .then_some((scale, duration, next))
}

fn read_movie(b: &[u8], mdat: (u64, u64), len: u64) -> Checked<(Value, (u64, usize))> {
    let movie = boxes(b, &[*b"mvhd", *b"trak", *b"udta"])?;
    if let Some(udta) = get(&movie, *b"udta") {
        movie_tags(udta)?;
    }
    let mvhd = get(&movie, *b"mvhd")?;
    let (scale, duration, tail) = times(mvhd, false)?;
    if mvhd.get(1..4)? != [0, 0, 0] || mvhd.len() != tail + 80 {
        return None;
    }
    let mut duration_us = 0;
    let mut longest_track = 0;
    let mut chunks = Vec::new();
    let mut streams = Vec::new();
    let mut video = None;
    let mut audio = false;
    let mut ids = Vec::new();
    for (_, trak) in movie.iter().filter(|(kind, _)| kind == b"trak") {
        let parsed = read_track(trak, mdat, scale, streams.len(), &mut chunks)?;
        if ids.contains(&parsed.id) || parsed.track_duration > duration {
            return None;
        }
        ids.push(parsed.id);
        duration_us = duration_us.max(parsed.media_duration_us);
        longest_track = longest_track.max(parsed.track_duration);
        if let Some(first) = parsed.video {
            if video.replace(first).is_some() {
                return None;
            }
        } else if std::mem::replace(&mut audio, true) {
            return None;
        }
        streams.push(parsed.stream);
    }
    chunks.sort_unstable();
    let mut next = mdat.0;
    for (start, end) in chunks {
        if start != next {
            return None;
        }
        next = end;
    }
    if next != mdat.1 || longest_track != duration {
        return None;
    }
    Some((
        json!({"format": {
        "format_name": "mov,mp4,m4a,3gp,3g2,mj2",
        "duration": format!("{}.{:06}", duration_us / 1_000_000, duration_us % 1_000_000),
        "bit_rate": bitrate(len, duration_us, 1_000_000)?
    }, "streams": streams, "chapters": []}),
        video?,
    ))
}

fn movie_tags(b: &[u8]) -> Checked<()> {
    // Only FFmpeg-style tool metadata is supported; this excludes chapter lists and
    // all tag forms with unverified stream/chapters effects.
    let items = boxes(b, &[*b"meta"])?;
    let meta = get(&items, *b"meta")?;
    if meta.get(..4)? != [0, 0, 0, 0] {
        return None;
    }
    let items = boxes(&meta[4..], &[*b"hdlr", *b"ilst"])?;
    let hdlr = get(&items, *b"hdlr")?;
    let ilst = boxes(get(&items, *b"ilst")?, &[*b"\xa9too"])?;
    if hdlr.get(..12)? != b"\0\0\0\0\0\0\0\0mdir" {
        return None;
    }
    if let Some(tool) = get(&ilst, *b"\xa9too") {
        let items = boxes(tool, &[*b"data"])?;
        let data = get(&items, *b"data")?;
        if be32(data, 0)? != 1 || be32(data, 4)? != 0 {
            return None;
        }
        std::str::from_utf8(&data[8..]).ok()?;
    }
    Some(())
}

struct Mp4Track {
    id: u32,
    track_duration: u64,
    media_duration_us: u64,
    video: Option<(u64, usize)>,
    stream: Value,
}

const IDENTITY_MATRIX: &[u8] = b"\x00\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x40\x00\x00\x00";

#[allow(clippy::too_many_lines)] // ISO BMFF track structure and cross-checks.
fn read_track(
    b: &[u8],
    mdat: (u64, u64),
    movie_scale: u32,
    index: usize,
    chunks: &mut Vec<(u64, u64)>,
) -> Checked<Mp4Track> {
    let trak = boxes(b, &[*b"tkhd", *b"mdia"])?;
    let tkhd = get(&trak, *b"tkhd")?;
    let (id, track_duration, t) = times(tkhd, true)?;
    let flags = be32(tkhd, 0)? & 0x00ff_ffff;
    if !matches!(flags, 1 | 3 | 7)
        || tkhd.len() != t + 60
        || tkhd.get(t + 16..t + 52)? != IDENTITY_MATRIX
    {
        return None;
    }
    let mdia = boxes(get(&trak, *b"mdia")?, &[*b"mdhd", *b"hdlr", *b"minf"])?;
    let mdhd = get(&mdia, *b"mdhd")?;
    let (scale, duration, end) = times(mdhd, false)?;
    if mdhd.get(1..4)? != [0, 0, 0] || mdhd.len() != end + 4 || be16(mdhd, end + 2)? != 0 {
        return None;
    }
    let scaled = (u128::from(duration) * u128::from(movie_scale)).div_ceil(u128::from(scale));
    if scaled != u128::from(track_duration) {
        return None;
    }
    let code = be16(mdhd, end)?;
    let letters = [code >> 10, (code >> 5) & 31, code & 31];
    if letters.iter().any(|x| !(1..=26).contains(x)) {
        return None;
    }
    let language: String = letters
        .into_iter()
        .map(|x| char::from_u32(96 + u32::from(x)))
        .collect::<Option<_>>()?;
    let hdlr = get(&mdia, *b"hdlr")?;
    if hdlr.get(..8)? != [0; 8] {
        return None;
    }
    let minf = boxes(
        get(&mdia, *b"minf")?,
        &[*b"vmhd", *b"smhd", *b"dinf", *b"stbl"],
    )?;
    let is_video = match hdlr.get(8..12)? {
        b"vide" if get(&minf, *b"vmhd")? == [0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0] => true,
        b"soun" if get(&minf, *b"smhd")? == [0; 8] => false,
        _ => return None,
    };
    if minf.len() != 3 {
        return None;
    }
    let dinf = boxes(get(&minf, *b"dinf")?, &[*b"dref"])?;
    if get(&dinf, *b"dref")? != b"\0\0\0\0\0\0\0\x01\0\0\0\x0c\x75\x72\x6c\x20\0\0\0\x01" {
        return None;
    }
    let table = boxes(
        get(&minf, *b"stbl")?,
        &[
            *b"stsd", *b"stts", *b"stsc", *b"stsz", *b"stco", *b"co64", *b"stss", *b"sgpd",
            *b"sbgp",
        ],
    )?;
    let stts = get(&table, *b"stts")?;
    let (count, total) = timing(stts)?;
    if total != duration {
        return None;
    }
    let stsd = one_entry(get(&table, *b"stsd")?)?;
    let (total_bytes, first_offset, first_size) = sample_chunks(&table, mdat, count, chunks)?;
    let mut stream = if is_video {
        if get(&table, *b"sgpd").is_some() || get(&table, *b"sbgp").is_some() {
            return None;
        }
        if let Some(sync_samples) = get(&table, *b"stss") {
            let sync_samples = table_entries(sync_samples, 4)?;
            let mut previous = 0;
            for b in sync_samples.chunks_exact(4) {
                let n = u64::from(be32(b, 0)?);
                if n <= previous || n > count || (previous == 0 && n != 1) {
                    return None;
                }
                previous = n;
            }
        }
        let (_, cfg) = boxes(stsd, &[*b"avc1"])?.into_iter().next()?;
        let cfg = avc_entry(cfg)?;
        check_avc_timing(stts, scale, cfg.fps)?;
        if be32(tkhd, t + 52)? != cfg.width << 16 || be32(tkhd, t + 56)? != cfg.height << 16 {
            return None;
        }
        let mut stream = avc_stream(&cfg);
        stream["avg_frame_rate"] = json!(format!(
            "{}/{}",
            count.checked_mul(u64::from(scale))?,
            duration
        ));
        stream
    } else {
        if be32(tkhd, t + 52)? != 0 || be32(tkhd, t + 56)? != 0 || get(&table, *b"stss").is_some() {
            return None;
        }
        check_roll_groups(&table, count)?;
        let (_, b) = boxes(stsd, &[*b"mp4a"])?.into_iter().next()?;
        aac_entry(b)?
    };
    stream["index"] = json!(index);
    stream["bit_rate"] = json!(bitrate(total_bytes, duration, scale.into())?);
    stream["tags"] = json!({"language": language});
    stream["disposition"] = json!({"default": 1, "forced": 0});
    let video = if is_video {
        Some((
            first_offset,
            usize::try_from(first_size)
                .ok()
                .filter(|&n| (1..=WINDOW).contains(&n))?,
        ))
    } else {
        None
    };
    Some(Mp4Track {
        id,
        track_duration,
        media_duration_us: micros(duration, scale.into())?,
        video,
        stream,
    })
}

fn one_entry(b: &[u8]) -> Checked<&[u8]> {
    (b.get(..8)? == b"\0\0\0\0\0\0\0\x01").then_some(&b[8..])
}

fn table_entries(b: &[u8], width: usize) -> Checked<&[u8]> {
    let count = usize::try_from(be32(b, 4)?).ok()?;
    if b.get(..4)? != [0; 4]
        || count == 0
        || b.len() != 8usize.checked_add(count.checked_mul(width)?)?
    {
        return None;
    }
    b.get(8..)
}

fn timing(b: &[u8]) -> Checked<(u64, u64)> {
    let rows = table_entries(b, 8)?;
    let (mut count, mut duration) = (0u64, 0u64);
    for r in rows.chunks_exact(8) {
        let n = u64::from(be32(r, 0)?);
        let delta = u64::from(be32(r, 4)?);
        if n == 0 || delta == 0 {
            return None;
        }
        count = count.checked_add(n)?;
        duration = duration.checked_add(n.checked_mul(delta)?)?;
    }
    Some((count, duration))
}

fn sample_chunks(
    table: &[([u8; 4], &[u8])],
    mdat: (u64, u64),
    count: u64,
    chunks: &mut Vec<(u64, u64)>,
) -> Checked<(u64, u64, u32)> {
    let sizes = get(table, *b"stsz")?;
    let fixed = be32(sizes, 4)?;
    let n = u64::from(be32(sizes, 8)?);
    // shortcut: variable sizes only, add compact fixed-size accounting if needed.
    if fixed != 0
        || n != count
        || n == 0
        || sizes.get(..4)? != [0; 4]
        || usize::try_from(n).ok()?.checked_mul(4)? != sizes.get(12..)?.len()
    {
        return None;
    }
    let (offsets, width) = match (get(table, *b"stco"), get(table, *b"co64")) {
        (Some(b), None) => (table_entries(b, 4)?, 4),
        (None, Some(b)) => (table_entries(b, 8)?, 8),
        _ => return None,
    };
    let mut groups = table_entries(get(table, *b"stsc")?, 12)?
        .chunks_exact(12)
        .peekable();
    let mut num = 0;
    let mut first_offset = None;
    let mut size_rows = sizes[12..].chunks_exact(4);
    let mut bytes = 0u64;
    for (i, o) in offsets.chunks_exact(width).enumerate() {
        let chunk = u32::try_from(i + 1).ok()?;
        if let Some(g) = groups.peek() {
            let first = be32(g, 0)?;
            if first < chunk {
                return None;
            }
            if first == chunk {
                num = be32(g, 4)?;
                if num == 0 || be32(g, 8)? != 1 {
                    return None;
                }
                groups.next();
            }
        }
        if num == 0 || usize::try_from(num).ok()? > size_rows.len() {
            return None;
        }
        let offset = if width == 4 {
            u64::from(be32(o, 0)?)
        } else {
            be64(o, 0)?
        };
        first_offset.get_or_insert(offset);
        let mut chunk_bytes = 0u64;
        for _ in 0..num {
            let size = be32(size_rows.next()?, 0)?;
            if size == 0 {
                return None;
            }
            chunk_bytes = chunk_bytes.checked_add(size.into())?;
        }
        let end = offset.checked_add(chunk_bytes)?;
        if offset < mdat.0 || end > mdat.1 {
            return None;
        }
        chunks.push((offset, end));
        bytes = bytes.checked_add(chunk_bytes)?;
    }
    if groups.next().is_some() || size_rows.next().is_some() {
        return None;
    }
    Some((bytes, first_offset?, be32(sizes, 12)?))
}

fn check_roll_groups(table: &[([u8; 4], &[u8])], count: u64) -> Checked<()> {
    match (get(table, *b"sgpd"), get(table, *b"sbgp")) {
        (None, None) => Some(()),
        (Some(sgpd), Some(sbgp))
            if sgpd == b"\x01\0\0\0roll\0\0\0\x02\0\0\0\x01\xff\xff"
                && sbgp.len() == 20
                && sbgp.get(..12)? == b"\0\0\0\0roll\0\0\0\x01"
                && u64::from(be32(sbgp, 12)?) == count
                && be32(sbgp, 16)? == 1 =>
        {
            Some(())
        }
        _ => None,
    }
}

struct Avc {
    profile: &'static str,
    level: u8,
    width: u32,
    height: u32,
    fps: (u32, u32),
}

fn avc_stream(cfg: &Avc) -> Value {
    json!({"codec_type": "video", "codec_name": "h264", "profile": cfg.profile,
        "width": cfg.width, "height": cfg.height, "level": cfg.level, "pix_fmt": "yuv420p",
        "bits_per_raw_sample": "8", "field_order": "progressive", "color_space": "bt709",
        "color_transfer": "bt709", "color_primaries": "bt709"})
}

fn avc_entry(b: &[u8]) -> Checked<Avc> {
    if b.get(..8)? != b"\0\0\0\0\0\0\0\x01" || be16(b, 74)? != 24 || be16(b, 76)? != 0xffff {
        return None;
    }
    let items = boxes(b.get(78..)?, &[*b"avcC", *b"pasp", *b"colr", *b"btrt"])?;
    if let Some(ratio) = get(&items, *b"pasp")
        && (ratio.len() != 8 || be32(ratio, 0)? == 0 || be32(ratio, 0)? != be32(ratio, 4)?)
    {
        return None;
    }
    if let Some(color) = get(&items, *b"colr")
        && color != b"nclx\0\x01\0\x01\0\x01\0"
        && color != b"nclc\0\x01\0\x01\0\x01"
    {
        return None;
    }
    if get(&items, *b"btrt").is_some_and(|b| b.len() != 12) {
        return None;
    }
    let cfg = avcc(get(&items, *b"avcC")?)?;
    (u32::from(be16(b, 24)?) == cfg.width && u32::from(be16(b, 26)?) == cfg.height).then_some(cfg)
}

fn avcc(b: &[u8]) -> Checked<Avc> {
    if b.first() != Some(&1) || b.get(4..6)? != [0xff, 0xe1] {
        return None;
    }
    let sps_len = usize::from(be16(b, 6)?);
    let (sps, rem) = b.get(8..)?.split_at_checked(sps_len)?;
    if rem.first() != Some(&1) || sps.get(1..4)? != b.get(1..4)? {
        return None;
    }
    let pps_bytes = usize::from(be16(rem, 1)?);
    let (pps, rem) = rem.get(3..)?.split_at_checked(pps_bytes)?;
    let cfg = sps_config(sps)?;
    let rd = rbsp(pps, 0x68)?;
    let mut rd = Bits::new(&rd);
    if rd.ue()? != 0
        || rd.ue()? != 0
        || rd.bit()? != (cfg.profile != "Constrained Baseline")
        || rd.bit()?
        || rd.ue()? != 0
    {
        return None;
    }
    rd.ue()?;
    rd.ue()?;
    rd.bit()?;
    if rd.get(2)? > 2 {
        return None;
    }
    for _ in 0..3 {
        rd.ue()?; // se(v) has the same codeword boundaries as ue(v).
    }
    rd.get(3)?;
    if rd.more_rbsp_data() {
        if cfg.profile != "High" {
            return None;
        }
        rd.bit()?;
        if rd.bit()? {
            return None;
        }
        rd.ue()?;
    }
    rd.trailing()?;
    let expected: &[u8] = if cfg.profile == "High" {
        &[0xfd, 0xf8, 0xf8, 0]
    } else {
        &[]
    };
    (rem == expected).then_some(cfg)
}

fn rbsp(b: &[u8], kind: u8) -> Checked<Vec<u8>> {
    if b.first() != Some(&kind) {
        return None;
    }
    let mut b = b[1..].iter().copied().peekable();
    let mut rbsp = Vec::new();
    let mut zeros = 0;
    while let Some(n) = b.next() {
        if zeros == 2 && n <= 3 {
            if n != 3 || b.peek()? > &3 {
                return None;
            }
            zeros = 0;
            continue;
        }
        zeros = if n == 0 { zeros + 1 } else { 0 };
        rbsp.push(n);
    }
    (!rbsp.is_empty()).then_some(rbsp)
}

struct Bits<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, pos: 0 }
    }

    fn bit(&mut self) -> Checked<bool> {
        let x = self.b.get(self.pos / 8)? & (0x80 >> (self.pos % 8));
        self.pos += 1;
        Some(x != 0)
    }

    fn get(&mut self, width: usize) -> Checked<u32> {
        let mut n = 0;
        for _ in 0..width {
            n = (n << 1) | u32::from(self.bit()?);
        }
        Some(n)
    }

    fn ue(&mut self) -> Checked<u32> {
        let mut zeros = 0;
        while !self.bit()? {
            zeros += 1;
            if zeros >= 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.get(zeros)?)
    }

    fn more_rbsp_data(&self) -> bool {
        Bits {
            pos: self.pos,
            b: self.b,
        }
        .trailing()
        .is_none()
    }

    fn trailing(&mut self) -> Checked<()> {
        if !self.bit()?
            || self.b.len() * 8 - self.pos > 7
            || self.get(self.b.len() * 8 - self.pos)? != 0
        {
            return None;
        }
        Some(())
    }
}

fn sps_config(sps: &[u8]) -> Checked<Avc> {
    let data = rbsp(sps, 0x67)?;
    let mut r = Bits::new(&data);
    let profile = match (r.get(8)?, r.get(8)?) {
        (66, 0xc0) => "Constrained Baseline",
        (77, 0x40) => "Main",
        (100, 0) => "High",
        _ => return None,
    };
    let level = u8::try_from(r.get(8)?).ok()?;
    if !matches!(level, 10..=13 | 20..=22 | 30..=32 | 40..=42 | 50..=52 | 60..=62) || r.ue()? != 0 {
        return None;
    }
    if profile == "High" && (r.ue()? != 1 || r.ue()? != 0 || r.ue()? != 0 || r.bit()? || r.bit()?) {
        return None;
    }
    if r.ue()? > 12 {
        return None;
    }
    match r.ue()? {
        0 if r.ue()? <= 12 => (),
        2 => (),
        _ => return None,
    }
    if r.ue()? > 16 || r.bit()? {
        return None;
    }
    let mut width = r.ue()?.checked_add(1)?.checked_mul(16)?;
    let mut height = r.ue()?.checked_add(1)?.checked_mul(16)?;
    if !r.bit()? || !r.bit()? {
        return None; // Frame coding and direct-8x8 inference must both be explicit.
    }
    if r.bit()? {
        width = width.checked_sub(r.ue()?.checked_add(r.ue()?)?.checked_mul(2)?)?;
        height = height.checked_sub(r.ue()?.checked_add(r.ue()?)?.checked_mul(2)?)?;
    }
    if !(1..=8192).contains(&width) || !(1..=8192).contains(&height) || !r.bit()? {
        return None;
    }
    if r.bit()? && r.get(8)? != 1 {
        return None;
    }
    if r.bit()? || !r.bit()? || r.get(3)? != 5 || r.bit()? || !r.bit()? || r.get(24)? != 0x01_01_01
    {
        return None; // Explicit limited-range BT.709, no overscan signaling.
    }
    if r.bit()? && (r.ue()? != 0 || r.ue()? != 0) {
        return None;
    }
    if !r.bit()? {
        return None;
    }
    let den = r.get(32)?.checked_mul(2)?;
    let num = r.get(32)?;
    if den == 0 || num == 0 {
        return None;
    }
    r.bit()?; // Container timing is checked independently; this need not be fixed_frame_rate_flag.
    if r.bit()? || r.bit()? || r.bit()? || !r.bit()? || !r.bit()? {
        return None; // No HRD or pic-struct ambiguity; require bitstream restrictions.
    }
    for _ in 0..4 {
        if r.ue()? > 16 {
            return None;
        }
    }
    if r.ue()? != 0 || r.ue()? > 16 {
        return None; // No reordered frames in this profile.
    }
    r.trailing()?;
    Some(Avc {
        profile,
        level,
        width,
        height,
        fps: (num, den),
    })
}

fn first_avc_sample(mut b: &[u8]) -> Checked<()> {
    let mut idr = false;
    while !b.is_empty() {
        let len = usize::try_from(be32(b, 0)?).ok()?;
        let (nal, remaining) = b.get(4..)?.split_at_checked(len)?;
        match nal.first()? {
            0x06 if !idr => {
                let data = rbsp(nal, 0x06)?;
                let mut data = data.as_slice();
                while data != [0x80] {
                    if data.first()? != &5 {
                        return None; // Unregistered text is the only supported SEI; reject HDR variants.
                    }
                    let mut len = 0usize;
                    loop {
                        let (&byte, tail) = data.get(1..)?.split_first()?;
                        len = len.checked_add(usize::from(byte))?;
                        if byte != 255 {
                            data = tail;
                            break;
                        }
                        // Keep the byte at index zero as the header for the next iteration.
                        data = &data[1..];
                    }
                    let (payload, tail) = data.split_at_checked(len)?;
                    if !payload.starts_with(
                        b"\xdc\x45\xe9\xbd\xe6\xd9\x48\xb7\x96\x2c\xd8\x20\xd9\x23\xee\xef",
                    ) {
                        return None; // x264's encoder information UUID.
                    }
                    data = tail;
                }
            }
            0x65 => {
                let data = rbsp(nal, 0x65)?;
                let mut r = Bits::new(&data);
                if (r.ue()? == 0) == idr || !matches!(r.ue()?, 2 | 7) || r.ue()? != 0 {
                    return None;
                }
                idr = true;
            }
            _ => return None,
        }
        b = remaining;
    }
    idr.then_some(())
}

fn aac_entry(b: &[u8]) -> Checked<Value> {
    if b.get(..16)? != b"\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0"
        || be16(b, 18)? != 16
        || be32(b, 20)? != 0
        || be16(b, 26)? != 0
    {
        return None;
    }
    let items = boxes(b.get(28..)?, &[*b"esds", *b"btrt"])?;
    let esds = get(&items, *b"esds")?;
    if esds.get(..4)? != [0; 4] || get(&items, *b"btrt").is_some_and(|b| b.len() != 12) {
        return None;
    }
    let (es, tail) = descriptor(&esds[4..], 3)?;
    if !tail.is_empty() || es.get(2) != Some(&0) {
        return None;
    }
    let (decoder, tail) = descriptor(es.get(3..)?, 4)?;
    let (sl, tail) = descriptor(tail, 6)?;
    if !tail.is_empty() || sl != [2] || decoder.get(..2)? != [0x40, 0x15] {
        return None;
    }
    let (asc, tail) = descriptor(decoder.get(13..)?, 5)?;
    if !tail.is_empty() || !matches!(asc.len(), 2 | 5) {
        return None;
    }
    let mut r = Bits::new(asc);
    if r.get(5)? != 2 {
        return None; // MPEG-4 AAC Low Complexity only, no implicit HE-AAC.
    }
    let rate = *[
        96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
        8_000, 7_350,
    ]
    .get(usize::try_from(r.get(4)?).ok()?)?;
    let channels = r.get(4)?;
    if r.get(3)? != 0 || be32(b, 24)? != rate << 16 || !matches!(be16(b, 16)?, 1 | 2) {
        return None;
    }
    if asc.len() == 5 && (r.get(11)? != 0x2b7 || r.get(5)? != 5 || r.get(8)? != 0) {
        return None;
    }
    let layout = match channels {
        1 => "mono",
        2 => "stereo",
        _ => return None,
    };
    Some(
        json!({"codec_type": "audio", "codec_name": "aac", "profile": "LC", "channels": channels,
        "channel_layout": layout, "sample_rate": rate}),
    )
}

fn descriptor(mut b: &[u8], tag: u8) -> Checked<(&[u8], &[u8])> {
    if *b.first()? != tag {
        return None;
    }
    b = b.get(1..)?;
    let mut size = 0;
    for _ in 0..4 {
        let (&len, tail) = b.split_first()?;
        b = tail;
        size = (size << 7) | usize::from(len & 0x7f);
        if len & 0x80 == 0 {
            return b.split_at_checked(size);
        }
    }
    None
}

fn check_avc_timing(stts: &[u8], scale: u32, fps: (u32, u32)) -> Checked<()> {
    let rows = table_entries(stts, 8)?;
    let period = u64::from(scale) * u64::from(fps.1);
    let time = |delta| u64::from(delta) * u64::from(fps.0);
    match rows.len() {
        8 if time(be32(rows, 4)?) == period => Some(()),
        // The first frame can carry the small codec-delay adjustment with edit lists off.
        16 if be32(rows, 0)? == 1
            && time(be32(rows, 4)?).abs_diff(period) < period
            && time(be32(rows, 12)?) == period =>
        {
            Some(())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate, matchers::method};

    #[test]
    fn rejects_malformed_metadata_and_non_avc_video() {
        assert!(box_header(b"\0\0\0\x04moov").is_none());
        assert!(box_header(b"\0\0\0\x01moov").is_none());
        assert!(boxes(b"\0\0\0\xffmoov", &[*b"moov"]).is_none());
        assert!(boxes(b"\0\0\0\x08dvcC", &[*b"avcC"]).is_none());
        assert!(avcc(b"\x01\x64\x00\x0d\xff\xe1\x7f\xff").is_none());
    }

    #[tokio::test]
    async fn preserves_range_denial_and_skips_unknown_extensions() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429))
            .expect(1)
            .mount(&server)
            .await;
        let mut reader = AsyncRangeReader::http(&server.uri(), "Fixture", 32).unwrap();
        assert_eq!(
            probe_native(&mut reader, "video.ts").await.unwrap_err(),
            "unsupported native container"
        );
        assert_eq!(
            probe_native(&mut reader, "video.mp4").await.unwrap_err(),
            super::super::reader::UPSTREAM_DENIED
        );
    }

    #[tokio::test]
    async fn jumps_to_tail_metadata_without_scanning_video_payload() {
        const TAIL: u64 = 5 * 1024 * 1024 * 1024;
        const TOTAL: u64 = TAIL + 8;
        struct TailFixture;
        impl Respond for TailFixture {
            fn respond(&self, request: &Request) -> ResponseTemplate {
                let range = request.headers["range"].to_str().unwrap();
                let (start, end) = range
                    .strip_prefix("bytes=")
                    .unwrap()
                    .split_once('-')
                    .unwrap();
                let start: u64 = start.parse().unwrap();
                let end: u64 = end.parse().unwrap();
                let mut bytes = vec![0; usize::try_from(end - start + 1).unwrap()];
                match start {
                    0 => {
                        bytes[..16].copy_from_slice(b"\0\0\0\x10ftypisom\0\0\0\0");
                        bytes[16..24].copy_from_slice(b"\0\0\0\x01mdat");
                        bytes[24..32].copy_from_slice(&(TAIL - 16).to_be_bytes());
                    }
                    TAIL => bytes.copy_from_slice(b"\0\0\0\x08moov"),
                    _ => panic!("unexpected read into mdat at {start}"),
                }
                ResponseTemplate::new(206)
                    .insert_header(
                        "Content-Range",
                        format!("bytes {start}-{end}/{TOTAL}").as_str(),
                    )
                    .set_body_bytes(bytes)
            }
        }
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(TailFixture)
            .expect(2)
            .mount(&server)
            .await;
        let mut reader = AsyncRangeReader::http(&server.uri(), "Fixture", TOTAL).unwrap();
        assert_eq!(
            probe_native(&mut reader, "video.mp4").await.unwrap_err(),
            INCOMPLETE
        );
    }
}
