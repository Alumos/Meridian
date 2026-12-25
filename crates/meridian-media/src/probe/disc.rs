//! Blu-ray disc images (`.iso`): a minimal read-only UDF walk (ECMA-167 / OSTA UDF up to 2.50,
//! metadata partition included) to `BDMV/PLAYLIST` and `BDMV/CLIPINF`, then the main playlist's
//! duration and chapters and its main clip's streams, reported as `ffprobe`-shaped JSON.

use bytes::{Bytes, BytesMut};
use serde_json::{Value, json};

use super::reader::{AsyncRangeReader, UPSTREAM_DENIED};

const SECTOR: u64 = 2048;
/// Playlists read at most; discs padded with hundreds of decoys are left to the file name.
const MAX_PLAYLISTS: usize = 100;
const MAX_SMALL_FILE: u64 = 64 * 1024;
const MAX_DIRECTORY: u64 = 256 * 1024;
/// Playlist and clip times tick at 45 kHz.
const TICKS: u64 = 45_000;
/// `format_long_name` of the JSON built here, so callers can tell a disc result apart.
pub(super) const DISC_FORMAT_LONG_NAME: &str = "Blu-ray disc image (BDMV)";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DiscError {
    /// The upstream refused the ranged read (401/403/429 …).
    Denied,
    /// Reading stopped midway: network or local I/O.
    Io(&'static str),
    /// A DVD (`VIDEO_TS`) image.
    Dvd,
    /// Not a readable Blu-ray image, or it needs more than the read budget.
    Unsupported(&'static str),
}

type Res<T> = Result<T, DiscError>;

const fn bad<T>(reason: &'static str) -> Res<T> {
    Err(DiscError::Unsupported(reason))
}

fn from_reader(reason: &'static str) -> DiscError {
    match reason {
        UPSTREAM_DENIED => DiscError::Denied,
        "range read budget exceeded" | "range outside byte budget or file" | "invalid range" => {
            DiscError::Unsupported("需要读取的数据超出预算")
        }
        other => DiscError::Io(other),
    }
}

fn take(b: &[u8], pos: usize, n: usize) -> Res<&[u8]> {
    pos.checked_add(n)
        .and_then(|end| b.get(pos..end))
        .ok_or(DiscError::Unsupported("结构被截断"))
}

fn byte(b: &[u8], pos: usize) -> Res<u8> {
    Ok(take(b, pos, 1)?[0])
}

fn le16(b: &[u8], pos: usize) -> Res<u16> {
    let s = take(b, pos, 2)?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn le32(b: &[u8], pos: usize) -> Res<u32> {
    let s = take(b, pos, 4)?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn le64(b: &[u8], pos: usize) -> Res<u64> {
    let s = take(b, pos, 8)?;
    let mut a = [0; 8];
    a.copy_from_slice(s);
    Ok(u64::from_le_bytes(a))
}

fn be16(b: &[u8], pos: usize) -> Res<u16> {
    super::be16(b, pos).ok_or(DiscError::Unsupported("结构被截断"))
}

fn be32(b: &[u8], pos: usize) -> Res<u32> {
    super::be32(b, pos).ok_or(DiscError::Unsupported("结构被截断"))
}

fn index(n: u64) -> Res<usize> {
    usize::try_from(n).map_err(|_| DiscError::Unsupported("长度溢出"))
}

/// Identifier of a descriptor tag whose checksum holds (ECMA-167 3/7.2).
fn tag_id(b: &[u8]) -> Option<u16> {
    let head = b.get(..16)?;
    let sum = head
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != 4)
        .fold(0u8, |acc, (_, v)| acc.wrapping_add(*v));
    (sum == head[4]).then(|| u16::from_le_bytes([head[0], head[1]]))
}

#[derive(Clone, Copy, Debug)]
struct LongAd {
    len: u32,
    lbn: u32,
    part: u16,
}

fn long_ad(b: &[u8], pos: usize) -> Res<LongAd> {
    Ok(LongAd {
        len: le32(b, pos)? & 0x3FFF_FFFF,
        lbn: le32(b, pos + 4)?,
        part: le16(b, pos + 8)?,
    })
}

enum PartMap {
    Physical {
        start: u32,
    },
    /// UDF 2.50 metadata partition: its blocks live in the metadata file's extents.
    Metadata {
        start: u32,
        extents: Vec<(u32, u32)>,
    },
}

struct Entry {
    is_dir: bool,
    size: u64,
    data: EntryData,
}

enum EntryData {
    Embedded(Bytes),
    Extents(Vec<LongAd>),
}

/// A File Entry or Extended File Entry; `part` is where it sits, for short allocation descriptors.
fn parse_entry(b: &[u8], part: u16) -> Res<Entry> {
    let (lengths_at, ea_start) = match tag_id(b) {
        Some(261) => (168, 176),
        Some(266) => (208, 216),
        _ => return bad("文件条目损坏"),
    };
    let file_type = byte(b, 27)?;
    let ad_type = le16(b, 34)? & 7;
    let size = le64(b, 56)?;
    let ea_len = index(le32(b, lengths_at)?.into())?;
    let ad_len = index(le32(b, lengths_at + 4)?.into())?;
    let ads = take(b, ea_start + ea_len, ad_len)?;
    let data = match ad_type {
        0 | 1 => {
            let width = if ad_type == 0 { 8 } else { 16 };
            let mut extents = Vec::new();
            for chunk in ads.chunks_exact(width) {
                let raw = le32(chunk, 0)?;
                let len = raw & 0x3FFF_FFFF;
                if len == 0 {
                    break;
                }
                match raw >> 30 {
                    0 => {}
                    3 => return bad("分配描述符过多"),
                    _ => return bad("文件含未记录区段"),
                }
                extents.push(if ad_type == 0 {
                    LongAd {
                        len,
                        lbn: le32(chunk, 4)?,
                        part,
                    }
                } else {
                    long_ad(chunk, 0)?
                });
            }
            EntryData::Extents(extents)
        }
        3 => EntryData::Embedded(Bytes::copy_from_slice(ads)),
        _ => return bad("不支持的分配描述符"),
    };
    Ok(Entry {
        is_dir: file_type == 4,
        size,
        data,
    })
}

/// OSTA compressed Unicode (UDF 2.1.1).
fn dstring(b: &[u8]) -> String {
    match b.split_first() {
        Some((8 | 254, rest)) => rest.iter().map(|&c| char::from(c)).collect(),
        Some((16 | 255, rest)) => char::decode_utf16(
            rest.chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]])),
        )
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect(),
        _ => String::new(),
    }
}

struct DirEntry {
    name: String,
    is_dir: bool,
    icb: LongAd,
}

/// File Identifier Descriptors of one directory, without parent and deleted entries.
fn parse_fids(data: &[u8]) -> Res<Vec<DirEntry>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + 38 <= data.len() {
        let d = &data[pos..];
        if tag_id(d) != Some(257) {
            return bad("目录项损坏");
        }
        let characteristics = byte(d, 18)?;
        let name_len = usize::from(byte(d, 19)?);
        let icb = long_ad(d, 20)?;
        let iu_len = usize::from(le16(d, 36)?);
        let name = take(d, 38 + iu_len, name_len)?;
        if characteristics & 0x0C == 0 {
            out.push(DirEntry {
                name: dstring(name),
                is_dir: characteristics & 0x02 != 0,
                icb,
            });
        }
        pos += (38 + iu_len + name_len + 3) & !3;
    }
    Ok(out)
}

fn find<'a>(list: &'a [DirEntry], name: &str, dir: bool) -> Option<&'a DirEntry> {
    list.iter()
        .find(|e| e.is_dir == dir && e.name.eq_ignore_ascii_case(name))
}

struct Udf<'r> {
    reader: &'r mut AsyncRangeReader,
    maps: Vec<PartMap>,
    fsd: LongAd,
}

impl<'r> Udf<'r> {
    async fn open(reader: &'r mut AsyncRangeReader) -> Res<Self> {
        let total = reader.len() / SECTOR;
        if total < 258 {
            return bad("镜像太小");
        }
        let vrs = reader
            .read(16 * SECTOR, index(16 * SECTOR)?)
            .await
            .map_err(from_reader)?;
        let nsr = vrs
            .chunks_exact(index(SECTOR)?)
            .map(|d| &d[1..6])
            .take_while(|id| *id != b"TEA01")
            .any(|id| id == b"NSR02" || id == b"NSR03");
        if !nsr {
            return bad("不是 UDF 镜像");
        }

        let mut anchor = None;
        for sector in [256, total - 1, total - 257] {
            let d = reader
                .read(sector * SECTOR, 512)
                .await
                .map_err(from_reader)?;
            if tag_id(&d) == Some(2) {
                anchor = Some(d);
                break;
            }
        }
        let anchor = anchor.ok_or(DiscError::Unsupported("找不到 UDF 锚点"))?;

        let mut last_err = DiscError::Unsupported("卷描述符序列不完整");
        for at in [16, 24] {
            let (len, loc) = (le32(&anchor, at)?, le32(&anchor, at + 4)?);
            match Self::volume(reader, len, loc).await {
                Ok((maps, fsd)) => return Ok(Self { reader, maps, fsd }),
                Err(err @ (DiscError::Denied | DiscError::Io(_))) => return Err(err),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }

    /// Partition maps and the File Set Descriptor address from one Volume Descriptor Sequence.
    async fn volume(
        reader: &mut AsyncRangeReader,
        len: u32,
        loc: u32,
    ) -> Res<(Vec<PartMap>, LongAd)> {
        let sectors = (u64::from(len) / SECTOR).clamp(1, 32);
        let data = reader
            .read(u64::from(loc) * SECTOR, index(sectors * SECTOR)?)
            .await
            .map_err(from_reader)?;
        let mut partitions = Vec::new();
        let mut lvd = None;
        for d in data.chunks_exact(index(SECTOR)?) {
            match tag_id(d) {
                Some(5) => partitions.push((le16(d, 22)?, le32(d, 188)?)),
                Some(6) => lvd = Some(d),
                Some(8) => break,
                _ => {}
            }
        }
        let lvd = lvd.ok_or(DiscError::Unsupported("缺少逻辑卷描述符"))?;
        if le32(lvd, 212)? != 2048 {
            return bad("逻辑块大小不是 2048");
        }
        let fsd = long_ad(lvd, 248)?;
        let start_of = |number: u16| {
            partitions
                .iter()
                .find(|(n, _)| *n == number)
                .map(|(_, start)| *start)
                .ok_or(DiscError::Unsupported("分区映射指向不存在的分区"))
        };
        let mut maps = Vec::new();
        let mut pos = 440;
        for _ in 0..le32(lvd, 268)?.min(8) {
            let kind = byte(lvd, pos)?;
            let map_len = usize::from(byte(lvd, pos + 1)?);
            match kind {
                1 => maps.push(PartMap::Physical {
                    start: start_of(le16(lvd, pos + 4)?)?,
                }),
                2 => {
                    let ident = take(lvd, pos + 5, 23)?;
                    let start = start_of(le16(lvd, pos + 38)?)?;
                    if ident.starts_with(b"*UDF Metadata Partition") {
                        let mut extents = None;
                        for file in [le32(lvd, pos + 40)?, le32(lvd, pos + 44)?] {
                            let sector = u64::from(start) + u64::from(file);
                            let d = reader
                                .read(sector * SECTOR, index(SECTOR)?)
                                .await
                                .map_err(from_reader)?;
                            if let Ok(Entry {
                                data: EntryData::Extents(list),
                                ..
                            }) = parse_entry(&d, 0)
                                && !list.is_empty()
                            {
                                extents = Some(list.iter().map(|e| (e.lbn, e.len)).collect());
                                break;
                            }
                        }
                        maps.push(PartMap::Metadata {
                            start,
                            extents: extents.ok_or(DiscError::Unsupported("元数据文件损坏"))?,
                        });
                    } else if ident.starts_with(b"*UDF Sparable Partition") {
                        maps.push(PartMap::Physical { start });
                    } else {
                        return bad("不支持的分区类型");
                    }
                }
                _ => return bad("未知的分区映射"),
            }
            if map_len == 0 {
                return bad("分区映射损坏");
            }
            pos += map_len;
        }
        Ok((maps, fsd))
    }

    /// Absolute byte runs for `len` bytes starting `offset` bytes into block `lbn` of `part`.
    fn runs(&self, part: u16, lbn: u32, offset: u64, len: u64) -> Res<Vec<(u64, u64)>> {
        let mut want = u64::from(lbn) * SECTOR + offset;
        match self.maps.get(usize::from(part)) {
            Some(PartMap::Physical { start }) => Ok(vec![(u64::from(*start) * SECTOR + want, len)]),
            Some(PartMap::Metadata { start, extents }) => {
                let mut out = Vec::new();
                let mut left = len;
                let mut base = 0;
                for &(ext_lbn, ext_len) in extents {
                    let ext_len = u64::from(ext_len);
                    if left > 0 && want < base + ext_len {
                        let inner = want - base;
                        let n = (ext_len - inner).min(left);
                        out.push(((u64::from(*start) + u64::from(ext_lbn)) * SECTOR + inner, n));
                        want += n;
                        left -= n;
                    }
                    base += ext_len;
                }
                if left > 0 {
                    return bad("元数据分区越界");
                }
                Ok(out)
            }
            None => bad("分区引用无效"),
        }
    }

    async fn read_runs(&mut self, runs: Vec<(u64, u64)>) -> Res<Bytes> {
        if let [(at, n)] = runs[..] {
            return self.reader.read(at, index(n)?).await.map_err(from_reader);
        }
        let mut out = BytesMut::new();
        for (at, n) in runs {
            out.extend_from_slice(&self.reader.read(at, index(n)?).await.map_err(from_reader)?);
        }
        Ok(out.freeze())
    }

    async fn entry(&mut self, icb: LongAd) -> Res<Entry> {
        let runs = self.runs(icb.part, icb.lbn, 0, SECTOR)?;
        let d = self.read_runs(runs).await?;
        parse_entry(&d, icb.part)
    }

    async fn read_file(&mut self, entry: &Entry, offset: u64, len: u64) -> Res<Bytes> {
        let end = offset
            .checked_add(len)
            .filter(|end| *end <= entry.size)
            .ok_or(DiscError::Unsupported("读取超出文件长度"))?;
        let extents = match &entry.data {
            EntryData::Embedded(data) => {
                return data
                    .get(index(offset)?..index(end)?)
                    .map(Bytes::copy_from_slice)
                    .ok_or(DiscError::Unsupported("内嵌数据被截断"));
            }
            EntryData::Extents(extents) => extents,
        };
        let mut runs = Vec::new();
        let mut base = 0;
        for ext in extents {
            let ext_len = u64::from(ext.len);
            if offset < base + ext_len && end > base {
                let from = offset.max(base) - base;
                let to = end.min(base + ext_len) - base;
                runs.extend(self.runs(ext.part, ext.lbn, from, to - from)?);
            }
            base += ext_len;
        }
        let data = self.read_runs(runs).await?;
        if data.len() as u64 != len {
            return bad("文件区段不完整");
        }
        Ok(data)
    }

    async fn list(&mut self, icb: LongAd) -> Res<Vec<DirEntry>> {
        let entry = self.entry(icb).await?;
        if !entry.is_dir || entry.size > MAX_DIRECTORY {
            return bad("目录条目异常");
        }
        let data = self.read_file(&entry, 0, entry.size).await?;
        parse_fids(&data)
    }

    async fn root(&mut self) -> Res<Vec<DirEntry>> {
        let runs = self.runs(self.fsd.part, self.fsd.lbn, 0, SECTOR)?;
        let fsd = self.read_runs(runs).await?;
        if tag_id(&fsd) != Some(256) {
            return bad("文件集描述符损坏");
        }
        self.list(long_ad(&fsd, 400)?).await
    }
}

/// Reads a Blu-ray image's main playlist and clip streams as `ffprobe`-shaped JSON.
pub(super) async fn probe_disc(reader: &mut AsyncRangeReader) -> Res<Value> {
    let mut udf = Udf::open(reader).await?;
    let top = udf.root().await?;
    let Some(bdmv) = find(&top, "BDMV", true) else {
        return if find(&top, "VIDEO_TS", true).is_some() {
            Err(DiscError::Dvd)
        } else {
            bad("没有 BDMV 目录")
        };
    };
    let bdmv = udf.list(bdmv.icb).await?;
    let (Some(playlist_dir), Some(clip_dir)) = (
        find(&bdmv, "PLAYLIST", true).map(|e| e.icb),
        find(&bdmv, "CLIPINF", true).map(|e| e.icb),
    ) else {
        return bad("BDMV 缺少 PLAYLIST 或 CLIPINF");
    };

    let mut names: Vec<DirEntry> = udf
        .list(playlist_dir)
        .await?
        .into_iter()
        .filter(|e| !e.is_dir && e.name.to_ascii_lowercase().ends_with(".mpls"))
        .collect();
    names.sort_by(|a, b| a.name.cmp(&b.name));
    names.truncate(MAX_PLAYLISTS);
    let mut playlists = Vec::new();
    for item in names {
        let entry = udf.entry(item.icb).await?;
        if !(20..=MAX_SMALL_FILE).contains(&entry.size) {
            continue;
        }
        let data = udf.read_file(&entry, 0, entry.size).await?;
        if let Some(playlist) = parse_mpls(&item.name, &data) {
            playlists.push(playlist);
        }
    }
    let main = pick_main(&playlists).ok_or(DiscError::Unsupported("没有可用的播放列表"))?;

    let clip_name = format!("{}.clpi", main.main_clip());
    let clips = udf.list(clip_dir).await?;
    let clip = find(&clips, &clip_name, false).ok_or(DiscError::Unsupported("缺少主片段信息"))?;
    let entry = udf.entry(clip.icb).await?;
    let head = udf.read_file(&entry, 0, entry.size.min(24)).await?;
    if head.get(..4) != Some(b"HDMV") {
        return bad("片段信息格式不对");
    }
    let program = u64::from(be32(&head, 12)?);
    let cpi = u64::from(be32(&head, 16)?);
    let end = (if cpi > program { cpi } else { entry.size }).min(entry.size);
    if program == 0 || program >= end {
        return bad("片段信息缺少节目表");
    }
    let program = udf
        .read_file(&entry, program, (end - program).min(MAX_SMALL_FILE))
        .await?;
    let streams = parse_program_info(&program)?;
    Ok(build_json(main, &streams))
}

struct PlayItem {
    clip: String,
    in_time: u32,
    out_time: u32,
}

impl PlayItem {
    fn ticks(&self) -> u64 {
        u64::from(self.out_time - self.in_time)
    }
}

struct Playlist {
    name: String,
    items: Vec<PlayItem>,
    /// Entry marks: play item index and its timestamp.
    marks: Vec<(usize, u32)>,
}

impl Playlist {
    fn ticks(&self) -> u64 {
        self.items.iter().map(PlayItem::ticks).sum()
    }

    /// Decoy playlists replay the same segment to look longest.
    fn repeats_items(&self) -> bool {
        self.items.iter().enumerate().any(|(i, a)| {
            self.items[..i]
                .iter()
                .any(|b| a.clip == b.clip && a.in_time < b.out_time && b.in_time < a.out_time)
        })
    }

    /// The clip that plays longest, whose streams describe the title.
    fn main_clip(&self) -> &str {
        let mut best: (&str, u64) = ("", 0);
        for item in &self.items {
            let total: u64 = self
                .items
                .iter()
                .filter(|other| other.clip == item.clip)
                .map(PlayItem::ticks)
                .sum();
            if total > best.1 {
                best = (&item.clip, total);
            }
        }
        best.0
    }
}

/// Movie playlist (`.mpls`): play items and entry marks; `None` when malformed.
fn parse_mpls(name: &str, b: &[u8]) -> Option<Playlist> {
    if b.get(..4)? != b"MPLS" {
        return None;
    }
    let list = index(be32(b, 8).ok()?.into()).ok()?;
    let count = be16(b, list + 6).ok()?;
    let mut pos = list + 10;
    let mut items = Vec::new();
    for _ in 0..count {
        let len = usize::from(be16(b, pos).ok()?);
        let clip = take(b, pos + 2, 5).ok()?;
        if !clip.iter().all(u8::is_ascii_alphanumeric) {
            return None;
        }
        let (in_time, out_time) = (be32(b, pos + 14).ok()?, be32(b, pos + 18).ok()?);
        if out_time < in_time {
            return None;
        }
        items.push(PlayItem {
            clip: String::from_utf8_lossy(clip).into_owned(),
            in_time,
            out_time,
        });
        pos += 2 + len;
    }
    let mut marks = Vec::new();
    let mark_at = index(be32(b, 12).ok()?.into()).ok()?;
    if mark_at > 0 {
        let count = be16(b, mark_at + 4).ok()?;
        for i in 0..usize::from(count) {
            let at = mark_at + 6 + 14 * i;
            let item = usize::from(be16(b, at + 2).ok()?);
            if byte(b, at + 1).ok()? == 1 && item < items.len() {
                marks.push((item, be32(b, at + 4).ok()?));
            }
        }
    }
    Some(Playlist {
        name: name.to_owned(),
        items,
        marks,
    })
}

/// The feature: the longest playlist that does not replay a segment; ties go to fewer play
/// items, then the lower file name.
fn pick_main(playlists: &[Playlist]) -> Option<&Playlist> {
    let rank = |a: &&Playlist, b: &&Playlist| {
        a.ticks()
            .cmp(&b.ticks())
            .then(b.items.len().cmp(&a.items.len()))
            .then(b.name.cmp(&a.name))
    };
    let usable = playlists.iter().filter(|p| p.ticks() > 0);
    usable
        .clone()
        .filter(|p| !p.repeats_items())
        .max_by(rank)
        .or_else(|| usable.max_by(rank))
}

struct ClipStream {
    pid: u16,
    coding: u8,
    /// Stream coding info after the coding type byte.
    attrs: Vec<u8>,
}

/// Clip information (`.clpi`) program info: the streams of its largest program sequence.
fn parse_program_info(b: &[u8]) -> Res<Vec<ClipStream>> {
    let sequences = byte(b, 5)?;
    let mut pos = 6;
    let mut best = Vec::new();
    for _ in 0..sequences {
        let count = byte(b, pos + 6)?;
        pos += 8;
        let mut streams = Vec::new();
        for _ in 0..count {
            let pid = be16(b, pos)?;
            let len = usize::from(byte(b, pos + 2)?);
            let info = take(b, pos + 3, len)?;
            if let Some((&coding, attrs)) = info.split_first() {
                streams.push(ClipStream {
                    pid,
                    coding,
                    attrs: attrs.to_vec(),
                });
            }
            pos += 3 + len;
        }
        if streams.len() > best.len() {
            best = streams;
        }
    }
    if best.is_empty() {
        return bad("节目表为空");
    }
    Ok(best)
}

const HEVC: u8 = 0x24;
/// Packet id the Dolby Vision enhancement layer uses next to the base layer.
const DV_ENHANCEMENT_PID: u16 = 0x1015;

fn hevc_range(s: &ClipStream) -> Option<u8> {
    if s.coding == HEVC {
        s.attrs.get(2).map(|b| b >> 4)
    } else {
        None
    }
}

fn language(b: Option<&[u8]>) -> Option<String> {
    let b = b?;
    (b.len() == 3 && b.iter().all(u8::is_ascii_alphabetic))
        .then(|| String::from_utf8_lossy(b).to_ascii_lowercase())
}

fn video_json(s: &ClipStream, dolby_vision: bool) -> Option<Value> {
    let codec = match s.coding {
        0x01 => "mpeg1video",
        0x02 => "mpeg2video",
        0x1B => "h264",
        HEVC => "hevc",
        0xEA => "vc1",
        _ => return None,
    };
    let mut v = json!({"codec_type": "video", "codec_name": codec});
    let first = s.attrs.first().copied().unwrap_or(0);
    let size = match first >> 4 {
        1 => Some((720, 480, true)),
        2 => Some((720, 576, true)),
        3 => Some((720, 480, false)),
        4 => Some((1920, 1080, true)),
        5 => Some((1280, 720, false)),
        6 => Some((1920, 1080, false)),
        7 => Some((720, 576, false)),
        8 => Some((3840, 2160, false)),
        _ => None,
    };
    if let Some((width, height, interlaced)) = size {
        v["width"] = json!(width);
        v["height"] = json!(height);
        v["field_order"] = json!(if interlaced { "tt" } else { "progressive" });
    }
    let rate = match first & 0x0F {
        1 => Some("24000/1001"),
        2 => Some("24/1"),
        3 => Some("25/1"),
        4 => Some("30000/1001"),
        6 => Some("50/1"),
        7 => Some("60000/1001"),
        _ => None,
    };
    if let Some(rate) = rate {
        v["avg_frame_rate"] = json!(rate);
        v["r_frame_rate"] = json!(rate);
    }
    match s.attrs.get(1).map(|b| b >> 4) {
        Some(2) => v["display_aspect_ratio"] = json!("4:3"),
        Some(3) => v["display_aspect_ratio"] = json!("16:9"),
        _ => {}
    }
    if s.coding == HEVC {
        // HEVC exists only on Ultra HD discs, which are always 10-bit.
        v["profile"] = json!("Main 10");
        v["pix_fmt"] = json!("yuv420p10le");
        match s.attrs.get(2).map(|b| b & 0x0F) {
            Some(1) => {
                v["color_primaries"] = json!("bt709");
                v["color_space"] = json!("bt709");
            }
            Some(2) => {
                v["color_primaries"] = json!("bt2020");
                v["color_space"] = json!("bt2020nc");
            }
            _ => {}
        }
        // A disc's Dolby Vision base layer is HDR10 (profile 7).
        if dolby_vision || hevc_range(s) == Some(1) {
            v["color_transfer"] = json!("smpte2084");
        }
        if dolby_vision {
            v["side_data_list"] =
                json!([{"side_data_type": "DOVI configuration record", "dv_profile": 7}]);
        }
    } else {
        v["pix_fmt"] = json!("yuv420p");
    }
    Some(v)
}

fn audio_json(s: &ClipStream) -> Option<Value> {
    let (codec, profile) = match s.coding {
        0x80 => ("pcm_bluray", None),
        0x81 => ("ac3", None),
        0x82 => ("dts", None),
        0x83 => ("truehd", None),
        0x84 | 0xA1 => ("eac3", None),
        0x85 => ("dts", Some("DTS-HD HRA")),
        0x86 => ("dts", Some("DTS-HD MA")),
        0xA2 => ("dts", Some("DTS Express")),
        _ => return None,
    };
    let mut v = json!({"codec_type": "audio", "codec_name": codec});
    if let Some(profile) = profile {
        v["profile"] = json!(profile);
    }
    let first = s.attrs.first().copied().unwrap_or(0);
    // Multichannel does not say how many channels; leave that to the file name.
    match first >> 4 {
        1 => {
            v["channels"] = json!(1);
            v["channel_layout"] = json!("mono");
        }
        3 => {
            v["channels"] = json!(2);
            v["channel_layout"] = json!("stereo");
        }
        _ => {}
    }
    let rate = match first & 0x0F {
        1 => Some("48000"),
        4 | 14 => Some("96000"),
        5 | 12 => Some("192000"),
        _ => None,
    };
    if let Some(rate) = rate {
        v["sample_rate"] = json!(rate);
    }
    if let Some(lang) = language(s.attrs.get(1..4)) {
        v["tags"] = json!({"language": lang});
    }
    Some(v)
}

fn subtitle_json(s: &ClipStream) -> Option<Value> {
    let (codec, lang) = match s.coding {
        0x90 => ("hdmv_pgs_subtitle", s.attrs.get(..3)),
        0x92 => ("hdmv_text_subtitle", s.attrs.get(1..4)),
        _ => return None,
    };
    let mut v = json!({"codec_type": "subtitle", "codec_name": codec});
    if let Some(lang) = language(lang) {
        v["tags"] = json!({"language": lang});
    }
    Some(v)
}

/// `seconds.micros`, as `ffprobe` prints times.
fn seconds(ticks: u64) -> String {
    format!("{}.{:06}", ticks / TICKS, ticks % TICKS * 1_000_000 / TICKS)
}

fn chapters(playlist: &Playlist) -> Vec<Value> {
    let total = playlist.ticks();
    let mut offsets = Vec::with_capacity(playlist.items.len());
    let mut at = 0;
    for item in &playlist.items {
        offsets.push(at);
        at += item.ticks();
    }
    let mut starts: Vec<u64> = playlist
        .marks
        .iter()
        .filter_map(|&(i, ts)| {
            let item = &playlist.items[i];
            (item.in_time..item.out_time)
                .contains(&ts)
                .then(|| offsets[i] + u64::from(ts - item.in_time))
        })
        .collect();
    starts.sort_unstable();
    starts.dedup();
    starts
        .iter()
        .enumerate()
        .map(|(id, &start)| {
            let end = starts.get(id + 1).copied().unwrap_or(total);
            json!({
                "id": id,
                "time_base": "1/45000",
                "start": start,
                "start_time": seconds(start),
                "end": end,
                "end_time": seconds(end),
            })
        })
        .collect()
}

fn build_json(playlist: &Playlist, clip: &[ClipStream]) -> Value {
    let hevc: Vec<&ClipStream> = clip.iter().filter(|s| s.coding == HEVC).collect();
    let is_enhancement = |s: &ClipStream| {
        hevc.len() > 1
            && !std::ptr::eq(s, hevc[0])
            && (s.pid == DV_ENHANCEMENT_PID || hevc_range(s) == Some(2))
    };
    let dolby_vision =
        clip.iter().any(is_enhancement) || (hevc.len() == 1 && hevc_range(hevc[0]) == Some(2));
    let mut streams = Vec::new();
    for s in clip {
        if is_enhancement(s) {
            continue;
        }
        let stream = video_json(
            s,
            dolby_vision && hevc.first().is_some_and(|b| std::ptr::eq(s, *b)),
        )
        .or_else(|| audio_json(s))
        .or_else(|| subtitle_json(s));
        if let Some(mut stream) = stream {
            stream["index"] = json!(streams.len());
            stream["id"] = json!(format!("0x{:x}", s.pid));
            stream["disposition"] = json!({"default": 0, "forced": 0});
            streams.push(stream);
        }
    }
    json!({
        "format": {
            "format_name": "mpegts",
            "format_long_name": DISC_FORMAT_LONG_NAME,
            "duration": seconds(playlist.ticks()),
            "nb_streams": streams.len(),
            "tags": {"title": format!("BDMV/PLAYLIST/{}", playlist.name)},
        },
        "streams": streams,
        "chapters": chapters(playlist),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::parse_ffprobe_json;

    const PART_START: usize = 300;
    const SECTOR_BYTES: usize = 2048;

    fn seal(d: &mut [u8], id: u16, location: u32) {
        d[0..2].copy_from_slice(&id.to_le_bytes());
        d[2..4].copy_from_slice(&3u16.to_le_bytes());
        d[12..16].copy_from_slice(&location.to_le_bytes());
        d[4] = 0;
        d[4] = d[..16]
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 4)
            .fold(0u8, |acc, (_, v)| acc.wrapping_add(*v));
    }

    fn put32(d: &mut [u8], at: usize, v: u32) {
        d[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn put16(d: &mut [u8], at: usize, v: u16) {
        d[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }

    enum Ads<'a> {
        Short(&'a [(u32, u32)]),
        Long(&'a [(u32, u32, u16)]),
        Embedded(&'a [u8]),
    }

    fn file_entry(extended: bool, file_type: u8, size: u64, ads: &Ads) -> Vec<u8> {
        let mut d = vec![0; SECTOR_BYTES];
        let (lengths_at, base) = if extended { (208, 216) } else { (168, 176) };
        d[27] = file_type;
        let (ad_type, body) = match ads {
            Ads::Short(list) => (
                0,
                list.iter()
                    .flat_map(|(len, lbn)| [len.to_le_bytes(), lbn.to_le_bytes()].concat())
                    .collect::<Vec<u8>>(),
            ),
            Ads::Long(list) => (
                1,
                list.iter()
                    .flat_map(|(len, lbn, part)| {
                        let mut a = [len.to_le_bytes(), lbn.to_le_bytes()].concat();
                        a.extend_from_slice(&part.to_le_bytes());
                        a.extend_from_slice(&[0; 6]);
                        a
                    })
                    .collect(),
            ),
            Ads::Embedded(data) => (3, data.to_vec()),
        };
        put16(&mut d, 34, ad_type);
        d[56..64].copy_from_slice(&size.to_le_bytes());
        put32(&mut d, lengths_at + 4, u32::try_from(body.len()).unwrap());
        d[base..base + body.len()].copy_from_slice(&body);
        seal(&mut d, if extended { 266 } else { 261 }, 0);
        d
    }

    fn fid(name: Option<&str>, dir: bool, lbn: u32, part: u16) -> Vec<u8> {
        let name: Vec<u8> = name.map_or_else(Vec::new, |n| {
            let mut v = vec![8];
            v.extend_from_slice(n.as_bytes());
            v
        });
        let len = (38 + name.len() + 3) & !3;
        let mut d = vec![0; len];
        d[18] = (u8::from(dir) * 2) | (u8::from(name.is_empty()) * 8);
        d[19] = u8::try_from(name.len()).unwrap();
        put32(&mut d, 20, 2048);
        put32(&mut d, 24, lbn);
        put16(&mut d, 28, part);
        d[38..38 + name.len()].copy_from_slice(&name);
        seal(&mut d, 257, 0);
        d
    }

    fn dir_data(children: &[(&str, bool, u32, u16)]) -> Vec<u8> {
        let mut data = fid(None, true, 0, 0);
        for &(name, dir, lbn, part) in children {
            data.extend(fid(Some(name), dir, lbn, part));
        }
        data
    }

    /// A UDF image; with `metadata`, partition reference 1 is a metadata partition whose
    /// blocks 0..5 sit at physical 10.. and 5.. at physical 40.. (a split metadata file).
    struct Image {
        bytes: Vec<u8>,
        metadata: bool,
    }

    impl Image {
        fn new(metadata: bool) -> Self {
            let mut img = Self {
                bytes: vec![0; (PART_START + 200) * SECTOR_BYTES],
                metadata,
            };
            for (sector, id) in [(16, b"BEA01"), (17, b"NSR03"), (18, b"TEA01")] {
                img.bytes[sector * SECTOR_BYTES + 1..sector * SECTOR_BYTES + 6].copy_from_slice(id);
            }
            let mut anchor = vec![0; 512];
            for at in [16, 24] {
                put32(&mut anchor, at, 3 * 2048);
                put32(&mut anchor, at + 4, 32);
            }
            seal(&mut anchor, 2, 256);
            img.abs(256, &anchor);

            let mut pd = vec![0; 512];
            put16(&mut pd, 22, 0);
            put32(&mut pd, 188, u32::try_from(PART_START).unwrap());
            put32(&mut pd, 192, 200);
            seal(&mut pd, 5, 32);
            img.abs(32, &pd);

            let mut lvd = vec![0; 1024];
            put32(&mut lvd, 212, 2048);
            put32(&mut lvd, 248, 2048);
            put32(&mut lvd, 252, 0);
            put16(&mut lvd, 256, u16::from(metadata));
            put32(&mut lvd, 268, if metadata { 2 } else { 1 });
            lvd[440] = 1;
            lvd[441] = 6;
            if metadata {
                let p = 446;
                lvd[p] = 2;
                lvd[p + 1] = 64;
                lvd[p + 5..p + 28].copy_from_slice(b"*UDF Metadata Partition");
                put16(&mut lvd, p + 38, 0);
                put32(&mut lvd, p + 40, 0);
                put32(&mut lvd, p + 44, 0);
                let meta = file_entry(
                    false,
                    250,
                    20 * 2048,
                    &Ads::Short(&[(5 * 2048, 10), (15 * 2048, 40)]),
                );
                img.abs(PART_START, &meta);
            }
            seal(&mut lvd, 6, 33);
            img.abs(33, &lvd);
            let mut term = vec![0; 512];
            seal(&mut term, 8, 34);
            img.abs(34, &term);

            let mut fsd = vec![0; 512];
            put32(&mut fsd, 400, 2048);
            put32(&mut fsd, 404, 1);
            put16(&mut fsd, 408, img.meta_part());
            seal(&mut fsd, 256, 0);
            img.put(img.meta_part(), 0, &fsd);
            img
        }

        fn meta_part(&self) -> u16 {
            u16::from(self.metadata)
        }

        fn abs(&mut self, sector: usize, data: &[u8]) {
            let at = sector * SECTOR_BYTES;
            self.bytes[at..at + data.len()].copy_from_slice(data);
        }

        fn put(&mut self, part: u16, lbn: usize, data: &[u8]) {
            let physical = if part == 1 {
                if lbn < 5 { 10 + lbn } else { 35 + lbn }
            } else {
                lbn
            };
            self.abs(PART_START + physical, data);
        }

        /// A directory entry at `lbn` with its identifiers at `lbn + 1` (same partition).
        fn dir(&mut self, lbn: u32, children: &[(&str, bool, u32, u16)]) {
            let part = self.meta_part();
            let data = dir_data(children);
            let entry = file_entry(
                lbn % 2 == 1,
                4,
                data.len() as u64,
                &Ads::Short(&[(u32::try_from(data.len()).unwrap(), lbn + 1)]),
            );
            self.put(part, usize::try_from(lbn).unwrap(), &entry);
            self.put(part, usize::try_from(lbn + 1).unwrap(), &data);
        }

        /// A file entry at metadata `lbn` with its bytes at physical `data_lbn`.
        fn file(&mut self, lbn: u32, data_lbn: u32, data: &[u8]) {
            let part = self.meta_part();
            let entry = file_entry(
                true,
                5,
                data.len() as u64,
                &Ads::Long(&[(u32::try_from(data.len()).unwrap(), data_lbn, 0)]),
            );
            self.put(part, usize::try_from(lbn).unwrap(), &entry);
            self.put(0, usize::try_from(data_lbn).unwrap(), data);
        }

        fn embedded(&mut self, lbn: u32, data: &[u8]) {
            let entry = file_entry(false, 5, data.len() as u64, &Ads::Embedded(data));
            self.put(self.meta_part(), usize::try_from(lbn).unwrap(), &entry);
        }
    }

    fn mpls(items: &[(&str, u32, u32)], marks: &[(u16, u32)]) -> Vec<u8> {
        let mut b = vec![0; 40];
        b[..8].copy_from_slice(b"MPLS0200");
        b[8..12].copy_from_slice(&40u32.to_be_bytes());
        let mut list = vec![0; 10];
        list[6..8].copy_from_slice(&u16::try_from(items.len()).unwrap().to_be_bytes());
        for &(clip, in_time, out_time) in items {
            let mut item = vec![0; 34];
            item[..2].copy_from_slice(&32u16.to_be_bytes());
            item[2..7].copy_from_slice(clip.as_bytes());
            item[7..11].copy_from_slice(b"M2TS");
            item[14..18].copy_from_slice(&in_time.to_be_bytes());
            item[18..22].copy_from_slice(&out_time.to_be_bytes());
            list.extend(item);
        }
        b.extend(list);
        let mark_at = u32::try_from(b.len()).unwrap();
        b[12..16].copy_from_slice(&mark_at.to_be_bytes());
        let mut block = vec![0; 6];
        block[4..6].copy_from_slice(&u16::try_from(marks.len()).unwrap().to_be_bytes());
        for &(item, ts) in marks {
            let mut m = vec![0; 14];
            m[1] = 1;
            m[2..4].copy_from_slice(&item.to_be_bytes());
            m[4..8].copy_from_slice(&ts.to_be_bytes());
            block.extend(m);
        }
        b.extend(block);
        b
    }

    fn clpi(streams: &[(u16, &[u8])]) -> Vec<u8> {
        let mut b = vec![0; 60];
        b[..8].copy_from_slice(b"HDMV0300");
        b[8..12].copy_from_slice(&40u32.to_be_bytes());
        b[12..16].copy_from_slice(&60u32.to_be_bytes());
        let mut program = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0x01, 0x00];
        program.push(u8::try_from(streams.len()).unwrap());
        program.push(0);
        for (pid, info) in streams {
            program.extend(pid.to_be_bytes());
            program.push(u8::try_from(info.len()).unwrap());
            program.extend_from_slice(info);
        }
        b.extend(program);
        let cpi = u32::try_from(b.len()).unwrap();
        b[16..20].copy_from_slice(&cpi.to_be_bytes());
        b.extend([0; 64]);
        b
    }

    const HOUR: u32 = 3600 * 45_000;

    fn bluray(metadata: bool) -> Vec<u8> {
        let mut img = Image::new(metadata);
        img.dir(1, &[("BDMV", true, 3, img.meta_part())]);
        img.dir(
            3,
            &[
                ("PLAYLIST", true, 5, img.meta_part()),
                ("CLIPINF", true, 7, img.meta_part()),
            ],
        );
        img.dir(
            5,
            &[
                ("00000.mpls", false, 9, img.meta_part()),
                ("00001.mpls", false, 10, img.meta_part()),
                ("00002.mpls", false, 11, img.meta_part()),
            ],
        );
        img.dir(
            7,
            &[
                ("00001.clpi", false, 12, img.meta_part()),
                ("00002.clpi", false, 13, img.meta_part()),
            ],
        );
        // Trailer, the feature (with chapter marks), and a decoy replaying the feature twice.
        img.embedded(9, &mpls(&[("00002", 0, 30 * 45_000)], &[]));
        img.file(
            10,
            100,
            &mpls(
                &[("00001", 900, HOUR + 900), ("00002", 0, 60 * 45_000)],
                &[(0, 900), (0, 900 + 600 * 45_000), (1, 0)],
            ),
        );
        img.file(
            11,
            101,
            &mpls(&[("00001", 0, HOUR), ("00001", 0, HOUR)], &[]),
        );
        img.file(
            12,
            110,
            &clpi(&[
                (0x1011, &[0x24, 0x81, 0x30, 0x12]),
                (0x1015, &[0x24, 0x61, 0x30, 0x22]),
                (0x1100, &[0x83, 0x61, b'e', b'n', b'g']),
                (0x1101, &[0x81, 0x31, b'c', b'h', b'i']),
                (0x1200, &[0x90, b'c', b'h', b'i', 0]),
                (0x1201, &[0x90, b'e', b'n', b'g', 0]),
                (0x1400, &[0x91, b'e', b'n', b'g']),
            ]),
        );
        img.file(13, 112, &clpi(&[(0x1011, &[0x1B, 0x61, 0x30])]));
        img.bytes
    }

    #[tokio::test]
    async fn reads_feature_playlist_and_clip_streams_from_udf_250() {
        let mut reader = AsyncRangeReader::memory(bluray(true));
        let json = probe_disc(&mut reader).await.unwrap();
        assert_eq!(json["format"]["tags"]["title"], "BDMV/PLAYLIST/00001.mpls");
        assert_eq!(json["chapters"].as_array().unwrap().len(), 3);
        assert_eq!(json["chapters"][1]["start_time"], "600.000000");
        assert_eq!(json["chapters"][2]["start_time"], "3600.000000");
        assert_eq!(json["chapters"][2]["end_time"], "3660.000000");

        let parsed = parse_ffprobe_json(&json).unwrap();
        assert_eq!(parsed.duration_ms, Some(3_660_000));
        let kinds: Vec<(&str, &str)> = parsed
            .streams
            .iter()
            .map(|s| (s.stream_type.as_str(), s.codec_name.as_str()))
            .collect();
        assert_eq!(
            kinds,
            [
                ("video", "hevc"),
                ("audio", "truehd"),
                ("audio", "ac3"),
                ("subtitle", "hdmv_pgs_subtitle"),
                ("subtitle", "hdmv_pgs_subtitle"),
            ]
        );
        let video = &parsed.streams[0];
        assert_eq!((video.width, video.height), (Some(3840), Some(2160)));
        assert!((video.frame_rate.unwrap() - 23.976).abs() < 1e-3);
        assert_eq!(video.dv_profile, Some(7));
        assert_eq!(parsed.streams[2].channels, Some(2));
        assert_eq!(parsed.streams[3].language.as_deref(), Some("zh"));
        assert_eq!(
            parsed.spec_patch,
            json!({
                "resolution": "2160p",
                "video_codec": "HEVC",
                "dynamic_range": "DV HDR10",
                "bit_depth": "10bit",
                "audio_codec": "TrueHD",
                "subtitle_tag": "内封中字",
            })
        );
    }

    #[tokio::test]
    async fn stays_within_the_read_budget() {
        let mut reader =
            AsyncRangeReader::memory(bluray(true)).with_budget(super::super::reader::DISC_BUDGET);
        probe_disc(&mut reader).await.unwrap();
    }

    /// Serves `Range` requests from an in-memory image.
    struct RangeServer(Vec<u8>);

    impl wiremock::Respond for RangeServer {
        fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
            let range = request.headers.get("Range").unwrap().to_str().unwrap();
            let (start, end) = range.trim_start_matches("bytes=").split_once('-').unwrap();
            let (start, end): (usize, usize) = (start.parse().unwrap(), end.parse().unwrap());
            wiremock::ResponseTemplate::new(206)
                .insert_header(
                    "Content-Range",
                    format!("bytes {start}-{end}/{}", self.0.len()).as_str(),
                )
                .set_body_bytes(self.0[start..=end].to_vec())
        }
    }

    #[tokio::test]
    async fn reads_over_http_ranges_and_reports_denial() {
        let server = wiremock::MockServer::start().await;
        let image = bluray(true);
        let len = image.len() as u64;
        wiremock::Mock::given(wiremock::matchers::path("/disc.iso"))
            .respond_with(RangeServer(image))
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::path("/denied.iso"))
            .respond_with(wiremock::ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let url = format!("{}/disc.iso", server.uri());
        let mut reader = AsyncRangeReader::http(&url, "Pinned-UA", len)
            .unwrap()
            .with_budget(super::super::reader::DISC_BUDGET);
        let json = probe_disc(&mut reader).await.unwrap();
        assert_eq!(json["format"]["duration"], "3660.000000");

        let url = format!("{}/denied.iso", server.uri());
        let mut reader = AsyncRangeReader::http(&url, "Pinned-UA", len).unwrap();
        assert_eq!(
            probe_disc(&mut reader).await.unwrap_err(),
            DiscError::Denied
        );
    }

    #[tokio::test]
    async fn reads_plain_physical_partitions() {
        let mut reader = AsyncRangeReader::memory(bluray(false));
        let json = probe_disc(&mut reader).await.unwrap();
        assert_eq!(json["format"]["duration"], "3660.000000");
    }

    #[tokio::test]
    async fn tells_dvd_and_non_udf_images_apart() {
        let mut img = Image::new(false);
        img.dir(1, &[("VIDEO_TS", true, 3, 0)]);
        img.dir(3, &[]);
        let mut reader = AsyncRangeReader::memory(img.bytes);
        assert_eq!(probe_disc(&mut reader).await.unwrap_err(), DiscError::Dvd);

        let mut reader = AsyncRangeReader::memory(vec![0; 600 * SECTOR_BYTES]);
        assert!(matches!(
            probe_disc(&mut reader).await.unwrap_err(),
            DiscError::Unsupported(_)
        ));

        let mut bytes = bluray(true);
        bytes[PART_START * SECTOR_BYTES + 4] ^= 0xFF; // corrupt the metadata file's tag
        let mut reader = AsyncRangeReader::memory(bytes);
        assert!(matches!(
            probe_disc(&mut reader).await.unwrap_err(),
            DiscError::Unsupported(_)
        ));
    }

    #[test]
    fn main_playlist_skips_decoys_and_prefers_fewer_items() {
        let pl = |name: &str, items: &[(&str, u32, u32)]| Playlist {
            name: name.to_owned(),
            items: items
                .iter()
                .map(|&(clip, in_time, out_time)| PlayItem {
                    clip: clip.to_owned(),
                    in_time,
                    out_time,
                })
                .collect(),
            marks: Vec::new(),
        };
        let lists = [
            pl("00800.mpls", &[("00010", 0, 100), ("00011", 0, 100)]),
            pl("00801.mpls", &[("00012", 0, 200)]),
            pl("00802.mpls", &[("00012", 0, 150), ("00012", 100, 250)]),
        ];
        assert_eq!(pick_main(&lists).unwrap().name, "00801.mpls");
        assert_eq!(pick_main(&lists[2..]).unwrap().name, "00802.mpls");
        assert_eq!(lists[0].main_clip(), "00010");
        assert!(pick_main(&[]).is_none());
    }

    #[test]
    fn decodes_udf_names_and_rejects_bad_tags() {
        assert_eq!(dstring(b"\x08BDMV"), "BDMV");
        assert_eq!(dstring(b"\x10\x00B\x00D"), "BD");
        assert_eq!(dstring(b""), "");
        assert!(parse_fids(&[0; 64]).is_err());
        assert!(parse_mpls("x", b"MPLS").is_none());
        assert!(parse_program_info(&[0; 6]).is_err());
    }
}
