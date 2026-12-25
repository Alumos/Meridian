//! Plugin market: GitHub repositories publishing an `index.json`, and installing,
//! upgrading and uninstalling the packages they list.
//!
//! A repository is added as `owner/repo`, a GitHub URL or a direct index URL. A package
//! is a `.tar.gz` holding `plugin.toml`, `plugin.wasm`, the settings schema and
//! `assets/`; it is checked against the index's SHA-256, unpacked into
//! `<data_dir>/plugins/<id>/<version>/` and registered with `package://` artifacts.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use meridian_db::{
    NewPluginInstanceParams, PluginMarketRepo, PluginPackageRecord, PluginRepo,
    PluginRepositoryRecord, UpsertPluginPackageParams,
};
use meridian_plugin_host::{
    PluginRuntimeService, official_plugins, package_artifact_path, package_dir, sha256_hex,
};
use meridian_plugin_sdk::{PluginRuntime, SignatureStatus, parse_plugin_toml};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

const MAX_INDEX_BYTES: usize = 2 * 1024 * 1024;
const MAX_PACKAGE_BYTES: usize = 64 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 256 * 1024 * 1024;
const MAX_PACKAGE_FILES: usize = 2000;
const MAX_ICON_BYTES: usize = 32 * 1024;
/// Plugin API major version this Meridian implements (`meridian:plugin@1.x`).
const API_MAJOR: &str = "1";

/// One plugin listed in a repository's `index.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default = "default_api")]
    pub api_version: String,
    #[serde(default)]
    pub min_meridian_version: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub permissions: Value,
    pub package_url: String,
    pub sha256: String,
    #[serde(default)]
    pub size: Option<u64>,
}

fn default_api() -> String {
    "1.0".to_owned()
}

#[derive(Debug, Clone, Deserialize)]
struct RepoIndex {
    schema: u32,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    plugins: Vec<IndexEntry>,
}

/// A plugin offered by a repository, with what is installed locally.
#[derive(Debug, Clone, Serialize)]
pub struct MarketItem {
    pub repository_id: Uuid,
    pub repository_name: String,
    pub official_repository: bool,
    #[serde(flatten)]
    pub entry: IndexEntry,
    pub installed_version: Option<String>,
    pub installed_package_id: Option<Uuid>,
    pub update_available: bool,
    /// Why this Meridian cannot install it, if it cannot.
    pub incompatible: Option<String>,
}

/// Turns what the user typed into an index URL.
///
/// `owner/repo`, `https://github.com/owner/repo[/tree/<branch>]` → `raw.githubusercontent.com`;
/// any other `http(s)` URL is taken as the index itself.
pub fn index_url_from_input(input: &str) -> Result<String, String> {
    let raw = input.trim().trim_end_matches('/');
    let bad = || "请输入 GitHub 仓库（owner/repo 或仓库网址）或 index.json 的网址".to_owned();
    let valid = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    let github = |owner: &str, repo: &str, branch: &str| {
        let repo = repo.trim_end_matches(".git");
        if valid(owner) && valid(repo) && valid(branch) {
            Ok(format!(
                "https://raw.githubusercontent.com/{owner}/{repo}/{branch}/index.json"
            ))
        } else {
            Err(bad())
        }
    };
    if !raw.contains("://") {
        let mut parts = raw.split('/');
        return match (parts.next(), parts.next(), parts.next()) {
            (Some(owner), Some(repo), None) => github(owner, repo, "HEAD"),
            _ => Err(bad()),
        };
    }
    let url = reqwest::Url::parse(raw).map_err(|_| bad())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(bad());
    }
    if matches!(url.host_str(), Some("github.com" | "www.github.com")) {
        let segs: Vec<&str> = url
            .path_segments()
            .map(Iterator::collect)
            .unwrap_or_default();
        return match segs.as_slice() {
            [owner, repo] => github(owner, repo, "HEAD"),
            [owner, repo, "tree", branch, ..] => github(owner, repo, branch),
            _ => Err(bad()),
        };
    }
    Ok(url.to_string())
}

/// Downloads at most `limit` bytes of `url`.
async fn download(url: &str, limit: usize, timeout: Duration) -> Result<Vec<u8>, String> {
    let client = meridian_core::outbound::shared_client().map_err(|e| e.to_string())?;
    let mut resp = client
        .get(url)
        .timeout(timeout)
        .header(
            reqwest::header::USER_AGENT,
            concat!("Meridian/", env!("CARGO_PKG_VERSION")),
        )
        .send()
        .await
        .map_err(|e| format!("无法连接：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("服务器返回 {}", resp.status()));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("下载中断：{e}"))? {
        if body.len() + chunk.len() > limit {
            return Err(format!("文件超过 {} MiB", limit / 1024 / 1024));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn parse_index(bytes: &[u8]) -> Result<RepoIndex, String> {
    let index: RepoIndex =
        serde_json::from_slice(bytes).map_err(|e| format!("index.json 格式错误：{e}"))?;
    if index.schema != 1 {
        return Err(format!("不支持的索引版本 {}", index.schema));
    }
    Ok(index)
}

/// Fetches a repository's index and stores it (or the error) on the row.
pub async fn sync_repository(
    pool: &meridian_db::PgPool,
    repo: &PluginRepositoryRecord,
) -> Result<(), String> {
    let result = async {
        let bytes = download(&repo.index_url, MAX_INDEX_BYTES, Duration::from_secs(20)).await?;
        let index = parse_index(&bytes)?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        Ok::<_, String>((index.name.unwrap_or_else(|| repo.name.clone()), value))
    }
    .await;
    match result {
        Ok((name, value)) => PluginMarketRepo::save_sync(pool, repo.id, name.trim(), &value)
            .await
            .map_err(|e| e.to_string()),
        Err(err) => {
            let _ = PluginMarketRepo::save_sync_error(pool, repo.id, &err).await;
            Err(err)
        }
    }
}

/// `x.y.z` of a version, ignoring any pre-release (an alpha of 0.2.0 counts as 0.2.0).
fn release_of(v: &str) -> Option<semver::Version> {
    let mut parsed = semver::Version::parse(v.trim().trim_start_matches('v')).ok()?;
    parsed.pre = semver::Prerelease::EMPTY;
    parsed.build = semver::BuildMetadata::EMPTY;
    Some(parsed)
}

fn incompatibility(entry: &IndexEntry) -> Option<String> {
    if entry.api_version.split('.').next() != Some(API_MAJOR) {
        return Some(format!(
            "插件接口版本 {} 与当前 Meridian 不兼容",
            entry.api_version
        ));
    }
    let builtin = official_plugins()
        .iter()
        .any(|p| parse_plugin_toml(p.plugin_toml).is_ok_and(|m| m.plugin.id == entry.id));
    if builtin {
        return Some("与内置插件同名".to_owned());
    }
    let min = entry.min_meridian_version.as_deref()?;
    let (Some(min), Some(cur)) = (
        release_of(min),
        release_of(crate::update::current_version()),
    ) else {
        return None;
    };
    (cur < min).then(|| format!("需要 Meridian {min} 或更新版本"))
}

fn newer(candidate: &str, installed: &str) -> bool {
    match (
        semver::Version::parse(candidate),
        semver::Version::parse(installed),
    ) {
        (Ok(c), Ok(i)) => c > i,
        _ => candidate != installed,
    }
}

/// Every plugin of every enabled repository, with local install state.
pub async fn list_market(pool: &meridian_db::PgPool) -> Result<Vec<MarketItem>, String> {
    let repos = PluginMarketRepo::list_repositories(pool)
        .await
        .map_err(|e| e.to_string())?;
    let packages = PluginRepo::list_packages(pool)
        .await
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for repo in repos.iter().filter(|r| r.enabled) {
        let Some(index) = repo
            .index_json
            .as_ref()
            .and_then(|v| serde_json::from_value::<RepoIndex>(v.clone()).ok())
        else {
            continue;
        };
        for entry in index.plugins {
            let installed = packages.iter().find(|p| p.plugin_id == entry.id);
            out.push(MarketItem {
                repository_id: repo.id,
                repository_name: repo.name.clone(),
                official_repository: repo.is_official,
                installed_version: installed.map(|p| p.version.clone()),
                installed_package_id: installed.map(|p| p.id),
                update_available: installed.is_some_and(|p| newer(&entry.version, &p.version)),
                incompatible: incompatibility(&entry),
                entry,
            });
        }
    }
    Ok(out)
}

fn safe_join(root: &Path, rel: &Path) -> Option<PathBuf> {
    meridian_plugin_host::safe_join_relative(root, rel.to_str()?)
}

/// Unpacks a `.tar.gz` package into `dest` (regular files and directories only).
fn unpack(bytes: &[u8], dest: &Path) -> Result<(), String> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    let mut total: u64 = 0;
    let mut files = 0usize;
    for entry in archive.entries().map_err(|e| format!("插件包损坏：{e}"))? {
        let mut entry = entry.map_err(|e| format!("插件包损坏：{e}"))?;
        let kind = entry.header().entry_type();
        let rel = entry.path().map_err(|e| e.to_string())?.into_owned();
        let target = safe_join(dest, &rel)
            .ok_or_else(|| format!("插件包含有非法路径：{}", rel.display()))?;
        if kind.is_dir() {
            std::fs::create_dir_all(&target).map_err(|e| e.to_string())?;
            continue;
        }
        if !kind.is_file() {
            return Err(format!("插件包含有不支持的条目：{}", rel.display()));
        }
        files += 1;
        total += entry.size();
        if files > MAX_PACKAGE_FILES || total > MAX_UNPACKED_BYTES {
            return Err("插件包解压后过大".to_owned());
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut data = Vec::new();
        entry
            .by_ref()
            .take(MAX_UNPACKED_BYTES)
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        std::fs::write(&target, data).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Defaults of the settings form, as the initial instance config.
fn schema_defaults(schema: &Value) -> Value {
    let mut out = serde_json::Map::new();
    let fields = schema
        .get("sections")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| s.get("fields").and_then(Value::as_array))
        .flatten();
    for field in fields {
        if let (Some(key), Some(default)) = (
            field.get("key").and_then(Value::as_str),
            field.get("default"),
        ) && field.get("vault_secret").is_none()
        {
            out.insert(key.to_owned(), default.clone());
        }
    }
    Value::Object(out)
}

fn instance_slug(plugin_id: &str) -> String {
    let tail = plugin_id.rsplit('.').next().unwrap_or(plugin_id);
    let slug: String = tail
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    format!(
        "{}-{}",
        slug.trim_matches('-'),
        &Uuid::now_v7().simple().to_string()[24..]
    )
}

/// Downloads, verifies, unpacks and registers a plugin from a repository.
/// Upgrading moves the existing instances (settings, secrets, KV) to the new version.
pub async fn install(
    runtime: &PluginRuntimeService,
    repository_id: Uuid,
    plugin_id: &str,
) -> Result<String, String> {
    let pool = runtime.db_pool();
    let root = runtime
        .packages_dir()
        .ok_or("插件目录未配置")?
        .to_path_buf();
    let repo = PluginMarketRepo::get_repository(pool, repository_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("插件仓库不存在")?;
    let index = repo
        .index_json
        .as_ref()
        .and_then(|v| serde_json::from_value::<RepoIndex>(v.clone()).ok())
        .ok_or("插件仓库尚未同步")?;
    let entry = index
        .plugins
        .into_iter()
        .find(|p| p.id == plugin_id)
        .ok_or("仓库里没有这个插件")?;
    if let Some(reason) = incompatibility(&entry) {
        return Err(reason);
    }

    let url = reqwest::Url::parse(&repo.index_url)
        .and_then(|base| base.join(&entry.package_url))
        .map_err(|_| "插件下载地址无效".to_owned())?;
    let bytes = download(url.as_str(), MAX_PACKAGE_BYTES, Duration::from_mins(5)).await?;
    let digest = sha256_hex(&bytes);
    if !digest.eq_ignore_ascii_case(entry.sha256.trim()) {
        return Err("插件包校验失败（SHA-256 与仓库索引不一致）".to_owned());
    }

    let staging = root.join(format!(".staging-{}", Uuid::now_v7().simple()));
    let unpacked = {
        let staging = staging.clone();
        tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
            unpack(&bytes, &staging)
        })
        .await
        .map_err(|e| e.to_string())?
    };
    let result = async {
        unpacked?;
        register(runtime, &repo, &entry, &root, &staging).await
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&staging).await;
    result
}

async fn register(
    runtime: &PluginRuntimeService,
    repo: &PluginRepositoryRecord,
    entry: &IndexEntry,
    root: &Path,
    staging: &Path,
) -> Result<String, String> {
    let pool = runtime.db_pool();
    let toml_text = tokio::fs::read_to_string(staging.join("plugin.toml"))
        .await
        .map_err(|_| "插件包缺少 plugin.toml".to_owned())?;
    let manifest = parse_plugin_toml(&toml_text).map_err(|e| e.to_string())?;
    let meta = &manifest.plugin;
    if meta.id != entry.id || meta.version != entry.version {
        return Err("插件包与仓库索引的 ID 或版本不一致".to_owned());
    }
    if meta.runtime != PluginRuntime::Wasm || meta.entry != "plugin.wasm" {
        return Err("插件包必须是 plugin.wasm 组件".to_owned());
    }
    let wasm = tokio::fs::read(staging.join("plugin.wasm"))
        .await
        .map_err(|_| "插件包缺少 plugin.wasm".to_owned())?;
    let schema = match &manifest.ui.schema {
        Some(rel) => read_schema(staging, rel).await?,
        None => json!({ "schema_version": "1.0", "sections": [] }),
    };
    let icon = match &meta.icon {
        Some(rel) => Some(read_icon(staging, rel).await?),
        None => None,
    };

    let artifact = package_artifact_path(&meta.id, &meta.version);
    move_into_place(root, staging, &artifact).await?;

    let caps: Vec<String> = meta
        .capabilities
        .iter()
        .map(|c| c.as_str().to_owned())
        .collect();
    let manifest_json = json!({
        "plugin": manifest.plugin,
        "permissions": manifest.permissions,
        "drive": manifest.drive,
        "secret_labels": manifest.secret_labels,
        "icon": icon,
        "sdui": schema,
        "market": {
            "repository": repo.name,
            "author": entry.author,
            "license": entry.license,
            "homepage": entry.homepage,
        },
    });
    let previous: Vec<_> = PluginRepo::list_packages(pool)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|p| p.plugin_id == meta.id && p.version != meta.version)
        .collect();
    let pkg = PluginRepo::upsert_package(
        pool,
        UpsertPluginPackageParams {
            plugin_id: &meta.id,
            version: &meta.version,
            api_version: &meta.api_version,
            runtime: meta.runtime.as_str(),
            capabilities: &caps,
            manifest: &manifest_json,
            sha256_hex: &sha256_hex(&wasm),
            ed25519_sig_status: SignatureStatus::UnsignedDev.as_str(),
            approved_domains: &manifest.permissions.http_domains,
            artifact_path: &artifact,
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    runtime.invalidate_instances_cache();
    PluginMarketRepo::set_package_repository(pool, pkg.id, repo.id)
        .await
        .map_err(|e| e.to_string())?;

    replace_packages(runtime, root, &previous, pkg.id).await?;

    let has_instance = !PluginMarketRepo::package_instance_ids(pool, pkg.id)
        .await
        .map_err(|e| e.to_string())?
        .is_empty();
    if !has_instance {
        PluginRepo::create_instance(
            pool,
            NewPluginInstanceParams {
                package_id: pkg.id,
                instance_slug: &instance_slug(&meta.id),
                display_name: &meta.name,
                priority: 100,
                config_json: &schema_defaults(&schema),
                enabled: false,
            },
        )
        .await
        .map_err(|e| e.to_string())?;
        runtime.invalidate_instances_cache();
    }
    Ok(if previous.is_empty() {
        format!("已安装 {} {}", meta.name, meta.version)
    } else {
        format!("已更新到 {} {}", meta.name, meta.version)
    })
}

/// The settings form of an unpacked package.
async fn read_schema(staging: &Path, rel: &str) -> Result<Value, String> {
    let path = safe_join(staging, Path::new(rel)).ok_or("设置表单路径非法")?;
    let text = tokio::fs::read(&path)
        .await
        .map_err(|_| "插件包缺少设置表单".to_owned())?;
    serde_json::from_slice(&text).map_err(|e| format!("设置表单格式错误：{e}"))
}

/// The icon as a `data:` URI, kept in the manifest so the page needs no extra request for it.
/// Pages only use it in `<img>`, where an SVG cannot run scripts.
async fn read_icon(staging: &Path, rel: &str) -> Result<String, String> {
    let path = safe_join(staging, Path::new(rel)).ok_or("插件图标路径非法")?;
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| "插件包缺少声明的图标".to_owned())?;
    icon_data_uri(&path, &bytes)
}

fn icon_data_uri(path: &Path, bytes: &[u8]) -> Result<String, String> {
    let mime = match path.extension().and_then(|e| e.to_str()) {
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        _ => return Err("插件图标只支持 svg、png 或 webp".to_owned()),
    };
    if bytes.len() > MAX_ICON_BYTES {
        return Err(format!("插件图标超过 {} KB", MAX_ICON_BYTES / 1024));
    }
    Ok(format!("data:{mime};base64,{}", BASE64.encode(bytes)))
}

/// Moves an unpacked package from `staging` to its final directory.
async fn move_into_place(root: &Path, staging: &Path, artifact: &str) -> Result<(), String> {
    let final_dir = package_dir(root, artifact).ok_or("插件 ID 或版本含有非法字符")?;
    if tokio::fs::try_exists(&final_dir).await.unwrap_or(false) {
        tokio::fs::remove_dir_all(&final_dir)
            .await
            .map_err(|e| e.to_string())?;
    }
    if let Some(parent) = final_dir.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| e.to_string())?;
    }
    tokio::fs::rename(staging, &final_dir)
        .await
        .map_err(|e| format!("保存插件失败：{e}"))
}

/// Hands the instances of other versions to `package_id`, then removes those versions.
async fn replace_packages(
    runtime: &PluginRuntimeService,
    root: &Path,
    previous: &[PluginPackageRecord],
    package_id: Uuid,
) -> Result<(), String> {
    let pool = runtime.db_pool();
    for old in previous {
        PluginMarketRepo::move_instances(pool, old.id, package_id)
            .await
            .map_err(|e| e.to_string())?;
        runtime.invalidate_instances_cache();
        PluginMarketRepo::delete_package(pool, old.id)
            .await
            .map_err(|e| e.to_string())?;
        if let Some(dir) = package_dir(root, &old.artifact_path) {
            let _ = tokio::fs::remove_dir_all(dir).await;
        }
    }
    Ok(())
}

/// Removes a package installed from a repository, its instances, secrets and files.
pub async fn uninstall(runtime: &PluginRuntimeService, package_id: Uuid) -> Result<(), String> {
    let pool = runtime.db_pool();
    let pkg = PluginRepo::get_package(pool, package_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("插件不存在")?;
    if !pkg.artifact_path.starts_with("package://") {
        return Err("内置插件不能卸载".to_owned());
    }
    for id in PluginMarketRepo::package_instance_ids(pool, package_id)
        .await
        .map_err(|e| e.to_string())?
    {
        runtime
            .delete_instance(id)
            .await
            .map_err(|e| e.to_string())?;
    }
    PluginMarketRepo::delete_package(pool, package_id)
        .await
        .map_err(|e| e.to_string())?;
    runtime.invalidate_instances_cache();
    if let Some(dir) = runtime
        .packages_dir()
        .and_then(|root| package_dir(root, &pkg.artifact_path))
    {
        let _ = tokio::fs::remove_dir_all(&dir).await;
        // The plugin's own folder; stays when it still holds something.
        if let Some(parent) = dir.parent() {
            let _ = tokio::fs::remove_dir(parent).await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_are_small_images() {
        let uri = |name: &str, len: usize| icon_data_uri(Path::new(name), &vec![0; len]);
        assert_eq!(
            uri("assets/icon.png", 3).unwrap(),
            "data:image/png;base64,AAAA"
        );
        assert!(uri("assets/icon.html", 3).is_err());
        assert!(uri("assets/icon.svg", MAX_ICON_BYTES + 1).is_err());
    }

    #[test]
    fn github_inputs_become_index_urls() {
        let raw = "https://raw.githubusercontent.com/Alumos/meridian-plugins/HEAD/index.json";
        assert_eq!(
            index_url_from_input("Alumos/meridian-plugins").unwrap(),
            raw
        );
        assert_eq!(
            index_url_from_input("https://github.com/Alumos/meridian-plugins/").unwrap(),
            raw
        );
        assert_eq!(
            index_url_from_input("https://github.com/Alumos/meridian-plugins.git").unwrap(),
            raw
        );
        assert_eq!(
            index_url_from_input("https://github.com/a/b/tree/dev").unwrap(),
            "https://raw.githubusercontent.com/a/b/dev/index.json"
        );
        assert_eq!(
            index_url_from_input("http://127.0.0.1:8091/index.json").unwrap(),
            "http://127.0.0.1:8091/index.json"
        );
        assert!(index_url_from_input("not a repo").is_err());
        assert!(index_url_from_input("a/b/c").is_err());
        assert!(index_url_from_input("ftp://x/index.json").is_err());
    }

    #[test]
    fn unpack_rejects_escaping_paths() {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        let data = b"x";
        header.set_size(1);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        // `append_data` refuses `..`, so write the name directly.
        header.as_gnu_mut().unwrap().name[..9].copy_from_slice(b"../evil.t");
        header.set_cksum();
        builder.append(&header, &data[..]).unwrap();
        let tar_bytes = builder.into_inner().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &tar_bytes).unwrap();
        let bytes = gz.finish().unwrap();
        let dir = std::env::temp_dir().join(format!("mkt-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(unpack(&bytes, &dir).unwrap_err().contains("非法路径"));
        assert!(!dir.parent().unwrap().join("evil.t").exists());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn versions_and_defaults() {
        assert!(newer("0.2.0", "0.1.2"));
        assert!(!newer("0.1.2", "0.2.0"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert_eq!(release_of("0.1.0-alpha.4"), release_of("0.1.0"));
        let schema = json!({"sections": [{"fields": [
            {"key": "style", "default": "a"},
            {"key": "token", "default": "x", "vault_secret": "token"},
            {"key": "none"}
        ]}]});
        assert_eq!(schema_defaults(&schema), json!({"style": "a"}));
        assert!(instance_slug("org.meridian.media-cover").starts_with("media-cover-"));
    }
}
