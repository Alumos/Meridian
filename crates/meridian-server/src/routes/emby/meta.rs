//! Emby item metadata beyond the browse basics: people, studios, external links, premiere date,
//! series status, and the media-info fields clients render on detail pages.
//!
//! People come from the scraped `metadata_json` (`cast` and `crew`, `TMDb` person ids). A person
//! has no row of its own, so its Emby id is the `TMDb` id packed into a recognizable UUID
//! ([`person_item_id`]); item detail, images and `PersonIds=` decode it back.

use std::collections::HashSet;

use meridian_db::{CreditedPerson, MediaItemRecord, MediaStreamRecord, PgPool, PlaybackRepo};
use serde::Serialize;
use serde_json::{Value, json};
use time::{OffsetDateTime, UtcOffset};
use uuid::Uuid;

use super::{EmbyBaseItemDto, EmbyMediaStreamDto, ext::genre_id};
use meridian_db::DbError;

const fn pack_synthetic_id(prefix: u64, value: u64) -> Uuid {
    Uuid::from_u128(((prefix as u128) << 64) | (value as u128))
}

fn unpack_synthetic_id(prefix: u64, id: Uuid) -> Option<i64> {
    let raw = id.as_u128();
    if raw >> 64 != u128::from(prefix) {
        return None;
    }
    i64::try_from(raw & u128::from(u64::MAX)).ok()
}

/// High 64 bits of every person id: ASCII `MRDNPRSN`. Real ids are `UUIDv7`, whose leading
/// timestamp bits will not reach this value for centuries.
const PERSON_ID_PREFIX: u64 = 0x4d52_444e_5052_534e;

/// Emby item id standing for a `TMDb` person.
pub(super) const fn person_item_id(tmdb_person_id: u64) -> Uuid {
    pack_synthetic_id(PERSON_ID_PREFIX, tmdb_person_id)
}

/// The `TMDb` person id packed by [`person_item_id`], if `id` is one.
pub(super) fn person_tmdb_id(id: Uuid) -> Option<i64> {
    unpack_synthetic_id(PERSON_ID_PREFIX, id)
}

/// High 64 bits of every film series id: ASCII `MRDNCLTN`.
const COLLECTION_ID_PREFIX: u64 = 0x4d52_444e_434c_544e;

/// The "合集" view listing every series; no `TMDb` collection has id 0.
pub(super) const fn collections_view_id() -> Uuid {
    collection_item_id(0)
}

/// Emby item id standing for a `TMDb` collection.
pub(super) const fn collection_item_id(tmdb_id: i64) -> Uuid {
    pack_synthetic_id(COLLECTION_ID_PREFIX, tmdb_id.unsigned_abs())
}

/// The `TMDb` collection id packed by [`collection_item_id`], if `id` is one.
pub(super) fn collection_tmdb_id(id: Uuid) -> Option<i64> {
    unpack_synthetic_id(COLLECTION_ID_PREFIX, id)
}

/// Detail fields flattened into [`EmbyBaseItemDto`]; all empty by default.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct EmbyItemExtras {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_delete: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_download: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub play_access: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date_created: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_preferences_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_count: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recursive_item_count: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series_primary_image_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_backdrop_item_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parent_backdrop_image_tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub premiere_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub taglines: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub genre_items: Vec<EmbyNameIdDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub studios: Vec<EmbyNameIdDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub people: Vec<EmbyPersonDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub external_urls: Vec<EmbyExternalUrlDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_streams: Option<Vec<EmbyMediaStreamDto>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<i64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct EmbyNameIdDto {
    pub name: String,
    pub id: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct EmbyExternalUrlDto {
    pub name: &'static str,
    pub url: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct EmbyPersonDto {
    pub name: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(rename = "Type")]
    pub person_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_image_tag: Option<String>,
}

/// Emby `ProviderIds` for a work.
pub(super) fn provider_ids(item: &MediaItemRecord) -> Value {
    let mut ids = serde_json::Map::new();
    if item.media_source == "tmdb" {
        ids.insert("Tmdb".to_owned(), json!(item.media_external_id));
    }
    if let Some(v) = &item.imdb_id {
        ids.insert("Imdb".to_owned(), json!(v));
    }
    if let Some(v) = &item.douban_id {
        ids.insert("Douban".to_owned(), json!(v));
    }
    if let Some(v) = &item.bangumi_id {
        ids.insert("Bangumi".to_owned(), json!(v));
    }
    Value::Object(ids)
}

/// Links clients show under "External links": `TMDb` first, then `IMDb`, Douban, Bangumi.
pub(super) fn external_urls(item: &MediaItemRecord) -> Vec<EmbyExternalUrlDto> {
    let mut urls = Vec::new();
    if item.media_source == "tmdb" && !item.media_external_id.is_empty() {
        let kind = if item.media_kind == "movie" {
            "movie"
        } else {
            "tv"
        };
        urls.push(EmbyExternalUrlDto {
            name: "TheMovieDb",
            url: format!(
                "https://www.themoviedb.org/{kind}/{}",
                item.media_external_id
            ),
        });
    }
    if let Some(v) = &item.imdb_id {
        urls.push(EmbyExternalUrlDto {
            name: "IMDb",
            url: format!("https://www.imdb.com/title/{v}/"),
        });
    }
    if let Some(v) = &item.douban_id {
        urls.push(EmbyExternalUrlDto {
            name: "Douban",
            url: format!("https://movie.douban.com/subject/{v}/"),
        });
    }
    if let Some(v) = &item.bangumi_id {
        urls.push(EmbyExternalUrlDto {
            name: "Bangumi",
            url: format!("https://bgm.tv/subject/{v}"),
        });
    }
    urls
}

/// Detail fields that need no database lookup (everything but people and media streams).
pub(super) fn work_extras(item: &MediaItemRecord, genres: &[String]) -> EmbyItemExtras {
    let meta = &item.metadata_json;
    let text = |key: &str| {
        meta.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let status = (item.media_kind != "movie")
        .then(|| text("status"))
        .flatten()
        .and_then(series_status);
    EmbyItemExtras {
        can_download: Some(true),
        play_access: Some("Full"),
        sort_name: Some(item.title.clone()),
        date_created: Some(format_emby_timestamp(item.created_at)),
        original_title: item
            .original_title
            .clone()
            .filter(|o| !o.trim().is_empty() && *o != item.title),
        premiere_date: text("premiere_date").and_then(emby_date),
        status,
        taglines: text("tagline").map(str::to_owned).into_iter().collect(),
        genre_items: genres
            .iter()
            .map(|name| EmbyNameIdDto {
                name: name.clone(),
                id: genre_id(name),
            })
            .collect(),
        studios: meta
            .get("studios")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|name| EmbyNameIdDto {
                name: name.to_owned(),
                id: genre_id(&format!("studio:{name}")),
            })
            .collect(),
        external_urls: external_urls(item),
        ..EmbyItemExtras::default()
    }
}

/// `TMDb` series status to Emby's `Continuing` / `Ended`.
fn series_status(raw: &str) -> Option<&'static str> {
    match raw {
        "Returning Series" | "In Production" | "Planned" | "Pilot" => Some("Continuing"),
        "Ended" | "Canceled" => Some("Ended"),
        _ => None,
    }
}

/// Formats a timestamp in Emby's standard 7-fractional-digit UTC ISO-8601 form.
pub(super) fn format_emby_timestamp(dt: OffsetDateTime) -> String {
    let utc = dt.to_offset(UtcOffset::UTC);
    let ticks_frac = utc.nanosecond() / 100;
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:07}Z",
        utc.year(),
        u8::from(utc.month()),
        utc.day(),
        utc.hour(),
        utc.minute(),
        utc.second(),
        ticks_frac
    )
}

/// `YYYY-MM-DD` to the timestamp form Emby sends.
fn emby_date(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let ok = bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
    ok.then(|| format!("{raw}T00:00:00.0000000Z"))
}

/// Cast (as actors) followed by directors and writers, with cached avatars as image tags.
pub(super) async fn work_people(
    pool: &PgPool,
    metadata: &Value,
) -> Result<Vec<EmbyPersonDto>, DbError> {
    let list = |key: &str| {
        metadata
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let cast = list("cast");
    let crew = list("crew");

    let mut seen = HashSet::new();
    let paths: Vec<String> = cast
        .iter()
        .chain(&crew)
        .filter_map(|p| p.get("profile_path").and_then(Value::as_str))
        .filter(|p| !p.trim().is_empty() && seen.insert(p.to_owned()))
        .map(str::to_owned)
        .collect();
    let avatars = PlaybackRepo::resolve_image_sha_map_for_paths(pool, &paths).await?;

    let person = |entry: &Value, person_type: &'static str, role: Option<String>| {
        let id = entry.get("id").and_then(Value::as_u64)?;
        let name = entry.get("name").and_then(Value::as_str)?.trim();
        if name.is_empty() {
            return None;
        }
        Some(EmbyPersonDto {
            name: name.to_owned(),
            id: person_item_id(id).simple().to_string(),
            role,
            person_type,
            primary_image_tag: entry
                .get("profile_path")
                .and_then(Value::as_str)
                .and_then(|p| avatars.get(p).cloned()),
        })
    };
    let actors = cast.iter().filter_map(|entry| {
        let role = entry
            .get("character")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        person(entry, "Actor", role)
    });
    let staff = crew
        .iter()
        .filter_map(|entry| match entry.get("job").and_then(Value::as_str)? {
            "Director" => person(entry, "Director", None),
            "Writer" => person(entry, "Writer", None),
            "Creator" => person(entry, "Writer", Some("Creator".to_owned())),
            _ => None,
        });
    Ok(actors.chain(staff).collect())
}

/// Emby `Person` item for the person detail page.
pub(super) fn person_item_dto(
    server_id: &str,
    id: Uuid,
    person: CreditedPerson,
    image_sha: Option<String>,
) -> EmbyBaseItemDto {
    EmbyBaseItemDto {
        image_tags: image_sha.map_or_else(|| json!({}), |t| json!({ "Primary": t })),
        provider_ids: person_tmdb_id(id)
            .map_or_else(|| json!({}), |t| json!({ "Tmdb": t.to_string() })),
        ..EmbyBaseItemDto::new(
            server_id,
            id.simple().to_string(),
            person.name,
            "Person",
            false,
        )
    }
}

/// Emby `VideoRange` and `VideoRangeType` for a probed dynamic range (`None` is SDR).
pub(super) fn video_range(dynamic_range: Option<&str>) -> (&'static str, &'static str) {
    match dynamic_range.unwrap_or_default() {
        "HDR10" => ("HDR", "HDR10"),
        "HDR10+" => ("HDR", "HDR10Plus"),
        "HLG" => ("HDR", "HLG"),
        "DV" => ("HDR", "DOVI"),
        "DV HDR10" | "DV HDR10+" => ("HDR", "DOVIWithHDR10"),
        _ => ("SDR", "SDR"),
    }
}

/// Readable language name for common ISO 639 codes; other codes are shown upper-cased.
pub(crate) fn language_label(code: &str) -> Option<String> {
    let lower = code.trim().to_ascii_lowercase();
    let name = match lower.as_str() {
        "" | "und" | "unknown" => return None,
        "chi" | "zho" | "zh" | "chs" | "cht" | "cmn" => "中文",
        "yue" => "粤语",
        "eng" | "en" => "英语",
        "jpn" | "ja" => "日语",
        "kor" | "ko" => "韩语",
        "fre" | "fra" | "fr" => "法语",
        "ger" | "deu" | "de" => "德语",
        "spa" | "es" => "西班牙语",
        "ita" | "it" => "意大利语",
        "rus" | "ru" => "俄语",
        "tha" | "th" => "泰语",
        _ => return Some(lower.to_ascii_uppercase()),
    };
    Some(name.to_owned())
}

fn resolution_label(width: Option<i32>, height: Option<i32>) -> Option<String> {
    let (w, h) = (width.unwrap_or(0), height.unwrap_or(0));
    Some(match () {
        () if w >= 3800 || h >= 2100 => "4K".to_owned(),
        () if w >= 1900 || h >= 1000 => "1080p".to_owned(),
        () if w >= 1260 || h >= 700 => "720p".to_owned(),
        () if h > 0 => format!("{h}p"),
        () => return None,
    })
}

fn channel_label(layout: Option<&str>, channels: Option<i16>) -> Option<String> {
    if let Some(l) = layout.map(str::trim).filter(|l| !l.is_empty()) {
        let base = l.split('(').next().unwrap_or(l).trim();
        return Some(match base {
            "mono" => "单声道".to_owned(),
            "stereo" => "立体声".to_owned(),
            other => other.to_owned(),
        });
    }
    Some(match channels? {
        1 => "单声道".to_owned(),
        2 => "立体声".to_owned(),
        6 => "5.1".to_owned(),
        8 => "7.1".to_owned(),
        n => format!("{n}ch"),
    })
}

/// Video and audio streams read from the file name's spec tags, for files not probed yet. Only
/// what the name states is filled in: no language, channels or aspect ratio.
pub(super) fn streams_from_spec_tags(media_file_id: Uuid, spec: &Value) -> Vec<MediaStreamRecord> {
    let tag = |key: &str| {
        spec.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    let stream = |index: i32, stream_type: &str, codec: String| MediaStreamRecord {
        id: Uuid::nil(),
        media_file_id,
        stream_index: index,
        stream_type: stream_type.to_owned(),
        codec_name: codec,
        codec_profile: None,
        language: None,
        title: None,
        width: None,
        height: None,
        frame_rate: None,
        bit_depth: None,
        color_transfer: None,
        dynamic_range: None,
        dv_profile: None,
        channels: None,
        channel_layout: None,
        is_default: true,
        is_forced: false,
        is_text_subtitle: false,
        details: meridian_db::StreamDetails::default(),
    };
    let mut out = Vec::new();
    let size = tag("resolution").and_then(|r| match r.to_ascii_lowercase().as_str() {
        "2160p" | "4k" => Some((3840, 2160)),
        "1080p" | "1080i" => Some((1920, 1080)),
        "720p" => Some((1280, 720)),
        "576p" => Some((720, 576)),
        "480p" => Some((720, 480)),
        _ => None,
    });
    let video_codec = tag("video_codec").map(|c| match c.to_ascii_lowercase().as_str() {
        "hevc" | "h265" | "x265" => "hevc".to_owned(),
        "h264" | "avc" | "x264" => "h264".to_owned(),
        other => other.to_owned(),
    });
    if size.is_some() || video_codec.is_some() {
        let mut video = stream(
            0,
            "video",
            video_codec.unwrap_or_else(|| "unknown".to_owned()),
        );
        video.width = size.map(|s| s.0);
        video.height = size.map(|s| s.1);
        video.dynamic_range = tag("dynamic_range").map(str::to_owned);
        out.push(video);
    }
    if let Some(audio) = tag("audio_codec") {
        let lower = audio.to_ascii_lowercase();
        let (codec, profile) = match lower.as_str() {
            "dts-hd.ma" => ("dts", Some("DTS-HD MA")),
            "dts-x" | "dts.x" => ("dts", Some("DTS:X")),
            "truehd.atmos" => ("truehd", Some("Dolby TrueHD + Dolby Atmos")),
            "ddp.atmos" => ("eac3", Some("Dolby Digital Plus + Dolby Atmos")),
            "ddp" => ("eac3", None),
            other => (other, None),
        };
        let index = i32::try_from(out.len()).unwrap_or(0);
        let mut stream = stream(index, "audio", codec.to_owned());
        stream.codec_profile = profile.map(str::to_owned);
        out.push(stream);
    }
    out
}

/// Short codec name as Emby shows it (`PGS`, `SRT`, `DTS-HD MA`).
fn codec_label(s: &MediaStreamRecord) -> String {
    let codec = s.codec_name.to_ascii_lowercase();
    let fixed = match codec.as_str() {
        "hdmv_pgs_subtitle" | "pgssub" => "PGS",
        "subrip" | "srt" => "SRT",
        "dvd_subtitle" | "dvdsub" => "VOBSUB",
        "mov_text" => "TX3G",
        "webvtt" => "VTT",
        "h264" => "AVC",
        "dts" => {
            return s
                .codec_profile
                .as_deref()
                .filter(|p| p.starts_with("DTS"))
                .unwrap_or("DTS")
                .to_owned();
        }
        other => return other.to_ascii_uppercase(),
    };
    fixed.to_owned()
}

/// Emby-style `DisplayTitle`: `4K HEVC HDR10`, `英语 TRUEHD 7.1 (默认)`, `中文 SUBRIP`.
pub(super) fn stream_display_title(s: &MediaStreamRecord) -> String {
    let codec = codec_label(s);
    let language = s.language.as_deref().and_then(language_label);
    let mut parts: Vec<String> = Vec::new();
    match s.stream_type.as_str() {
        "video" => {
            parts.extend(resolution_label(s.width, s.height));
            parts.push(codec);
            parts.extend(s.dynamic_range.clone());
        }
        "audio" => {
            parts.extend(language.clone());
            parts.push(codec);
            parts.extend(channel_label(s.channel_layout.as_deref(), s.channels));
        }
        _ => {
            parts.extend(language.clone());
            parts.push(codec);
        }
    }
    let mut out = parts.join(" ");
    if let Some(title) = s.title.as_deref().map(str::trim).filter(|t| !t.is_empty())
        && s.stream_type != "video"
        && language.as_deref() != Some(title)
    {
        out = format!("{title} · {out}");
    }
    if s.is_default && s.stream_type != "video" {
        out.push_str(" (默认)");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn person_ids_round_trip_and_never_match_real_ids() {
        let id = person_item_id(1_245);
        assert_eq!(person_tmdb_id(id), Some(1_245));
        assert_eq!(person_tmdb_id(Uuid::now_v7()), None);
    }

    #[test]
    fn collection_ids_round_trip_and_differ_from_people() {
        let id = collection_item_id(86311);
        assert_eq!(collection_tmdb_id(id), Some(86311));
        assert_eq!(person_tmdb_id(id), None);
        assert_eq!(collection_tmdb_id(person_item_id(86311)), None);
        assert_eq!(collection_tmdb_id(collections_view_id()), Some(0));
        assert_eq!(collection_tmdb_id(Uuid::now_v7()), None);
    }

    #[test]
    fn video_range_maps_probe_labels() {
        assert_eq!(video_range(None), ("SDR", "SDR"));
        assert_eq!(video_range(Some("DV HDR10")), ("HDR", "DOVIWithHDR10"));
        assert_eq!(video_range(Some("HDR10+")), ("HDR", "HDR10Plus"));
    }

    #[test]
    fn display_titles_read_like_emby() {
        let stream = |stream_type: &str, codec: &str| MediaStreamRecord {
            id: Uuid::now_v7(),
            media_file_id: Uuid::now_v7(),
            stream_index: 0,
            stream_type: stream_type.to_owned(),
            codec_name: codec.to_owned(),
            codec_profile: None,
            language: None,
            title: None,
            width: None,
            height: None,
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
        };
        let mut video = stream("video", "hevc");
        video.width = Some(3840);
        video.height = Some(2160);
        video.dynamic_range = Some("HDR10".to_owned());
        assert_eq!(stream_display_title(&video), "4K HEVC HDR10");

        let mut audio = stream("audio", "dts");
        audio.codec_profile = Some("DTS-HD MA".to_owned());
        audio.language = Some("eng".to_owned());
        audio.title = Some("英语".to_owned());
        audio.channel_layout = Some("5.1(side)".to_owned());
        audio.is_default = true;
        assert_eq!(stream_display_title(&audio), "英语 DTS-HD MA 5.1 (默认)");

        let mut sub = stream("subtitle", "hdmv_pgs_subtitle");
        sub.language = Some("chi".to_owned());
        sub.title = Some("简英双语".to_owned());
        assert_eq!(stream_display_title(&sub), "简英双语 · 中文 PGS");
    }

    #[test]
    fn unprobed_files_fall_back_to_spec_tags() {
        let spec = json!({
            "resolution": "2160p", "video_codec": "HEVC", "dynamic_range": "DV HDR10",
            "audio_codec": "TrueHD.Atmos"
        });
        let streams = streams_from_spec_tags(Uuid::nil(), &spec);
        assert_eq!(streams.len(), 2);
        assert_eq!(stream_display_title(&streams[0]), "4K HEVC DV HDR10");
        assert_eq!(streams[1].codec_name, "truehd");
        assert_eq!(streams[1].stream_index, 1);
        assert!(streams_from_spec_tags(Uuid::nil(), &json!({})).is_empty());
    }

    #[test]
    fn emby_date_only_accepts_iso_dates() {
        assert_eq!(
            emby_date("2023-09-29").as_deref(),
            Some("2023-09-29T00:00:00.0000000Z")
        );
        assert_eq!(emby_date("2023"), None);
    }

    #[test]
    fn emby_timestamp_always_uses_utc_seven_fractional_digits() {
        // 2026-12-07T11:06:45.0528800Z -> converted to +08:00, then formatted back to UTC.
        let dt_utc = OffsetDateTime::from_unix_timestamp_nanos(1_796_641_605_052_880_000).unwrap();
        let dt_plus8 = dt_utc.to_offset(UtcOffset::from_hms(8, 0, 0).unwrap());
        let formatted = format_emby_timestamp(dt_plus8);
        assert_eq!(formatted, "2026-12-07T11:06:45.0528800Z");

        let dt_exact = OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap();
        assert_eq!(
            format_emby_timestamp(dt_exact),
            "2023-11-14T22:13:20.0000000Z"
        );
    }
}
