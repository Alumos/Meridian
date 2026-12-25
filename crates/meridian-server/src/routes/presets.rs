//! Preset inspection, RFC 7396 override updates, revision history, and rollback endpoints.

use axum::Json;
use axum::extract::{Path, State};
use meridian_core::{
    InheritanceMode, OfficialPreset, PresetDomain, evaluate_effective_config, find_official_preset,
    official_presets_for_domain,
};
use meridian_db::{PresetBindingRow, PresetRepo, PresetRevisionRow, SavePresetBindingParams};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::auth_middleware::AdminUser;
use crate::error::ApiError;
use crate::response::{ApiSuccess, RequestId};
use crate::state::AppState;

/// Combined view of one preset domain (active binding, evaluated config, and official choices).
#[derive(Debug, Serialize)]
pub struct PresetDomainView {
    pub domain: PresetDomain,
    pub display_name: &'static str,
    pub description: &'static str,
    pub active_preset_id: String,
    pub active_preset_version: String,
    pub inheritance_mode: InheritanceMode,
    pub override_patch: Value,
    pub effective_config: Value,
    pub current_revision: i32,
    #[serde(with = "time::serde::rfc3339::option")]
    pub updated_at: Option<OffsetDateTime>,
    pub options: Vec<OfficialPreset>,
}

/// Request body for `PUT /api/v1/presets/{domain}`.
#[derive(Debug, Deserialize)]
pub struct UpdatePresetRequest {
    pub preset_id: String,
    #[serde(default)]
    pub inheritance_mode: InheritanceMode,
    #[serde(default = "empty_object")]
    pub override_patch: Value,
    pub change_summary: Option<String>,
}

fn empty_object() -> Value {
    json!({})
}

/// Request body for `POST /api/v1/presets/{domain}/rollback`.
#[derive(Debug, Deserialize)]
pub struct RollbackPresetRequest {
    pub revision_no: i32,
}

/// `GET /api/v1/presets` returns all four preset domains with active bindings and catalog options.
pub async fn list_all(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
) -> Result<ApiSuccess<Vec<PresetDomainView>>, ApiError> {
    let bindings = PresetRepo::list_bindings(state.db.pool())
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let mut views = Vec::with_capacity(4);
    for domain in PresetDomain::all() {
        let row = bindings
            .iter()
            .find(|b| b.domain == domain.as_str())
            .cloned();
        views.push(build_domain_view(domain, row, &request_id)?);
    }

    Ok(ApiSuccess::ok(views, request_id))
}

/// `GET /api/v1/presets/{domain}` returns a single preset domain view.
pub async fn get_domain(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Path(raw_domain): Path<String>,
) -> Result<ApiSuccess<PresetDomainView>, ApiError> {
    let domain = parse_domain(&raw_domain, &request_id)?;
    let row = PresetRepo::get_binding(state.db.pool(), domain)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let view = build_domain_view(domain, row, &request_id)?;
    Ok(ApiSuccess::ok(view, request_id))
}

/// `PUT /api/v1/presets/{domain}` switches presets or applies RFC 7396 override patches with
/// automatic revision numbering.
pub async fn update_domain(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(admin): AdminUser,
    Path(raw_domain): Path<String>,
    Json(payload): Json<UpdatePresetRequest>,
) -> Result<ApiSuccess<PresetDomainView>, ApiError> {
    let domain = parse_domain(&raw_domain, &request_id)?;
    let official = find_official_preset(&payload.preset_id).ok_or_else(|| {
        ApiError::not_found(format!("未找到预设: {}", payload.preset_id), &request_id)
    })?;

    let (binding, _) = PresetRepo::save_binding(
        state.db.pool(),
        SavePresetBindingParams {
            domain,
            preset_id: official.id.to_owned(),
            preset_version: official.version.to_owned(),
            inheritance_mode: payload.inheritance_mode,
            override_patch: payload.override_patch,
            change_summary: payload.change_summary,
            actor_user_id: Some(admin.user_id),
        },
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let view = build_domain_view(domain, Some(binding), &request_id)?;
    Ok(ApiSuccess::ok(view, request_id))
}

/// `GET /api/v1/presets/{domain}/revisions` returns immutable revision history (newest first).
pub async fn list_revisions(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    _admin: AdminUser,
    Path(raw_domain): Path<String>,
) -> Result<ApiSuccess<Vec<PresetRevisionRow>>, ApiError> {
    let domain = parse_domain(&raw_domain, &request_id)?;
    let revisions = PresetRepo::list_revisions(state.db.pool(), domain)
        .await
        .map_err(|err| ApiError::from_db(&err, &request_id))?;

    Ok(ApiSuccess::ok(revisions, request_id))
}

/// `POST /api/v1/presets/{domain}/rollback` restores a previous revision as a fresh revision entry.
pub async fn rollback_domain(
    State(state): State<AppState>,
    RequestId(request_id): RequestId,
    AdminUser(admin): AdminUser,
    Path(raw_domain): Path<String>,
    Json(payload): Json<RollbackPresetRequest>,
) -> Result<ApiSuccess<PresetDomainView>, ApiError> {
    let domain = parse_domain(&raw_domain, &request_id)?;
    let (binding, _) = PresetRepo::rollback_to_revision(
        state.db.pool(),
        domain,
        payload.revision_no,
        Some(admin.user_id),
    )
    .await
    .map_err(|err| ApiError::from_db(&err, &request_id))?;

    let view = build_domain_view(domain, Some(binding), &request_id)?;
    Ok(ApiSuccess::ok(view, request_id))
}

fn parse_domain(raw: &str, request_id: &str) -> Result<PresetDomain, ApiError> {
    raw.parse::<PresetDomain>()
        .map_err(|err| ApiError::from_preset(&err, request_id))
}

fn build_domain_view(
    domain: PresetDomain,
    row: Option<PresetBindingRow>,
    request_id: &str,
) -> Result<PresetDomainView, ApiError> {
    let options = official_presets_for_domain(domain);
    if let Some(binding) = row {
        let spec = binding
            .to_spec()
            .map_err(|err| ApiError::from_db(&err, request_id))?;
        let effective = evaluate_effective_config(&spec)
            .map_err(|err| ApiError::from_preset(&err, request_id))?;
        Ok(PresetDomainView {
            domain,
            display_name: domain.display_name(),
            description: domain.description(),
            active_preset_id: binding.preset_id,
            active_preset_version: binding.preset_version,
            inheritance_mode: spec.inheritance_mode,
            override_patch: binding.override_patch,
            effective_config: effective,
            current_revision: binding.current_revision,
            updated_at: Some(binding.updated_at),
            options,
        })
    } else {
        let default_opt = options
            .first()
            .ok_or_else(|| ApiError::internal(request_id))?;
        Ok(PresetDomainView {
            domain,
            display_name: domain.display_name(),
            description: domain.description(),
            active_preset_id: default_opt.id.to_owned(),
            active_preset_version: default_opt.version.to_owned(),
            inheritance_mode: InheritanceMode::Linked,
            override_patch: json!({}),
            effective_config: default_opt.config.clone(),
            current_revision: 0,
            updated_at: None,
            options,
        })
    }
}
