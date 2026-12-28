//! Media requests: people with the permission file and withdraw their own, administrators
//! decide on all of them.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use meridian_db::{
    AcquisitionRepo, DiscoverRepo, MediaRequestRecord, RequestCounts, RequestFilter, RequestRepo,
    UserRepo,
};
use meridian_media::parse_media_filename;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::auth_middleware::{AdminUser, AuthUser, RequestUser};
use crate::error::ApiError;
use crate::requests::{self, NewRequest, RequestLink, clean_text};
use crate::response::{ApiSuccess, RequestId};
use crate::routes::records::{PageQuery, default_page_size};
use crate::routes::users::deserialize_double_option;
use crate::state::AppState;
use crate::unlock::{Channels, DEFAULT_UNIT, work_key};

/// Points one channel took for a title.
#[derive(Debug, Clone, Serialize)]
pub struct Spent {
    pub channel: String,
    pub unit: String,
    pub points: i64,
}

/// A request as the pages show it. The requester does not see how it is fetched.
#[derive(Debug, Serialize)]
pub struct RequestView {
    #[serde(flatten)]
    pub record: MediaRequestRecord,
    pub poster_url: Option<String>,
    /// On the whole title, by all channels.
    pub spent: Vec<Spent>,
}

/// Query of `GET /api/v1/requests`.
#[derive(Debug, Deserialize)]
pub struct RequestsQuery {
    #[serde(default = "crate::routes::records::default_page")]
    pub page: i64,
    #[serde(default = "default_page_size")]
    pub page_size: i64,
    pub status: Option<String>,
    /// Only the caller's own; always so for anyone but administrators.
    #[serde(default)]
    pub mine: bool,
}

/// A page of requests, and how many there are in each state.
#[derive(Debug, Serialize)]
pub struct RequestsPage {
    pub items: Vec<RequestView>,
    pub total: i64,
    pub counts: RequestCounts,
    pub page: i64,
    pub page_size: i64,
}

fn for_requester(user: &AuthUser, mut r: MediaRequestRecord) -> MediaRequestRecord {
    if !r.library_id.is_some_and(|id| user.sees_library(id)) {
        r.media_item_id = None;
    }
    r.library_id = None;
    r.subscription_id = None;
    r.search_note = None;
    r.activity = None;
    r
}

/// Records with their posters and, for administrators, what the channels took for each title.
async fn views(
    state: &AppState,
    user: &AuthUser,
    records: Vec<MediaRequestRecord>,
) -> Result<Vec<RequestView>, meridian_db::DbError> {
    let tmdb = state.media_pipeline.build_tmdb_client().await.ok();
    let poster_url = |r: &MediaRequestRecord| {
        let path = r.poster_path.as_deref()?;
        Some(tmdb.as_ref()?.image_url(path, "w342"))
    };
    if !user.is_admin() {
        return Ok(records
            .into_iter()
            .map(|r| RequestView {
                poster_url: poster_url(&r),
                record: for_requester(user, r),
                spent: Vec::new(),
            })
            .collect());
    }
    let key =
        |r: &MediaRequestRecord| work_key(&r.media_source, &r.media_kind, &r.media_external_id);
    let works: Vec<String> = records.iter().map(key).collect();
    let rows = AcquisitionRepo::points_spent_on_each(state.db.pool(), &works).await?;
    let channels: HashMap<String, (String, String)> = if rows.is_empty() {
        HashMap::new()
    } else {
        Channels::load(state)
            .await
            .map(|c| c.list)
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.config.slug, (c.inst.display_name, c.config.unit)))
            .collect()
    };
    // A series is booked as a whole; its releases say which season they were.
    let rows: Vec<_> = rows
        .into_iter()
        .map(|(work, slug, release, points)| {
            let season = parse_media_filename(&release, None, None).season;
            (work, slug, season, points)
        })
        .collect();
    let spent_on = |r: &MediaRequestRecord| {
        let mut sums: Vec<(&str, i64)> = Vec::new();
        let work = key(r);
        for (_, slug, season, points) in rows.iter().filter(|(w, ..)| *w == work) {
            if r.season.is_some() && season.is_some() && r.season != *season {
                continue;
            }
            match sums.last_mut() {
                Some((last, sum)) if *last == slug.as_str() => *sum += points,
                _ => sums.push((slug, *points)),
            }
        }
        sums.into_iter()
            .map(|(slug, points)| {
                let (channel, unit) = channels
                    .get(slug)
                    .cloned()
                    .unwrap_or_else(|| (slug.to_owned(), DEFAULT_UNIT.to_owned()));
                Spent {
                    channel,
                    unit,
                    points,
                }
            })
            .collect()
    };
    Ok(records
        .into_iter()
        .map(|record| RequestView {
            spent: spent_on(&record),
            poster_url: poster_url(&record),
            record,
        })
        .collect())
}

async fn view(
    state: &AppState,
    user: &AuthUser,
    record: MediaRequestRecord,
    request_id: String,
) -> Result<ApiSuccess<RequestView>, ApiError> {
    let views = views(state, user, vec![record])
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    let view = views
        .into_iter()
        .next()
        .ok_or_else(|| ApiError::internal(&request_id))?;
    Ok(ApiSuccess::ok(view, request_id))
}

/// `GET /api/v1/requests` lists every request for administrators, else the caller's own.
pub async fn list_requests(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    RequestUser(user): RequestUser,
    Query(q): Query<RequestsQuery>,
) -> Result<ApiSuccess<RequestsPage>, ApiError> {
    let status = match q.status.as_deref() {
        None | Some("") => None,
        Some(s @ ("pending" | "approved" | "rejected" | "fulfilled")) => Some(s),
        Some(_) => {
            return Err(ApiError::bad_request(
                "INVALID_STATUS",
                "求片状态无效",
                &request_id,
            ));
        }
    };
    let (page, page_size, offset) = PageQuery {
        page: q.page,
        page_size: q.page_size,
    }
    .resolve();
    let filter = RequestFilter {
        requester: (q.mine || !user.is_admin()).then_some(user.user_id),
        status,
    };
    let pool = state.db.pool();
    let db_err = |err| ApiError::from_db(&err, &request_id);
    let (records, counts) = tokio::try_join!(
        RequestRepo::list(pool, filter, offset, page_size),
        RequestRepo::counts(pool, filter.requester),
    )
    .map_err(db_err)?;
    let items = views(&state, &user, records).await.map_err(db_err)?;
    Ok(ApiSuccess::ok(
        RequestsPage {
            items,
            total: match status {
                None => counts.total,
                Some("pending") => counts.pending,
                Some("approved") => counts.approved,
                Some("rejected") => counts.rejected,
                Some(_) => counts.fulfilled,
            },
            counts,
            page,
            page_size,
        },
        request_id,
    ))
}

/// Body of `POST /api/v1/requests`.
#[derive(Debug, Deserialize)]
pub struct CreateRequestBody {
    #[serde(flatten)]
    pub ask: NewRequest,
    /// Whom an administrator files it for; themselves without it.
    pub requester_id: Option<Uuid>,
}

/// `POST /api/v1/requests` files one request per season.
pub async fn create_request(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    RequestUser(user): RequestUser,
    Json(body): Json<CreateRequestBody>,
) -> Result<(StatusCode, ApiSuccess<Vec<MediaRequestRecord>>), ApiError> {
    let other = match body.requester_id.filter(|id| *id != user.user_id) {
        None => None,
        Some(_) if !user.is_admin() => {
            return Err(ApiError::forbidden("只能提交自己的求片", &request_id));
        }
        Some(id) => Some(
            UserRepo::find_by_id(state.db.pool(), id)
                .await
                .map_err(|err| ApiError::from_db(&err, &request_id))?
                .ok_or_else(|| ApiError::not_found("未找到指定的用户账号", &request_id))?,
        ),
    };
    let requester = other
        .as_ref()
        .map_or((user.user_id, user.username.as_str()), |u| {
            (u.id, u.username.as_str())
        });
    let mut created = requests::create(&state, requester, &body.ask, &request_id).await?;
    if !user.is_admin() {
        created = created
            .into_iter()
            .map(|r| for_requester(&user, r))
            .collect();
    }
    Ok((StatusCode::CREATED, ApiSuccess::ok(created, request_id)))
}

/// Body of `PATCH /api/v1/requests/{id}`; absent fields stay as they are.
#[derive(Debug, Deserialize)]
#[allow(clippy::option_option)]
pub struct EditRequestBody {
    pub season: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub note: Option<Option<String>>,
    /// Administrators only.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub reply: Option<Option<String>>,
}

async fn find(
    state: &AppState,
    user: &AuthUser,
    id: Uuid,
    request_id: &str,
) -> Result<MediaRequestRecord, ApiError> {
    RequestRepo::find(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, request_id))?
        .filter(|r| user.is_admin() || r.requester_id == user.user_id)
        .ok_or_else(|| ApiError::not_found("这条求片已经不在了", request_id))
}

/// `PATCH /api/v1/requests/{id}` changes the season and the texts; people can only change
/// their own while it is undecided.
pub async fn edit_request(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    RequestUser(user): RequestUser,
    AxumPath(id): AxumPath<Uuid>,
    Json(body): Json<EditRequestBody>,
) -> Result<ApiSuccess<RequestView>, ApiError> {
    let r = find(&state, &user, id, &request_id).await?;
    if !user.is_admin() && r.status != "pending" {
        return Err(ApiError::conflict(
            "REQUEST_DECIDED",
            "管理员已经处理了，不能再修改",
            &request_id,
        ));
    }
    if body.season.is_some_and(|s| !(0..=1000).contains(&s)) {
        return Err(ApiError::bad_request(
            "INVALID_SEASON",
            "季数无效",
            &request_id,
        ));
    }
    let text = |new: Option<Option<String>>, old: Option<String>| match new {
        Some(text) => clean_text(text.as_deref()),
        None => old,
    };
    let reply = if user.is_admin() { body.reply } else { None };
    RequestRepo::edit(
        state.db.pool(),
        id,
        body.season.or(r.season),
        text(body.note, r.note).as_deref(),
        text(reply, r.reply).as_deref(),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;
    requests::publish_change(&state, id, r.requester_id);
    let changed = find(&state, &user, id, &request_id).await?;
    view(&state, &user, changed, request_id).await
}

/// `DELETE /api/v1/requests/{id}` removes a request; people can withdraw or clear their own
/// unless it is being fetched. A subscription made for it goes on.
pub async fn delete_request(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    RequestUser(user): RequestUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<serde_json::Value>, ApiError> {
    let r = find(&state, &user, id, &request_id).await?;
    if !user.is_admin() && r.status == "approved" {
        return Err(ApiError::conflict(
            "REQUEST_DECIDED",
            "管理员已经同意，正在找资源，不能撤回",
            &request_id,
        ));
    }
    RequestRepo::delete(state.db.pool(), id)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;
    requests::publish_change(&state, id, r.requester_id);
    Ok(ApiSuccess::ok(json!({ "deleted": true }), request_id))
}

/// `POST /api/v1/requests/{id}/approve` has the resource channels search for it.
pub async fn approve_request(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(admin): AdminUser,
    AxumPath(id): AxumPath<Uuid>,
) -> Result<ApiSuccess<RequestView>, ApiError> {
    let r = requests::approve(&state, admin.user_id, id, &request_id).await?;
    view(&state, &admin, r, request_id).await
}

/// Body of `POST /api/v1/requests/{id}/status`.
#[derive(Debug, Deserialize)]
pub struct DecideBody {
    /// `rejected`, `fulfilled` or `pending`.
    pub status: String,
    pub reply: Option<String>,
}

/// `POST /api/v1/requests/{id}/status` turns a request down, ends it by hand, or reopens it.
pub async fn decide_request(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(admin): AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    Json(body): Json<DecideBody>,
) -> Result<ApiSuccess<RequestView>, ApiError> {
    if !matches!(body.status.as_str(), "rejected" | "fulfilled" | "pending") {
        return Err(ApiError::bad_request(
            "INVALID_STATUS",
            "求片状态无效",
            &request_id,
        ));
    }
    let r = requests::decide(
        &state,
        admin.user_id,
        id,
        &body.status,
        body.reply.as_deref(),
        &request_id,
    )
    .await?;
    view(&state, &admin, r, request_id).await
}

/// `POST /api/v1/requests/{id}/link` fetches it from a share, magnet or ed2k link.
pub async fn link_request(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(admin): AdminUser,
    AxumPath(id): AxumPath<Uuid>,
    Json(link): Json<RequestLink>,
) -> Result<ApiSuccess<RequestView>, ApiError> {
    let r = requests::ingest_link(&state, Some(admin.user_id), id, link, &request_id).await?;
    view(&state, &admin, r, request_id).await
}

/// `POST /api/v1/requests/link-source` tells which account reads a pasted share link.
pub async fn link_source(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Json(link): Json<RequestLink>,
) -> Result<ApiSuccess<serde_json::Value>, ApiError> {
    let source = requests::link_source(&state, &link.link)
        .await
        .map_err(|msg| ApiError::bad_request("REQUEST_LINK_FAILED", msg, &request_id))?;
    Ok(ApiSuccess::ok(json!(source), request_id))
}

/// One season of a series, as the request dialog offers it.
#[derive(Debug, Serialize)]
pub struct SeasonChoice {
    pub season: i32,
    pub episodes: i32,
    /// Episodes of it in the library.
    pub held: usize,
}

/// `GET /api/v1/requests/seasons/{tmdb_id}` lists the seasons of a series to choose from.
pub async fn list_seasons(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _user: RequestUser,
    AxumPath(tmdb_id): AxumPath<u64>,
) -> Result<ApiSuccess<Vec<SeasonChoice>>, ApiError> {
    let media_err = |err| ApiError::from_media(&err, &request_id);
    let client = state
        .media_pipeline
        .build_tmdb_client()
        .await
        .map_err(media_err)?;
    let details = client.tv_details(tmdb_id).await.map_err(media_err)?;
    let mut out = Vec::new();
    for s in details.seasons.iter().filter(|s| s.episode_count > 0) {
        let held = DiscoverRepo::list_indexed_episode_numbers(
            state.db.pool(),
            "tmdb",
            &tmdb_id.to_string(),
            s.season_number,
        )
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?
        .len();
        out.push(SeasonChoice {
            season: s.season_number,
            episodes: s.episode_count,
            held,
        });
    }
    // Specials last.
    out.sort_by_key(|s| (s.season == 0, s.season));
    Ok(ApiSuccess::ok(out, request_id))
}
