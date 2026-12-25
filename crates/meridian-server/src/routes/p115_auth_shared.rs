//! Shared 115 QR/OpenAPI authorization helpers reused by both wizard and console endpoints.

use axum::http::StatusCode;
use meridian_db::BootstrapP115Input;
use p115_client::{Credentials, OpenApiQrPollState, P115Client, QrPollState};
use p115_core::ClientApp;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::error::ApiError;
use crate::state::{
    AppState, ConfirmedOpenApiPending, ConfirmedP115Pending, PendingOpenApiQrSession,
    PendingQrSession,
};

/// Metadata describing one of the 18 supported 115 client endpoints (`ssoent`).
#[derive(Debug, Serialize)]
pub struct P115ClientOption {
    pub app: &'static str,
    pub ssoent: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub recommended: bool,
}

/// Request body for Cookie QR start endpoints.
#[derive(Debug, Deserialize)]
pub struct QrStartRequest {
    #[serde(default = "default_qr_app")]
    pub client_app: String,
}

fn default_qr_app() -> String {
    "apple_tv".to_owned()
}

/// Response payload returned by QR start endpoints.
#[derive(Debug, Serialize)]
pub struct QrStartResponse {
    pub session_id: Uuid,
    pub qrcode_url: String,
    pub client_app: String,
    pub ssoent: Option<String>,
    pub expires_in_sec: u64,
}

/// Request body for QR poll endpoints.
#[derive(Debug, Deserialize)]
pub struct QrPollRequest {
    pub session_id: Uuid,
}

/// Response payload returned by QR poll endpoints.
#[derive(Debug, Serialize)]
pub struct QrPollResponse {
    pub status: &'static str,
    pub pending_credential_id: Option<Uuid>,
    pub p115_uid: Option<String>,
    pub p115_user_name: Option<String>,
    pub ssoent: Option<String>,
}

impl QrPollResponse {
    const fn status_only(status: &'static str) -> Self {
        Self {
            status,
            pending_credential_id: None,
            p115_uid: None,
            p115_user_name: None,
            ssoent: None,
        }
    }
}

/// Request body for starting 115 `OpenAPI` PKCE QR authorization.
#[derive(Debug, Deserialize)]
pub struct OpenApiQrStartRequest {
    pub client_id: String,
}

/// Unified 115 binding payload accepted by both wizard bootstrap and console account creation.
#[derive(Debug, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum P115AccountInput {
    Skip,
    Qr {
        pending_credential_id: Uuid,
        display_name: Option<String>,
    },
    Cookie {
        cookie: String,
        #[serde(default = "default_qr_app")]
        client_app: String,
        display_name: Option<String>,
    },
    OpenapiQr {
        pending_credential_id: Uuid,
        display_name: Option<String>,
    },
    OpenapiToken {
        access_token: String,
        refresh_token: Option<String>,
        client_id: Option<String>,
        display_name: Option<String>,
    },
}

/// Starts a 115 Cookie QR session for any of the 18 supported [`ClientApp`] endpoints.
pub async fn start_cookie_qr_session(
    state: &AppState,
    raw_app: &str,
    request_id: &str,
) -> Result<QrStartResponse, ApiError> {
    let app = parse_client_app(raw_app, request_id)?;
    let client = P115Client::new(Credentials::Anonymous).map_err(|err| {
        tracing::error!(request_id, error = %err, "failed to build anonymous P115Client");
        ApiError::internal(request_id)
    })?;

    let qr = client.qr_start(app).await.map_err(|err| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "p115-qr-unavailable",
            "无法连接 115 扫码登录服务",
            "P115_QR_START_FAILED",
            format!("请求 115 扫码接口失败: {err}"),
            request_id,
        )
    })?;

    let session_id = Uuid::now_v7();
    let qrcode_url = qr.qrcode_url.clone();
    state.qr_sessions.insert(
        session_id,
        PendingQrSession {
            session: qr,
            client,
        },
    );

    Ok(QrStartResponse {
        session_id,
        qrcode_url,
        client_app: app.as_str().to_owned(),
        ssoent: Some(app.ssoent().to_owned()),
        expires_in_sec: 300,
    })
}

/// Polls a 115 Cookie QR session and stores confirmed cookies exclusively in server memory.
pub async fn poll_cookie_qr_session(
    state: &AppState,
    session_id: Uuid,
    request_id: &str,
) -> Result<QrPollResponse, ApiError> {
    let Some(pending) = state.qr_sessions.get(&session_id) else {
        return Ok(QrPollResponse::status_only("expired"));
    };

    let poll_state = pending
        .client
        .qr_poll(&pending.session)
        .await
        .map_err(|err| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "p115-qr-poll-failed",
                "轮询 115 扫码状态失败",
                "P115_QR_POLL_FAILED",
                format!("获取 115 扫码状态异常: {err}"),
                request_id,
            )
        })?;

    let resp = match poll_state {
        QrPollState::Waiting => QrPollResponse::status_only("waiting"),
        QrPollState::Scanned => QrPollResponse::status_only("scanned"),
        QrPollState::Cancelled => {
            state.qr_sessions.remove(&session_id);
            QrPollResponse::status_only("cancelled")
        }
        QrPollState::Expired => {
            state.qr_sessions.remove(&session_id);
            QrPollResponse::status_only("expired")
        }
        QrPollState::Confirmed(result) => {
            state.qr_sessions.remove(&session_id);
            let cookie_plaintext = result
                .credentials
                .cookie_header()
                .ok_or_else(|| ApiError::internal(request_id))?
                .to_owned();
            let pending_credential_id = Uuid::now_v7();
            let p115_uid = result.user_id.to_string();
            let ssoent = pending.session.app.ssoent().to_owned();
            let user_name = result.user_name.clone();

            state.pending_p115_creds.insert(
                pending_credential_id,
                ConfirmedP115Pending {
                    p115_uid: result.user_id,
                    user_name: user_name.clone(),
                    ssoent: ssoent.clone(),
                    app: pending.session.app,
                    cookie_plaintext,
                },
            );

            QrPollResponse {
                status: "confirmed",
                pending_credential_id: Some(pending_credential_id),
                p115_uid: Some(p115_uid),
                p115_user_name: Some(user_name),
                ssoent: Some(ssoent),
            }
        }
    };

    Ok(resp)
}

/// Starts a 115 `OpenAPI` PKCE QR authorization session.
pub async fn start_openapi_qr_session(
    state: &AppState,
    raw_client_id: &str,
    request_id: &str,
) -> Result<QrStartResponse, ApiError> {
    let client_id = raw_client_id.trim();
    if client_id.is_empty() {
        return Err(ApiError::bad_request(
            "MISSING_OPENAPI_CLIENT_ID",
            "请填写 115 开放平台应用的 AppID (client_id)",
            request_id,
        ));
    }

    let client = P115Client::new(Credentials::Anonymous).map_err(|err| {
        tracing::error!(request_id, error = %err, "failed to build anonymous P115Client");
        ApiError::internal(request_id)
    })?;

    let qr = client.openapi_qr_start(client_id).await.map_err(|err| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "p115-openapi-qr-unavailable",
            "发起 115 OpenAPI 扫码授权失败",
            "P115_OPENAPI_QR_START_FAILED",
            format!("请求 115 OpenAPI 授权二维码失败: {err}"),
            request_id,
        )
    })?;

    let session_id = Uuid::now_v7();
    let qrcode_url = qr.qrcode_url.clone();
    state.openapi_qr_sessions.insert(
        session_id,
        PendingOpenApiQrSession {
            session: qr,
            client,
        },
    );

    Ok(QrStartResponse {
        session_id,
        qrcode_url,
        client_app: "openapi".to_owned(),
        ssoent: None,
        expires_in_sec: 300,
    })
}

/// Polls an `OpenAPI` PKCE QR session and exchanges confirmed scans for OAuth tokens.
pub async fn poll_openapi_qr_session(
    state: &AppState,
    session_id: Uuid,
    request_id: &str,
) -> Result<QrPollResponse, ApiError> {
    let Some(pending) = state.openapi_qr_sessions.get(&session_id) else {
        return Ok(QrPollResponse::status_only("expired"));
    };

    let poll_state = pending
        .client
        .openapi_qr_poll(&pending.session)
        .await
        .map_err(|err| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "p115-openapi-poll-failed",
                "轮询 115 OpenAPI 授权状态失败",
                "P115_OPENAPI_QR_POLL_FAILED",
                format!("获取 OpenAPI 扫码状态异常: {err}"),
                request_id,
            )
        })?;

    let resp = match poll_state {
        OpenApiQrPollState::Waiting => QrPollResponse::status_only("waiting"),
        OpenApiQrPollState::Scanned => QrPollResponse::status_only("scanned"),
        OpenApiQrPollState::Cancelled => {
            state.openapi_qr_sessions.remove(&session_id);
            QrPollResponse::status_only("cancelled")
        }
        OpenApiQrPollState::Expired => {
            state.openapi_qr_sessions.remove(&session_id);
            QrPollResponse::status_only("expired")
        }
        OpenApiQrPollState::Confirmed(token) => {
            state.openapi_qr_sessions.remove(&session_id);
            let mut p115_uid = None;
            let mut user_name = "115 OpenAPI 授权用户".to_owned();

            if let Ok(authed) = P115Client::new(Credentials::OpenApi {
                access_token: token.access_token.clone(),
                refresh_token: Some(token.refresh_token.clone()),
            }) && let Ok(info) = authed.user_info_open().await
            {
                p115_uid = Some(info.user_id);
                if !info.user_name.trim().is_empty() {
                    user_name = info.user_name;
                }
            }

            let pending_credential_id = Uuid::now_v7();
            state.pending_openapi_creds.insert(
                pending_credential_id,
                ConfirmedOpenApiPending {
                    p115_uid,
                    user_name: user_name.clone(),
                    client_id: pending.session.client_id.clone(),
                    access_token: token.access_token,
                    refresh_token: token.refresh_token,
                    expires_in_sec: token.expires_in_sec,
                },
            );

            QrPollResponse {
                status: "confirmed",
                pending_credential_id: Some(pending_credential_id),
                p115_uid: p115_uid.map(|id| id.to_string()),
                p115_user_name: Some(user_name),
                ssoent: Some("OPENAPI".to_owned()),
            }
        }
    };

    Ok(resp)
}

/// Converts any of the 5 [`P115AccountInput`] variants into an encrypted storage account spec.
pub fn resolve_p115_account_input(
    state: &AppState,
    input: P115AccountInput,
    request_id: &str,
) -> Result<Option<BootstrapP115Input>, ApiError> {
    match input {
        P115AccountInput::Skip => Ok(None),
        P115AccountInput::Qr {
            pending_credential_id,
            display_name,
        } => resolve_cookie_qr(state, pending_credential_id, display_name, request_id).map(Some),
        P115AccountInput::Cookie {
            cookie,
            client_app,
            display_name,
        } => resolve_cookie_manual(&cookie, &client_app, display_name, request_id).map(Some),
        P115AccountInput::OpenapiQr {
            pending_credential_id,
            display_name,
        } => resolve_openapi_qr(state, pending_credential_id, display_name, request_id).map(Some),
        P115AccountInput::OpenapiToken {
            access_token,
            refresh_token,
            client_id,
            display_name,
        } => resolve_openapi_manual(
            &access_token,
            refresh_token.as_deref(),
            client_id.as_deref(),
            display_name,
            request_id,
        )
        .map(Some),
    }
}

fn resolve_cookie_qr(
    state: &AppState,
    pending_credential_id: Uuid,
    display_name: Option<String>,
    request_id: &str,
) -> Result<BootstrapP115Input, ApiError> {
    let pending = state
        .pending_p115_creds
        .remove(&pending_credential_id)
        .ok_or_else(|| {
            ApiError::bad_request(
                "EXPIRED_QR_CREDENTIAL",
                "115 扫码凭据已过期，请重新扫码确认",
                request_id,
            )
        })?;

    let account_name = display_name
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if pending.user_name.trim().is_empty() {
                format!("115 账号 ({})", pending.app.as_str())
            } else {
                pending.user_name.clone()
            }
        });

    Ok(BootstrapP115Input {
        display_name: account_name,
        p115_uid: Some(pending.p115_uid.to_string()),
        p115_ssoent: Some(pending.ssoent),
        secret_purpose: "p115_cookie".to_owned(),
        secret_plaintext: pending.cookie_plaintext,
    })
}

fn resolve_cookie_manual(
    cookie: &str,
    client_app: &str,
    display_name: Option<String>,
    request_id: &str,
) -> Result<BootstrapP115Input, ApiError> {
    let trimmed = cookie.trim();
    if trimmed.is_empty() || !trimmed.contains("UID=") || !trimmed.contains("CID=") {
        return Err(ApiError::bad_request(
            "INVALID_P115_COOKIE",
            "请填写完整的 115 Cookie（需包含 UID=... 和 CID=...）",
            request_id,
        ));
    }
    let app = parse_client_app(client_app, request_id)?;
    let parsed_creds = Credentials::Cookie(trimmed.to_owned());
    let p115_uid = parsed_creds.user_id().map(|id| id.to_string());
    let name = display_name
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| match p115_uid.as_deref() {
            Some(uid) => format!("115 账号 {uid}"),
            None => "115 Cookie 账号".to_owned(),
        });

    Ok(BootstrapP115Input {
        display_name: name,
        p115_uid,
        p115_ssoent: Some(app.ssoent().to_owned()),
        secret_purpose: "p115_cookie".to_owned(),
        secret_plaintext: trimmed.to_owned(),
    })
}

fn resolve_openapi_qr(
    state: &AppState,
    pending_credential_id: Uuid,
    display_name: Option<String>,
    request_id: &str,
) -> Result<BootstrapP115Input, ApiError> {
    let pending = state
        .pending_openapi_creds
        .remove(&pending_credential_id)
        .ok_or_else(|| {
            ApiError::bad_request(
                "EXPIRED_OPENAPI_CREDENTIAL",
                "115 OpenAPI 扫码凭据已过期，请重新扫码授权",
                request_id,
            )
        })?;

    let name = display_name
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| pending.user_name.clone());

    let payload = json!({
        "client_id": pending.client_id,
        "access_token": pending.access_token,
        "refresh_token": pending.refresh_token,
        "expires_in_sec": pending.expires_in_sec,
    })
    .to_string();

    Ok(BootstrapP115Input {
        display_name: name,
        p115_uid: pending.p115_uid.map(|id| id.to_string()),
        p115_ssoent: Some("OPENAPI".to_owned()),
        secret_purpose: "p115_openapi_token".to_owned(),
        secret_plaintext: payload,
    })
}

fn resolve_openapi_manual(
    access_token: &str,
    refresh_token: Option<&str>,
    client_id: Option<&str>,
    display_name: Option<String>,
    request_id: &str,
) -> Result<BootstrapP115Input, ApiError> {
    let access = access_token.trim();
    if access.is_empty() {
        return Err(ApiError::bad_request(
            "INVALID_OPENAPI_TOKEN",
            "请填写有效的 115 OpenAPI Access Token",
            request_id,
        ));
    }
    let name = display_name
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "115 OpenAPI 账号".to_owned());

    let payload = json!({
        "client_id": client_id.unwrap_or_default().trim(),
        "access_token": access,
        "refresh_token": refresh_token.unwrap_or_default().trim(),
    })
    .to_string();

    Ok(BootstrapP115Input {
        display_name: name,
        p115_uid: None,
        p115_ssoent: Some("OPENAPI".to_owned()),
        secret_purpose: "p115_openapi_token".to_owned(),
        secret_plaintext: payload,
    })
}

/// Resolves any of the 18 [`ClientApp`] variants by name or `ssoent`.
pub fn parse_client_app(raw: &str, request_id: &str) -> Result<ClientApp, ApiError> {
    ClientApp::all()
        .iter()
        .copied()
        .find(|app| app.as_str() == raw.trim() || app.ssoent().eq_ignore_ascii_case(raw.trim()))
        .ok_or_else(|| {
            ApiError::bad_request(
                "INVALID_CLIENT_APP",
                format!("不支持的 115 客户端类型: {raw}"),
                request_id,
            )
        })
}

const P115_CLIENT_OPTIONS: &[(ClientApp, &str, &str, &str, bool)] = &[
    (
        ClientApp::AppleTv,
        "推荐防顶号",
        "Apple TV 端",
        "电视端通道，与手机 App 和网页端互不顶号",
        true,
    ),
    (
        ClientApp::OsMac,
        "推荐防顶号",
        "macOS 桌面端",
        "桌面通道长期在线，与移动端登录态隔离",
        true,
    ),
    (
        ClientApp::Tv,
        "推荐防顶号",
        "智能电视端",
        "安卓电视盒子通用通道，稳定不易触发风控",
        true,
    ),
    (
        ClientApp::WechatMini,
        "推荐防顶号",
        "微信小程序端",
        "轻量小程序独立通道，扫码快捷方便",
        true,
    ),
    (
        ClientApp::AlipayMini,
        "小程序与轻量端",
        "支付宝小程序端",
        "独立支付宝生活号扫码通道",
        false,
    ),
    (
        ClientApp::Harmony,
        "移动端与平板",
        "HarmonyOS 鸿蒙端",
        "华为鸿蒙系统专属独立会话通道",
        false,
    ),
    (
        ClientApp::OsWindows,
        "桌面端",
        "Windows 桌面端",
        "Windows 官方桌面客户端会话通道",
        false,
    ),
    (
        ClientApp::OsLinux,
        "桌面端",
        "Linux 桌面端",
        "Linux 桌面端独立通道",
        false,
    ),
    (
        ClientApp::Web,
        "桌面端",
        "Web 网页端",
        "网页浏览器通道（可能会与你日常网页版互踢）",
        false,
    ),
    (
        ClientApp::Ios,
        "移动端与平板",
        "iOS 端",
        "苹果手机端主通道（可能会顶掉手机 115 App）",
        false,
    ),
    (
        ClientApp::Ios115,
        "移动端与平板",
        "115 生活 iOS 端",
        "115 生活新版苹果端通道",
        false,
    ),
    (
        ClientApp::Android,
        "移动端与平板",
        "Android 端",
        "安卓手机主通道（可能会顶掉安卓 115 App）",
        false,
    ),
    (
        ClientApp::Android115,
        "移动端与平板",
        "115 生活 Android 端",
        "115 生活新版安卓端通道",
        false,
    ),
    (
        ClientApp::Ipad,
        "移动端与平板",
        "iPad 端",
        "苹果平板客户端通道",
        false,
    ),
    (
        ClientApp::Ipad115,
        "移动端与平板",
        "115 生活 iPad 端",
        "115 生活平板专属通道",
        false,
    ),
    (
        ClientApp::QIos,
        "办公与极速端",
        "115 极速/办公 iOS 端",
        "115 办公版苹果端独立会话",
        false,
    ),
    (
        ClientApp::QAndroid,
        "办公与极速端",
        "115 极速/办公 Android 端",
        "115 办公版安卓端独立会话",
        false,
    ),
    (
        ClientApp::QIpad,
        "办公与极速端",
        "115 极速/办公 iPad 端",
        "115 办公版平板独立会话",
        false,
    ),
];

/// Returns all 18 official 115 client endpoints for multi-device session isolation.
#[must_use]
pub fn all_p115_client_options() -> Vec<P115ClientOption> {
    P115_CLIENT_OPTIONS
        .iter()
        .map(
            |&(app, group, label, description, recommended)| P115ClientOption {
                app: app.as_str(),
                ssoent: app.ssoent(),
                group,
                label,
                description,
                recommended,
            },
        )
        .collect()
}
