//! Pure-Rust Kodi / Emby / Jellyfin compatible NFO reader & writer via `quick-xml` (`DOC-08` §2.4).

use quick_xml::Reader;
use quick_xml::Writer;
use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event};

use crate::recognize::types::ExternalAnchor;
use crate::scrape::tmdb::{ScrapedEpisode, ScrapedMediaDetails};

/// Extracts an authoritative `TMDb`, `IMDb`, or `Douban` ID from an existing `.nfo` file (UTF-8 or UTF-16LE).
#[must_use]
pub fn parse_nfo_ids(bytes: &[u8]) -> Option<ExternalAnchor> {
    let text = decode_nfo_text(bytes);
    let mut reader = Reader::from_str(&text);
    reader.config_mut().trim_text(true);

    let mut current_tag = String::new();
    let mut current_unique_type: Option<String> = None;
    let mut tmdb_id: Option<u64> = None;
    let mut imdb_id: Option<String> = None;
    let mut douban_id: Option<String> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let tag = e.name().as_ref().to_ascii_lowercase();
                current_unique_type = None;
                if tag == "uniqueid" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref().eq_ignore_ascii_case("type") {
                            current_unique_type = Some(attr.value.as_ref().to_ascii_lowercase());
                        }
                    }
                }
                current_tag = tag;
            }
            Ok(Event::Text(t)) => {
                let raw = t.as_ref().trim().to_owned();
                if raw.is_empty() {
                    continue;
                }
                match current_tag.as_str() {
                    "tmdbid" => {
                        if let Ok(id) = raw.parse::<u64>() {
                            tmdb_id = Some(id);
                        }
                    }
                    "imdbid" => {
                        if raw.starts_with("tt") {
                            imdb_id = Some(raw);
                        }
                    }
                    "doubanid" => douban_id = Some(raw),
                    "uniqueid" => match current_unique_type.as_deref() {
                        Some("tmdb") => {
                            if let Ok(id) = raw.parse::<u64>() {
                                tmdb_id = Some(id);
                            }
                        }
                        Some("imdb") if raw.starts_with("tt") => imdb_id = Some(raw),
                        Some("douban") => douban_id = Some(raw),
                        _ => {}
                    },
                    "id" if raw.starts_with("tt") => imdb_id = Some(raw),
                    _ => {}
                }
            }
            Ok(Event::End(_)) => {
                current_tag.clear();
                current_unique_type = None;
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }

    if let Some(id) = tmdb_id {
        return Some(ExternalAnchor::Tmdb(id));
    }
    if let Some(id) = imdb_id {
        return Some(ExternalAnchor::Imdb(id));
    }
    douban_id.map(ExternalAnchor::Douban)
}

/// Renders a standard `movie.nfo` XML payload.
#[must_use]
pub fn render_movie_nfo(details: &ScrapedMediaDetails) -> Vec<u8> {
    render_work_nfo("movie", details)
}

/// Renders a standard `tvshow.nfo` XML payload.
#[must_use]
pub fn render_tvshow_nfo(details: &ScrapedMediaDetails) -> Vec<u8> {
    render_work_nfo("tvshow", details)
}

/// Renders a standard `<episode>.nfo` XML payload.
#[must_use]
pub fn render_episode_nfo(episode: &ScrapedEpisode, show_tmdb_id: u64) -> Vec<u8> {
    let mut writer = Writer::new_with_indent(Vec::new(), b' ', 2);
    let _ = writer.write_event(Event::Decl(BytesDecl::new(
        "1.0",
        Some("utf-8"),
        Some("yes"),
    )));
    let _ = writer.write_event(Event::Start(BytesStart::new("episodedetails")));

    write_text_elem(&mut writer, "title", episode.name.as_deref().unwrap_or(""));
    write_text_elem(&mut writer, "season", &episode.season_number.to_string());
    write_text_elem(&mut writer, "episode", &episode.episode_number.to_string());
    if let Some(ref overview) = episode.overview {
        write_text_elem(&mut writer, "plot", overview);
    }
    if let Some(ref aired) = episode.air_date {
        write_text_elem(&mut writer, "aired", aired);
    }
    if let Some(sec) = episode.runtime_sec {
        write_text_elem(&mut writer, "runtime", &(sec / 60).max(1).to_string());
    }
    write_text_elem(&mut writer, "showtmdbid", &show_tmdb_id.to_string());

    let _ = writer.write_event(Event::End(BytesEnd::new("episodedetails")));
    writer.into_inner()
}

fn render_work_nfo(root_tag: &str, details: &ScrapedMediaDetails) -> Vec<u8> {
    let mut writer = Writer::new_with_indent(Vec::new(), b' ', 2);
    let _ = writer.write_event(Event::Decl(BytesDecl::new(
        "1.0",
        Some("utf-8"),
        Some("yes"),
    )));
    let _ = writer.write_event(Event::Start(BytesStart::new(root_tag)));

    write_text_elem(&mut writer, "title", &details.title);
    if let Some(ref orig) = details.original_title {
        write_text_elem(&mut writer, "originaltitle", orig);
    }
    if let Some(year) = details.release_year {
        write_text_elem(&mut writer, "year", &year.to_string());
    }
    if let Some(ref mpaa) = details.content_rating {
        write_text_elem(&mut writer, "mpaa", mpaa);
    }
    if let Some(ref overview) = details.overview {
        write_text_elem(&mut writer, "plot", overview);
    }
    if let Some(rating) = details.rating_tmdb {
        write_text_elem(&mut writer, "rating", &format!("{rating:.1}"));
    }
    write_text_elem(&mut writer, "tmdbid", &details.tmdb_id.to_string());
    write_unique_id(&mut writer, "tmdb", true, &details.tmdb_id.to_string());
    if let Some(ref imdb) = details.imdb_id {
        write_text_elem(&mut writer, "imdbid", imdb);
        write_unique_id(&mut writer, "imdb", false, imdb);
    }
    for actor in details.cast.iter().take(12) {
        let _ = writer.write_event(Event::Start(BytesStart::new("actor")));
        write_text_elem(&mut writer, "name", &actor.name);
        if let Some(ref role) = actor.character {
            write_text_elem(&mut writer, "role", role);
        }
        write_text_elem(&mut writer, "order", &actor.order.to_string());
        let _ = writer.write_event(Event::End(BytesEnd::new("actor")));
    }

    let _ = writer.write_event(Event::End(BytesEnd::new(root_tag)));
    writer.into_inner()
}

fn write_text_elem(writer: &mut Writer<Vec<u8>>, tag: &str, value: &str) {
    let _ = writer.write_event(Event::Start(BytesStart::new(tag)));
    let _ = writer.write_event(Event::Text(BytesText::new(value)));
    let _ = writer.write_event(Event::End(BytesEnd::new(tag)));
}

fn write_unique_id(writer: &mut Writer<Vec<u8>>, kind: &str, is_default: bool, value: &str) {
    let mut elem = BytesStart::new("uniqueid");
    elem.push_attribute(("type", kind));
    if is_default {
        elem.push_attribute(("default", "true"));
    }
    let _ = writer.write_event(Event::Start(elem));
    let _ = writer.write_event(Event::Text(BytesText::new(value)));
    let _ = writer.write_event(Event::End(BytesEnd::new("uniqueid")));
}

fn decode_nfo_text(bytes: &[u8]) -> String {
    if let Some((enc, bom_len)) = encoding_rs::Encoding::for_bom(bytes)
        && (enc == encoding_rs::UTF_16LE || enc == encoding_rs::UTF_16BE)
    {
        return enc
            .decode_without_bom_handling(&bytes[bom_len..])
            .0
            .into_owned();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::scrape::tmdb::ScrapedCastMember;

    #[test]
    fn roundtrips_nfo_xml_and_extracts_anchors() {
        let details = ScrapedMediaDetails {
            media_source: "tmdb".into(),
            media_external_id: "842675".into(),
            tmdb_id: 842_675,
            media_kind: "movie".into(),
            title: "流浪地球2".into(),
            original_title: Some("流浪地球2".into()),
            release_year: Some(2023),
            content_rating: Some("PG-13".into()),
            overview: Some("太阳危机即将来临".into()),
            poster_path: None,
            poster_url: None,
            backdrop_path: None,
            backdrop_url: None,
            logo_path: None,
            logo_url: None,
            origin_countries: vec!["CN".into()],
            genre_ids: vec![878],
            rating_tmdb: Some(7.7),
            imdb_id: Some("tt13539646".into()),
            status: Some("Released".into()),
            is_returning: false,
            seasons: vec![],
            cast: vec![ScrapedCastMember {
                id: 1,
                name: "吴京".into(),
                character: Some("刘培强".into()),
                profile_path: None,
                profile_url: None,
                order: 0,
            }],
            metadata_json: json!({}),
        };

        let xml = render_movie_nfo(&details);
        let parsed = parse_nfo_ids(&xml).expect("parse nfo anchor");
        assert_eq!(parsed, ExternalAnchor::Tmdb(842_675));

        let imdb_only = b"<movie><uniqueid type=\"imdb\">tt0133093</uniqueid></movie>";
        assert_eq!(
            parse_nfo_ids(imdb_only),
            Some(ExternalAnchor::Imdb("tt0133093".to_owned()))
        );
    }
}
