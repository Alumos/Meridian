//! Doctor: a one-shot health check of the parts Meridian depends on, each with a short
//! verdict and where to fix it (`FR-06`).

use meridian_db::{DiagnosticsRepo, OutboxRepo, PluginRepo, StorageAndLibraryRepo};
use meridian_media::MediaError;
use serde::Serialize;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::state::AppState;

/// Free 115 space below this share of the total is a warning.
const LOW_SPACE_RATIO: f64 = 0.05;

/// Outcome of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    Warn,
    Error,
}

/// One line of the report.
#[derive(Debug, Clone, Serialize)]
pub struct DoctorCheck {
    pub id: String,
    pub title: String,
    pub status: CheckStatus,
    pub detail: String,
    /// What to do about a warning or error.
    pub hint: Option<String>,
    /// In-app route where it can be fixed.
    pub link: Option<&'static str>,
}

/// Full report.
#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    #[serde(with = "time::serde::rfc3339")]
    pub checked_at: OffsetDateTime,
    pub ok: usize,
    pub warn: usize,
    pub error: usize,
    pub checks: Vec<DoctorCheck>,
}

fn check(id: &str, title: &str, status: CheckStatus, detail: impl Into<String>) -> DoctorCheck {
    DoctorCheck {
        id: id.to_owned(),
        title: title.to_owned(),
        status,
        detail: detail.into(),
        hint: None,
        link: None,
    }
}

impl DoctorCheck {
    fn fix(mut self, hint: &str, link: &'static str) -> Self {
        self.hint = Some(hint.to_owned());
        self.link = Some(link);
        self
    }
}

/// Runs every check; never fails as a whole, a broken dependency is just an error line.
pub async fn run_doctor(state: &AppState) -> DoctorReport {
    let mut checks = vec![
        check_database(state).await,
        check_cache(state).await,
        check_timezone(),
    ];
    checks.extend(check_p115_accounts(state).await);
    checks.push(check_tmdb(state).await);
    checks.push(check_ffprobe(state).await);
    checks.push(check_plugins(state).await);
    checks.extend(check_directories(state).await);
    checks.extend(check_backlog(state).await);

    let count = |s: CheckStatus| checks.iter().filter(|c| c.status == s).count();
    DoctorReport {
        checked_at: OffsetDateTime::now_utc(),
        ok: count(CheckStatus::Ok),
        warn: count(CheckStatus::Warn),
        error: count(CheckStatus::Error),
        checks,
    }
}

async fn check_database(state: &AppState) -> DoctorCheck {
    match DiagnosticsRepo::ping(state.db.pool()).await {
        Ok(version) => check(
            "database",
            "数据库",
            CheckStatus::Ok,
            format!("PostgreSQL {version}"),
        ),
        Err(err) => check(
            "database",
            "数据库",
            CheckStatus::Error,
            format!("无法查询：{err}"),
        )
        .fix(
            "检查 postgres 容器是否在运行、DATABASE_URL 是否正确",
            "/settings",
        ),
    }
}

async fn check_cache(state: &AppState) -> DoctorCheck {
    let wanted_tiered = state.config.cache_mode == meridian_core::CacheMode::Tiered;
    if state.cache.is_connected().await {
        check("cache", "缓存", CheckStatus::Ok, "Valkey 已连接")
    } else if wanted_tiered {
        check(
            "cache",
            "缓存",
            CheckStatus::Warn,
            "Valkey 未连接，已降级为内存缓存",
        )
        .fix(
            "检查 valkey 容器是否在运行、VALKEY_URL 是否正确",
            "/settings",
        )
    } else {
        check("cache", "缓存", CheckStatus::Ok, "使用内存缓存")
    }
}

fn check_timezone() -> DoctorCheck {
    let tz = jiff::tz::TimeZone::system();
    let now = tz.to_datetime(jiff::Timestamp::now());
    let name = tz.iana_name().unwrap_or("UTC");
    let detail = format!(
        "{name}，当前 {:02}-{:02} {:02}:{:02}",
        now.month(),
        now.day(),
        now.hour(),
        now.minute()
    );
    let c = check("timezone", "时区", CheckStatus::Ok, detail);
    if name == "UTC" && std::env::var("TZ").is_err() {
        DoctorCheck {
            status: CheckStatus::Warn,
            ..c.fix(
                "没有设置 TZ，定时工作流会按 UTC 时间运行；在 compose 里设置 TZ",
                "/automation",
            )
        }
    } else {
        c
    }
}

async fn check_p115_accounts(state: &AppState) -> Vec<DoctorCheck> {
    let accounts = match StorageAndLibraryRepo::list_storage_accounts(state.db.pool()).await {
        Ok(list) => list,
        Err(err) => {
            return vec![check(
                "p115",
                "115 账号",
                CheckStatus::Error,
                format!("读取失败：{err}"),
            )];
        }
    };
    let p115: Vec<_> = accounts
        .into_iter()
        .filter(|a| a.driver_type == "p115" && a.enabled)
        .collect();
    if p115.is_empty() {
        return vec![
            check(
                "p115",
                "115 账号",
                CheckStatus::Warn,
                "还没有启用的 115 账号",
            )
            .fix("在「网盘号池管理」里扫码绑定账号", "/storage"),
        ];
    }
    let mut out = Vec::with_capacity(p115.len());
    for acct in p115 {
        out.push(check_one_account(state, acct.id, &acct.display_name).await);
    }
    out
}

async fn check_one_account(state: &AppState, id: Uuid, name: &str) -> DoctorCheck {
    let key = format!("p115:{id}");
    let title = format!("115 · {name}");
    let report = match state.storage_pool.probe_account(id).await {
        Ok(r) => r,
        Err(err) => {
            return check(&key, &title, CheckStatus::Error, format!("连接失败：{err}"))
                .fix("登录可能已失效，在「网盘号池管理」里重新扫码", "/storage");
        }
    };
    if !report.online {
        let reason = report.error.unwrap_or_else(|| "离线".to_owned());
        return check(&key, &title, CheckStatus::Error, reason)
            .fix("登录可能已失效，在「网盘号池管理」里重新扫码", "/storage");
    }
    if report.guard_state != "closed" && report.guard_state != "normal" {
        return check(
            &key,
            &title,
            CheckStatus::Warn,
            format!("风控状态：{}", report.guard_state),
        )
        .fix("暂时减少扫描和播放，等待风控自动恢复", "/storage");
    }
    if let (Some(total), Some(remain)) = (report.total_bytes, report.remain_bytes)
        && total > 0
    {
        #[allow(clippy::cast_precision_loss)]
        let ratio = remain as f64 / total as f64;
        if ratio < LOW_SPACE_RATIO {
            return check(
                &key,
                &title,
                CheckStatus::Warn,
                format!("剩余空间不足 {:.0}%", ratio * 100.0),
            )
            .fix("清理 115 回收站或用「版本与重复」清掉重复副本", "/organize");
        }
    }
    let detail = report.remain_bytes.map_or_else(
        || "在线".to_owned(),
        |remain| format!("在线，剩余 {}", human_bytes(remain)),
    );
    check(&key, &title, CheckStatus::Ok, detail)
}

#[allow(clippy::cast_precision_loss)]
fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

async fn check_tmdb(state: &AppState) -> DoctorCheck {
    let client = match state.media_pipeline.build_tmdb_client().await {
        Ok(c) => c,
        Err(MediaError::ScraperNotConfigured(_)) => {
            return check("tmdb", "TMDb", CheckStatus::Error, "还没有填写 TMDb 密钥").fix(
                "在「系统与凭据库」里填写 TMDb 密钥，否则无法识别影片",
                "/settings",
            );
        }
        Err(err) => return check("tmdb", "TMDb", CheckStatus::Error, err.to_string()),
    };
    match client.test_connection().await {
        Ok(_) => check("tmdb", "TMDb", CheckStatus::Ok, "连接正常"),
        Err(err) => check("tmdb", "TMDb", CheckStatus::Error, err.to_string()).fix(
            "检查 TMDb 密钥，或网络能否访问 api.themoviedb.org",
            "/settings",
        ),
    }
}

async fn check_plugins(state: &AppState) -> DoctorCheck {
    let pool = state.db.pool();
    let instances = match PluginRepo::list_instances(pool).await {
        Ok(list) => list,
        Err(err) => return check("plugins", "插件", CheckStatus::Error, err.to_string()),
    };
    let failing: Vec<String> = instances
        .iter()
        .filter(|i| i.enabled)
        .filter_map(|i| {
            let failed_at = i.last_error_at?;
            if i.last_ok_at.is_some_and(|ok| ok > failed_at) {
                return None;
            }
            Some(format!(
                "{}：{}",
                i.display_name,
                i.last_error.as_deref().unwrap_or("运行失败")
            ))
        })
        .collect();
    let audits = PluginRepo::count_recent_audits(pool, 24).await.unwrap_or(0);
    let enabled = instances.iter().filter(|i| i.enabled).count();
    if !failing.is_empty() {
        return check("plugins", "插件", CheckStatus::Warn, failing.join("；"))
            .fix("打开插件设置检查配置，或点「发送测试通知」重试", "/plugins");
    }
    if audits > 0 {
        return check(
            "plugins",
            "插件",
            CheckStatus::Warn,
            format!("24 小时内拦截了 {audits} 次越权访问"),
        )
        .fix("检查最近安装或修改过的插件", "/plugins");
    }
    check(
        "plugins",
        "插件",
        CheckStatus::Ok,
        format!("{enabled} 个已开启，运行正常"),
    )
}

async fn check_ffprobe(state: &AppState) -> DoctorCheck {
    if state.media_pipeline.probe_runner.is_available().await {
        check("ffprobe", "ffprobe", CheckStatus::Ok, "可用")
    } else {
        check(
            "ffprobe",
            "ffprobe",
            CheckStatus::Warn,
            "找不到 ffprobe，无法读取音视频流信息",
        )
        .fix(
            "官方镜像自带 ffprobe；自行部署时需要安装 ffmpeg",
            "/libraries",
        )
    }
}

async fn check_directories(state: &AppState) -> Vec<DoctorCheck> {
    let Ok(paths) = state.media_pipeline.load_storage_paths().await else {
        return vec![check(
            "dirs",
            "目录",
            CheckStatus::Error,
            "读取目录设置失败",
        )];
    };
    let mut out = vec![check_writable("dir_cache", "图片缓存目录", &paths.cache_images_dir).await];
    if paths.export_strm {
        out.push(check_writable("dir_strm", "STRM 目录", &paths.strm_root_dir).await);
    }
    out
}

async fn check_writable(id: &str, title: &str, dir: &str) -> DoctorCheck {
    let dir = dir.trim();
    if dir.is_empty() {
        return check(id, title, CheckStatus::Warn, "未设置")
            .fix("在「系统与凭据库」里设置目录", "/settings");
    }
    let probe = std::path::Path::new(dir).join(format!(".meridian-doctor-{}", Uuid::now_v7()));
    let result = async {
        tokio::fs::create_dir_all(dir).await?;
        tokio::fs::write(&probe, b"ok").await?;
        tokio::fs::remove_file(&probe).await
    }
    .await;
    match result {
        Ok(()) => check(id, title, CheckStatus::Ok, dir.to_owned()),
        Err(err) => check(
            id,
            title,
            CheckStatus::Error,
            format!("{dir} 无法写入：{err}"),
        )
        .fix("检查目录挂载和 PUID/PGID 权限", "/settings"),
    }
}

async fn check_backlog(state: &AppState) -> Vec<DoctorCheck> {
    let pool = state.db.pool();
    let (Ok(queue), Ok(counts)) = (
        OutboxRepo::stats(pool).await,
        DiagnosticsRepo::counts(pool).await,
    ) else {
        return vec![check("backlog", "任务队列", CheckStatus::Error, "读取失败")];
    };
    let mut out = Vec::new();
    let broken = queue.dead_letter + queue.needs_manual_fix;
    out.push(if broken > 0 {
        check(
            "queue",
            "任务队列",
            CheckStatus::Warn,
            format!("{broken} 个任务失败需要处理"),
        )
        .fix("在「任务记录」里查看原因并重试", "/tasks?status=failed")
    } else if counts.stale_jobs > 0 {
        check(
            "queue",
            "任务队列",
            CheckStatus::Warn,
            format!("{} 个任务排队超过 30 分钟", counts.stale_jobs),
        )
        .fix("可能有长任务卡住了，在「任务记录」里查看", "/tasks")
    } else {
        check(
            "queue",
            "任务队列",
            CheckStatus::Ok,
            format!("排队 {}，执行中 {}", queue.pending, queue.running),
        )
    });
    out.push(if counts.manual_logs > 0 {
        check(
            "organize",
            "整理",
            CheckStatus::Warn,
            format!("{} 个文件等待人工匹配", counts.manual_logs),
        )
        .fix(
            "在「入库与整理」里筛选「待人工匹配」并重新识别",
            "/organize",
        )
    } else {
        check("organize", "整理", CheckStatus::Ok, "没有待人工匹配的文件")
    });
    out.push(if counts.invalid_shares > 0 {
        check(
            "shares",
            "分享直连",
            CheckStatus::Warn,
            format!(
                "{} 个分享已失效（{} 个文件）",
                counts.invalid_share_links, counts.invalid_shares
            ),
        )
        .fix(
            "分享已过期或被取消，可在「分享直连」里复检或清理",
            "/plugins?open=org.meridian.share-direct",
        )
    } else {
        check("shares", "分享直连", CheckStatus::Ok, "没有失效的分享")
    });
    out.push(if counts.failed_runs_24h > 0 {
        check(
            "workflows",
            "工作流",
            CheckStatus::Warn,
            format!("最近 24 小时有 {} 次运行失败", counts.failed_runs_24h),
        )
        .fix("在「自动化」里打开工作流查看运行记录", "/automation")
    } else {
        check(
            "workflows",
            "工作流",
            CheckStatus::Ok,
            "最近 24 小时运行正常",
        )
    });
    out
}
