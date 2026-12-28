//! Single-port (`:8080`) Axum router assembly and middleware stack (`DOC-02` & `DOC-04`).

pub mod account_relink;
pub mod acquisition;
pub mod assistant;
pub mod auth_middleware;
pub mod borrow_play;
pub mod cache;
pub mod cloud_drive;
pub mod collections;
pub mod config_backup;
pub mod danmaku;
pub mod database_cleanup;
pub mod diag_logs;
pub mod doctor;
pub mod embedded_subtitle;
pub mod error;
pub mod events;
pub mod library_covers;
pub mod live_subtitle;
pub mod logo_sync;
pub mod notifications;
pub mod now_playing;
pub mod outbox_worker;
pub mod playback_pool;
pub mod playback_warm;
pub mod plugin_badges;
pub mod plugin_hooks;
pub mod plugin_market;
pub mod plugin_schedule;
pub mod plugin_theme;
mod probe_queue;
pub mod probe_service;
pub mod rapid_ingest;
pub mod ratings;
mod read_ahead;
pub mod requests;
pub mod resource_search;
pub mod response;
pub mod routes;
pub mod season_poster_sync;
pub mod series_progress;
pub mod share_convert;
pub mod share_patrol;
pub mod shutdown;
pub mod skip;
pub mod state;
pub mod subtitle_fill;
pub mod subtitles;
pub mod telegram;
pub mod transcode;
pub mod unlock;
pub mod update;
pub mod upgrade;
pub mod usage;
pub mod viewer_network;
pub mod workflow;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::{Request, header};
use axum::routing::{delete, get, patch, post, put};
use tower_http::request_id::{PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::trace::TraceLayer;

use crate::response::MeridianRequestIdMaker;
use crate::state::AppState;

/// Assembles the complete Meridian HTTP router with request IDs, tracing, API endpoints,
/// and embedded SPA fallback.
#[allow(clippy::too_many_lines)]
pub fn build_router(state: AppState) -> Router {
    let req_id_header = header::HeaderName::from_static("x-request-id");

    let api_routes = Router::new()
        .route("/system/health", get(routes::system::system_health))
        .route("/system/overview", get(routes::system::system_overview))
        .route("/system/usage", get(routes::system::system_usage))
        .route("/system/now-playing", get(routes::system::now_playing))
        .route(
            "/system/logs",
            get(routes::system::get_system_logs).delete(routes::system::clear_system_logs),
        )
        .route("/system/update/notes", get(routes::system::update_notes))
        .route(
            "/system/update",
            get(routes::system::check_update).post(routes::system::apply_update),
        )
        .route("/system/restart", post(routes::system::restart))
        .route(
            "/system/config-backup/summary",
            get(routes::config_backup::backup_summary),
        )
        .route(
            "/system/config-backup/export",
            post(routes::config_backup::export_config),
        )
        .route(
            "/system/config-backup/preview",
            post(routes::config_backup::preview_config)
                .layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/system/config-backup/import",
            post(routes::config_backup::import_config)
                .layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/settings/branding",
            get(routes::system::get_branding_settings)
                .put(routes::system::update_branding_settings),
        )
        .route(
            "/settings/storage-paths",
            get(routes::system::get_storage_paths).put(routes::system::update_storage_paths),
        )
        .route(
            "/settings/cloud-workspace",
            get(routes::system::get_cloud_workspace).put(routes::system::update_cloud_workspace),
        )
        .route(
            "/settings/cloud-workspace/bootstrap",
            post(routes::system::bootstrap_cloud_workspace),
        )
        .route("/auth/login", post(routes::auth::login))
        .route("/auth/logout", post(routes::auth::logout))
        .route("/auth/me", get(routes::auth::me))
        .route("/wizard/status", get(routes::wizard::status))
        .route("/wizard/115/qr/start", post(routes::wizard::start_115_qr))
        .route("/wizard/115/qr/poll", post(routes::wizard::poll_115_qr))
        .route(
            "/wizard/115/openapi/qr/start",
            post(routes::wizard::start_115_openapi_qr),
        )
        .route(
            "/wizard/115/openapi/qr/poll",
            post(routes::wizard::poll_115_openapi_qr),
        )
        .route("/wizard/bootstrap", post(routes::wizard::bootstrap))
        .route("/accounts", get(routes::storage::list_accounts))
        .route(
            "/accounts/115/client-apps",
            get(routes::storage::list_client_apps),
        )
        .route("/accounts/115/qr/start", post(routes::storage::start_qr))
        .route("/accounts/115/qr/poll", post(routes::storage::poll_qr))
        .route(
            "/accounts/115/openapi/qr/start",
            post(routes::storage::start_openapi_qr),
        )
        .route(
            "/accounts/115/openapi/qr/poll",
            post(routes::storage::poll_openapi_qr),
        )
        .route("/accounts/115", post(routes::storage::create_p115_account))
        .route(
            "/accounts/{id}",
            patch(routes::storage::update_account).delete(routes::storage::delete_account),
        )
        .route(
            "/accounts/{id}/removal-impact",
            get(routes::storage::account_removal_impact),
        )
        .route("/accounts/{id}/probe", post(routes::storage::probe_account))
        .route(
            "/accounts/{id}/speedtest",
            post(routes::pool::speedtest_account),
        )
        .route("/playback-pool", get(routes::pool::get_pool))
        .route(
            "/playback-pool/settings",
            put(routes::pool::update_pool_settings),
        )
        .route(
            "/accounts/{id}/guard/reset",
            post(routes::storage::reset_account_guard),
        )
        .route("/libraries", get(routes::storage::list_libraries))
        .route("/libraries/{id}", patch(routes::storage::update_library))
        .route(
            "/libraries/{id}/cover",
            get(routes::storage::serve_library_cover),
        )
        .route(
            "/libraries/sync-from-preset",
            post(routes::storage::sync_libraries_from_preset),
        )
        .route("/fs/sources", get(routes::files::list_sources))
        .route("/fs/list", get(routes::files::list_entries))
        .route("/fs/mkdir", post(routes::files::mkdir))
        .route("/fs/rename", post(routes::files::rename))
        .route("/fs/move", post(routes::files::move_items))
        .route("/fs/copy", post(routes::files::copy_items))
        .route("/fs/delete", post(routes::files::delete_items))
        .route("/fs/recycle", get(routes::recycle::list))
        .route("/fs/recycle/restore", post(routes::recycle::restore))
        .route("/fs/recycle/delete", post(routes::recycle::delete))
        .route("/fs/recycle/clear", post(routes::recycle::clear))
        .route("/fs/upload-to-115", post(routes::files::upload_to_115))
        .route("/assistant/state", get(routes::assistant::get_state))
        .route(
            "/assistant/settings",
            put(routes::assistant::update_settings),
        )
        .route(
            "/assistant/sessions",
            get(routes::assistant::list_sessions).post(routes::assistant::create_session),
        )
        .route(
            "/assistant/sessions/{id}",
            patch(routes::assistant::rename_session).delete(routes::assistant::delete_session),
        )
        .route(
            "/assistant/sessions/{id}/messages",
            get(routes::assistant::list_messages).post(routes::assistant::send_message),
        )
        .route(
            "/assistant/sessions/{id}/messages/{message_id}/press",
            post(routes::assistant::press_button),
        )
        .route(
            "/assistant/sessions/{id}/stop",
            post(routes::assistant::stop_turn),
        )
        .route("/shares/list", post(routes::shares::list_share))
        .route("/shares/receive", post(routes::shares::receive_share))
        .route("/shares/ingest", post(routes::shares::ingest_share))
        .route(
            "/shares/ingested",
            get(routes::shares::list_ingested_shares),
        )
        .route("/shares/validate", post(routes::shares::validate_shares))
        .route("/shares/check", post(routes::shares::check_one_share))
        .route("/shares/purge", post(routes::shares::purge_expired_shares))
        .route("/shares/convert", post(routes::shares::convert_shares))
        .merge(preset_routes())
        .merge(media_routes())
        .merge(library_preview_routes())
        .merge(quality_routes())
        .merge(ecosystem_routes())
        .merge(plugin_market_routes())
        .merge(workflow_routes())
        .merge(network_routes())
        .route("/theme/active", get(plugin_theme::active_theme))
        .route("/theme/wallpaper", get(plugin_theme::wallpaper))
        .route("/badges/active", get(plugin_badges::active_badges))
        .route("/badges/image/{key}", get(plugin_badges::badge_image))
        .route(
            "/danmaku/client-endpoint",
            get(routes::danmaku_compat::get_client_endpoint),
        )
        .route(
            "/danmaku/client-endpoint/rotate",
            post(routes::danmaku_compat::rotate_client_token),
        )
        .route(
            "/playback/{media_file_id}/danmaku",
            get(routes::playback::get_danmaku),
        );

    let inner = Router::new()
        .route("/healthz", get(routes::system::healthz))
        .route(
            "/play/relay/{token}",
            get(cloud_drive::relay).head(cloud_drive::relay),
        )
        .route(
            "/play/{token}/{filename}",
            get(routes::playback::play_signed_media).head(routes::playback::play_signed_media),
        )
        .route(
            "/play/{token}/subtitles/{subtitle}",
            get(routes::playback::play_signed_subtitle),
        )
        .nest("/api/v1", api_routes)
        .nest("/api/v2", routes::danmaku_compat::dandanplay_router())
        .nest(
            "/danmaku/{token}/api/v2",
            routes::danmaku_compat::dandanplay_router(),
        )
        .nest("/emby", routes::emby::emby_router())
        .fallback(routes::frontend::serve_spa)
        .with_state(state);

    Router::new()
        .fallback_service(
            tower::ServiceBuilder::new()
                .layer(axum::middleware::from_fn(
                    routes::emby::compat::emby_normalize_and_trace,
                ))
                .service(inner),
        )
        .layer(PropagateRequestIdLayer::new(req_id_header.clone()))
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &Request<_>| {
                let path = request.uri().path();
                // Never log query credentials or the dedicated token embedded in a client URL.
                let path = if path.starts_with("/danmaku/") {
                    "/danmaku/{token}/api/v2"
                } else {
                    path
                };
                tracing::debug_span!("request", method = %request.method(), path)
            }),
        )
        .layer(SetRequestIdLayer::new(
            req_id_header,
            MeridianRequestIdMaker,
        ))
}

fn preset_routes() -> Router<AppState> {
    Router::new()
        .route("/presets", get(routes::presets::list_all))
        .route(
            "/presets/{domain}",
            get(routes::presets::get_domain).put(routes::presets::update_domain),
        )
        .route(
            "/presets/{domain}/revisions",
            get(routes::presets::list_revisions),
        )
        .route(
            "/presets/{domain}/rollback",
            post(routes::presets::rollback_domain),
        )
}

fn library_preview_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/library-preview/libraries",
            get(routes::library_preview::list_libraries),
        )
        .route(
            "/library-preview/items",
            get(routes::library_preview::list_items),
        )
        .route(
            "/library-preview/items/delete",
            post(routes::library_preview::delete_items),
        )
        .route(
            "/library-preview/items/{id}/episodes",
            get(routes::library_preview::list_episodes),
        )
        .route(
            "/library-preview/items/{id}/episodes/{episode_id}/delete",
            post(routes::library_preview::delete_episode),
        )
        .route(
            "/library-preview/items/{id}/save-share",
            post(routes::library_preview::save_share),
        )
        .route(
            "/library-preview/items/{id}/refresh-metadata",
            post(routes::library_preview::refresh_metadata),
        )
        .route(
            "/library-preview/items/{id}/fill-subtitles",
            post(routes::library_preview::fill_subtitles),
        )
        .route(
            "/library-preview/items/{id}/progress",
            get(routes::library_preview::series_progress),
        )
        .route(
            "/library-preview/items/{id}/upgrades",
            post(routes::library_preview::check_upgrades),
        )
        .route(
            "/library-preview/items/{id}/upgrades/take",
            post(routes::library_preview::take_upgrade),
        )
        .route(
            "/library-preview/items/{id}/subscribe",
            post(routes::library_preview::subscribe_season),
        )
}

#[allow(clippy::too_many_lines)]
fn media_routes() -> Router<AppState> {
    Router::new()
        .route("/cinema/home", get(routes::playback::cinema_home))
        .route("/cinema/items", get(routes::playback::cinema_items))
        .route("/cinema/collections", get(collections::list_collections))
        .route(
            "/cinema/collections/{tmdb_id}",
            get(collections::get_collection),
        )
        .route(
            "/cinema/items/{id}",
            get(routes::playback::cinema_item_detail),
        )
        .route("/cinema/items/{id}/ratings", get(ratings::get_item_ratings))
        .route(
            "/cinema/items/{id}/favorite",
            put(routes::playback::set_cinema_favorite),
        )
        .route(
            "/cinema/items/{id}/skip-rules",
            get(routes::playback::list_skip_rules).put(routes::playback::save_skip_rule),
        )
        .route(
            "/playback/{media_file_id}/session",
            post(routes::playback::create_playback_session),
        )
        .route(
            "/playback/{media_file_id}/transcode",
            post(routes::transcode::create_transcode),
        )
        .route(
            "/playback/transcode/{session_id}",
            delete(routes::transcode::close_transcode),
        )
        .route(
            "/playback/transcode/{session_id}/{name}",
            get(routes::transcode::transcode_file),
        )
        .route(
            "/playback/progress",
            put(routes::playback::update_playback_progress),
        )
        .route(
            "/playback/{media_item_id}/played",
            post(routes::playback::mark_media_played),
        )
        .route(
            "/settings/scraper",
            get(routes::media::get_scraper_settings).put(routes::media::update_scraper_settings),
        )
        .route(
            "/settings/scraper/test",
            post(routes::media::test_scraper_connection),
        )
        .route(
            "/settings/media-probe",
            get(routes::media::get_media_probe_settings)
                .put(routes::media::update_media_probe_settings),
        )
        .route(
            "/settings/media-probe/probe-all",
            post(routes::media::probe_all_media),
        )
        .route(
            "/settings/ai-recognition",
            get(routes::media::get_ai_settings).put(routes::media::update_ai_settings),
        )
        .route(
            "/settings/ai-recognition/models",
            post(routes::media::fetch_ai_models),
        )
        .route(
            "/settings/ai-recognition/test",
            post(routes::media::test_ai_connection),
        )
        .route("/media/scan", post(routes::media::trigger_media_scan))
        .route("/media/sync-strm", post(routes::media::sync_strm_exports))
        .route(
            "/media/download-subtitles",
            post(routes::media::download_subtitles),
        )
        .route("/media/parse-preview", post(routes::media::parse_preview))
        .route("/media/search", get(routes::media::search_media))
        .route("/media/{id}", get(routes::media::get_media_detail))
        .route(
            "/media/{id}/ai-translate",
            post(routes::media::ai_translate_media_item),
        )
        .route(
            "/media/{file_id}/probe",
            post(routes::media::probe_media_file),
        )
        .route("/images/{sha256}", get(routes::media::serve_cached_image))
        .route(
            "/rules/recognition",
            get(routes::media::list_recognition_rules).post(routes::media::create_recognition_rule),
        )
        .route(
            "/rules/recognition/{id}",
            put(routes::media::update_recognition_rule)
                .delete(routes::media::delete_recognition_rule),
        )
        .route("/organize/logs", get(routes::media::list_organize_logs))
        .route(
            "/organize/log-groups",
            get(routes::media::list_organize_log_groups),
        )
        .route(
            "/organize/log-groups/{key}/logs",
            get(routes::media::list_organize_group_logs),
        )
        .route(
            "/organize/logs/batch/delete",
            post(routes::media::delete_organize_logs),
        )
        .route(
            "/organize/logs/cleanup",
            post(routes::media::cleanup_organize_logs),
        )
        .route(
            "/organize/logs/batch/reidentify",
            post(routes::media::batch_reidentify_organize_logs),
        )
        .route(
            "/organize/logs/batch/rollback",
            post(routes::media::batch_rollback_organize_logs),
        )
        .route(
            "/organize/logs/{id}/reidentify",
            post(routes::media::reidentify_organize_log),
        )
        .route(
            "/organize/logs/{id}/rollback",
            post(routes::media::rollback_organize_log),
        )
        .route(
            "/organize/logs/{id}/ai-identify",
            post(routes::media::ai_identify_organize_log),
        )
}

fn network_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/settings/network-proxy",
            get(routes::network::get_proxy_settings).put(routes::network::update_proxy_settings),
        )
        .route(
            "/settings/network-proxy/test",
            post(routes::network::test_proxy),
        )
        .route(
            "/settings/ratings",
            get(ratings::get_settings).put(ratings::update_settings),
        )
        .route(
            "/settings/transcoding",
            get(routes::transcode::get_settings).put(routes::transcode::update_settings),
        )
}

fn quality_routes() -> Router<AppState> {
    Router::new()
        .route("/washing/precheck", post(routes::quality::precheck))
        .route("/washing/recompute", post(routes::quality::recompute))
        .route(
            "/washing/replace",
            get(routes::quality::get_replace_settings)
                .put(routes::quality::update_replace_settings),
        )
        .route(
            "/media/files/{id}/lock",
            put(routes::quality::set_file_lock),
        )
        .route("/dedup/plans", get(routes::quality::dedup_plan))
        .route("/dedup/plans/execute", post(routes::quality::dedup_execute))
}

fn workflow_routes() -> Router<AppState> {
    use routes::workflows as wf;
    Router::new()
        .route("/doctor", get(wf::doctor))
        .route(
            "/doctor/cleanup",
            get(wf::scan_database).post(wf::clean_database),
        )
        .route(
            "/workflows",
            get(wf::list_workflows).post(wf::create_workflow),
        )
        .route("/workflows/nodes", get(wf::node_catalog))
        .route(
            "/workflows/{id}",
            get(wf::get_workflow)
                .put(wf::save_workflow)
                .delete(wf::delete_workflow),
        )
        .route("/workflows/{id}/enabled", patch(wf::set_workflow_enabled))
        .route("/workflows/{id}/run", post(wf::run_workflow))
        .route("/workflows/{id}/runs", get(wf::list_workflow_runs))
        .route("/workflows/runs", get(wf::list_all_workflow_runs))
        .route(
            "/workflows/runs/batch/delete",
            post(wf::delete_workflow_runs),
        )
        .route("/workflows/runs/cleanup", post(wf::cleanup_workflow_runs))
        .route("/workflows/runs/{run_id}", get(wf::get_workflow_run))
        .route(
            "/workflows/runs/{run_id}/cancel",
            post(wf::cancel_workflow_run),
        )
}

fn plugin_market_routes() -> Router<AppState> {
    use routes::plugin_market as market;
    Router::new()
        .route("/plugins/market", get(market::get_market))
        .route("/plugins/market/install", post(market::install_plugin))
        .route("/plugins/repositories", post(market::add_repository))
        .route(
            "/plugins/repositories/sync",
            post(market::sync_repositories),
        )
        .route(
            "/plugins/repositories/{id}",
            delete(market::delete_repository),
        )
        .route("/plugins/packages/{id}", delete(market::uninstall_package))
}

fn ecosystem_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/users",
            get(routes::users::list_users).post(routes::users::create_user),
        )
        .route(
            "/users/{id}",
            patch(routes::users::update_user).delete(routes::users::delete_user),
        )
        .route("/outbox/jobs", get(routes::outbox::list_outbox_jobs))
        .route(
            "/outbox/restart-hold",
            post(routes::outbox::resolve_restart_hold),
        )
        .route("/outbox/jobs/{id}", get(routes::outbox::get_outbox_job))
        .route(
            "/outbox/jobs/batch/delete",
            post(routes::outbox::delete_outbox_jobs),
        )
        .route(
            "/outbox/jobs/cleanup",
            post(routes::outbox::cleanup_outbox_jobs),
        )
        .route(
            "/outbox/jobs/{id}/cancel",
            post(routes::outbox::cancel_outbox_job),
        )
        .route(
            "/outbox/jobs/{id}/retry",
            post(routes::outbox::retry_outbox_job),
        )
        .route("/events", get(routes::outbox::sse_events))
        .route(
            "/discover/browse-sources",
            get(routes::discover::browse_sources),
        )
        .route(
            "/discover/charts",
            get(routes::discover::get_discover_charts),
        )
        .route(
            "/subscriptions",
            get(routes::discover::list_subscriptions).post(routes::discover::create_subscription),
        )
        .route(
            "/subscriptions/calendar",
            get(routes::discover::subscription_calendar),
        )
        .route(
            "/subscriptions/{id}/refresh",
            post(routes::discover::refresh_subscription),
        )
        .route(
            "/subscriptions/{id}",
            axum::routing::delete(routes::discover::delete_subscription),
        )
        .route(
            "/subscriptions/{id}/acquire",
            post(routes::acquisitions::acquire_subscription),
        )
        .route(
            "/discover/resources/search",
            post(routes::acquisitions::search_resources),
        )
        .route(
            "/discover/resources/rapid-preview",
            post(routes::acquisitions::preview_rapid_resource),
        )
        .route(
            "/discover/resources/take",
            post(routes::acquisitions::take_resource),
        )
        .route(
            "/acquisitions",
            get(routes::acquisitions::list_acquisitions),
        )
        .route(
            "/acquisitions/channels",
            get(routes::acquisitions::list_channels).put(routes::acquisitions::update_channels),
        )
        .route(
            "/acquisitions/delete",
            post(routes::acquisitions::delete_acquisitions),
        )
        .merge(request_routes())
        .merge(plugin_routes())
}

fn request_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/requests",
            get(routes::requests::list_requests).post(routes::requests::create_request),
        )
        .route(
            "/requests/seasons/{tmdb_id}",
            get(routes::requests::list_seasons),
        )
        .route("/requests/link-source", post(routes::requests::link_source))
        .route(
            "/requests/{id}",
            patch(routes::requests::edit_request).delete(routes::requests::delete_request),
        )
        .route(
            "/requests/{id}/approve",
            post(routes::requests::approve_request),
        )
        .route(
            "/requests/{id}/status",
            post(routes::requests::decide_request),
        )
        .route("/requests/{id}/link", post(routes::requests::link_request))
}

fn plugin_routes() -> Router<AppState> {
    Router::new()
        .route("/plugins", get(routes::plugins::list_plugins))
        .route(
            "/plugins/layout",
            put(routes::plugins::update_plugin_layout),
        )
        .route(
            "/plugins/bootstrap-samples",
            post(routes::plugins::bootstrap_sample_plugins),
        )
        .route(
            "/plugins/{package_id}/clones",
            post(routes::plugins::create_plugin_clone),
        )
        .route(
            "/plugins/instances/{id}",
            patch(routes::plugins::update_plugin_instance)
                .delete(routes::plugins::delete_plugin_instance),
        )
        .route(
            "/plugins/instances/{id}/drive",
            get(routes::plugins::get_drive_footprint),
        )
        .route(
            "/plugins/instances/{id}/storage/list",
            get(routes::plugins::list_plugin_storage),
        )
        .route(
            "/plugins/instances/{id}/storage/direct-url",
            post(routes::plugins::resolve_plugin_storage_url),
        )
        .route(
            "/plugins/instances/{id}/actions/{action_id}",
            post(routes::plugins::run_plugin_action),
        )
}
