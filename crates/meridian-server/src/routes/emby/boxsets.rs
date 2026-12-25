//! Film series as Emby `BoxSet` items, listed under a `boxsets` view of their own. A series has
//! no row, so its id packs the `TMDb` collection id ([`super::meta::collection_item_id`]).

use meridian_db::{CollectionFilter, CollectionRepo, CollectionSummary, MediaRepo};
use serde_json::json;
use uuid::Uuid;

use super::ext::folder_dto;
use super::meta::{collection_item_id, collections_view_id};
use super::{EmbyAuthUser, EmbyBaseItemDto, EmbyItemsResult};
use crate::error::ApiError;
use crate::state::AppState;

fn box_set_dto(server_id: &str, c: CollectionSummary) -> EmbyBaseItemDto {
    let id = collection_item_id(c.tmdb_id).simple().to_string();
    let mut dto = folder_dto(server_id, id.clone(), c.name.clone(), "BoxSet");
    dto.parent_id = Some(collections_view_id().simple().to_string());
    dto.production_year = c.first_year;
    dto.community_rating = c.rating;
    if let Some(sha) = c.poster_path {
        dto.image_tags = json!({ "Primary": sha });
    }
    dto.backdrop_image_tags = c.backdrop_path.into_iter().collect();
    dto.provider_ids = json!({ "Tmdb": c.tmdb_id.to_string() });
    dto.extras.sort_name = Some(c.name);
    dto.extras.etag = Some(id);
    dto.extras.child_count = i32::try_from(c.item_count).ok();
    dto.extras.recursive_item_count = dto.extras.child_count;
    dto.extras.play_access = Some("Full");
    dto
}

fn view_dto(server_id: &str, count: i64) -> EmbyBaseItemDto {
    let id = collections_view_id().simple().to_string();
    let mut dto = folder_dto(server_id, id.clone(), "合集".to_owned(), "CollectionFolder");
    dto.collection_type = Some("boxsets");
    dto.extras.sort_name = Some("合集".to_owned());
    dto.extras.etag = Some(id.clone());
    dto.extras.display_preferences_id = Some(id);
    dto.extras.child_count = i32::try_from(count).ok();
    dto.extras.play_access = Some("Full");
    dto
}

/// Number of series the caller can browse.
pub(super) async fn visible_count(
    state: &AppState,
    auth: &EmbyAuthUser,
    request_id: &str,
) -> Result<i64, ApiError> {
    let filter = CollectionFilter {
        limit: 1,
        ..Default::default()
    };
    CollectionRepo::list(state.db.pool(), &auth.allowed_library_ids, filter)
        .await
        .map(|(_, total)| total)
        .map_err(|err| ApiError::from_db(&err, request_id))
}

/// The "合集" view, `None` while there is nothing in it.
pub(super) async fn view(
    state: &AppState,
    auth: &EmbyAuthUser,
    server_id: &str,
    request_id: &str,
) -> Result<Option<EmbyBaseItemDto>, ApiError> {
    let count = visible_count(state, auth, request_id).await?;
    Ok((count > 0).then(|| view_dto(server_id, count)))
}

/// A page of series within `library_ids` (empty means every library), optionally narrowed by name.
pub(super) async fn list(
    state: &AppState,
    library_ids: &[Uuid],
    server_id: &str,
    query: Option<&str>,
    (start_index, limit): (i64, i64),
    request_id: &str,
) -> Result<EmbyItemsResult, ApiError> {
    let filter = CollectionFilter {
        query,
        offset: start_index,
        limit,
        ..Default::default()
    };
    let (rows, total) = CollectionRepo::list(state.db.pool(), library_ids, filter)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    Ok(EmbyItemsResult {
        items: rows
            .into_iter()
            .map(|c| box_set_dto(server_id, c))
            .collect(),
        total_record_count: total,
        start_index,
    })
}

/// The series (or, for id 0, the view) behind a collection id.
pub(super) async fn item(
    state: &AppState,
    auth: &EmbyAuthUser,
    server_id: &str,
    tmdb_id: i64,
    request_id: &str,
) -> Result<Option<EmbyBaseItemDto>, ApiError> {
    if tmdb_id == 0 {
        return view(state, auth, server_id, request_id).await;
    }
    CollectionRepo::get(state.db.pool(), &auth.allowed_library_ids, tmdb_id)
        .await
        .map(|found| found.map(|c| box_set_dto(server_id, c)))
        .map_err(|err| ApiError::from_db(&err, request_id))
}

/// Cached images of a series as `(ImageType, sha256)`.
pub(super) async fn images(
    state: &AppState,
    allowed_library_ids: &[Uuid],
    tmdb_id: i64,
    request_id: &str,
) -> Result<Vec<(&'static str, String)>, ApiError> {
    let found = CollectionRepo::get(state.db.pool(), allowed_library_ids, tmdb_id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?;
    Ok(found.map_or_else(Vec::new, |c| {
        c.poster_path
            .map(|sha| ("Primary", sha))
            .into_iter()
            .chain(c.backdrop_path.map(|sha| ("Backdrop", sha)))
            .collect()
    }))
}

/// `(sha256, mime)` of one cached series image.
pub(super) async fn image_asset(
    state: &AppState,
    tmdb_id: i64,
    image_type: &str,
    request_id: &str,
) -> Result<Option<(String, String)>, ApiError> {
    let Some((_, sha)) = images(state, &[], tmdb_id, request_id)
        .await?
        .into_iter()
        .find(|(kind, _)| kind.eq_ignore_ascii_case(image_type))
    else {
        return Ok(None);
    };
    Ok(MediaRepo::get_image_asset_by_sha256(state.db.pool(), &sha)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
        .map(|asset| (asset.sha256_hex, asset.mime_type)))
}
