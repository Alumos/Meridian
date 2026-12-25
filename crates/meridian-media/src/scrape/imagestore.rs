//! Content-addressed SHA-256 deduplicated image store (`DOC-08` §2.3 & `I-07`).
//!
//! Stores original image blobs under `<cache_images_dir>/blobs/<xx>/<sha256>.<ext>`
//! and prewarms common WebP thumbnails (`w360`, `w720`, `w160`) at ingest time,
//! skipping re-encoding whenever `original_width <= target_width` (`scale >= 1`).

use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use image::ImageFormat;
use image::imageops::FilterType;
use meridian_db::{ImageAssetRecord, MediaRepo, PgPool};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, Semaphore, watch};

use crate::error::MediaError;
use crate::scrape::thumbhash;

/// Standard thumbnail widths prewarmed during ingest.
pub const POSTER_THUMB_WIDTH: u32 = 360;
pub const BACKDROP_THUMB_WIDTH: u32 = 720;
pub const ACTOR_THUMB_WIDTH: u32 = 160;

/// Requested image size variant for prewarming or HTTP serving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageVariant {
    Poster,
    Backdrop,
    Still,
    Actor,
    Logo,
}

impl ImageVariant {
    /// Returns the prewarmed thumbnail width(s) for this variant.
    #[must_use]
    pub const fn target_widths(self) -> &'static [u32] {
        match self {
            Self::Poster | Self::Still => &[POSTER_THUMB_WIDTH],
            Self::Backdrop => &[BACKDROP_THUMB_WIDTH],
            Self::Actor => &[ACTOR_THUMB_WIDTH],
            // ClearLogos are fetched pre-bounded (`w500`) transparent PNGs and served as-is.
            Self::Logo => &[],
        }
    }
}

/// Summary of prewarmed image assets stored into `cache_images_dir`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrewarmReport {
    pub downloaded: usize,
    pub deduplicated: usize,
    pub thumbnails_generated: usize,
    pub failed: usize,
}

type ImageFlights = Mutex<HashMap<(PathBuf, String), Arc<Notify>>>;
type ImagePaths = moka::sync::Cache<(PathBuf, String, Option<u32>), (PathBuf, String)>;

struct ImageFlight<'a> {
    flights: &'a ImageFlights,
    key: (PathBuf, String),
}

impl Drop for ImageFlight<'_> {
    fn drop(&mut self) {
        if let Some(notify) = self
            .flights
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.key)
        {
            notify.notify_waiters();
        }
    }
}

/// SHA-256 deduplicated image store bound to `StoragePathsConfig::cache_images_dir` (HDD).
#[derive(Clone)]
pub struct ImageStore {
    resize_semaphore: Arc<Semaphore>,
    inflight_keys: Arc<ImageFlights>,
    path_cache: ImagePaths,
}

impl Default for ImageStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageStore {
    /// Creates an image store bounding CPU resize concurrency to at most two decoded images.
    #[must_use]
    pub fn new() -> Self {
        let cpus = std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get);
        let max_resize = (cpus / 2).clamp(1, 2);

        Self {
            resize_semaphore: Arc::new(Semaphore::new(max_resize)),
            inflight_keys: Arc::default(),
            path_cache: moka::sync::Cache::builder()
                .support_invalidation_closures()
                .max_capacity(4096)
                .time_to_live(Duration::from_mins(10))
                .build(),
        }
    }

    /// Downloads (if not yet cached) and prewarms thumbnails for `source_url`, returning the stored `sha256_hex`.
    pub async fn ingest_url(
        &self,
        pool: &PgPool,
        cache_root: &Path,
        source_url: &str,
        variant: ImageVariant,
    ) -> Result<ImageAssetRecord, MediaError> {
        let key = (cache_root.to_path_buf(), source_url.to_owned());
        loop {
            let notify = {
                let mut flights = self
                    .inflight_keys
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Some(notify) = flights.get(&key) {
                    // Created before releasing the lock: notify_waiters also wakes a not-yet-polled future.
                    Some(Arc::clone(notify).notified_owned())
                } else {
                    flights.insert(key.clone(), Arc::new(Notify::new()));
                    None
                }
            };
            if let Some(notify) = notify {
                notify.await;
            } else {
                break;
            }
        }
        let _flight = ImageFlight {
            flights: &self.inflight_keys,
            key,
        };
        if let Some(mut existing) = MediaRepo::get_image_asset_by_source(pool, source_url).await? {
            let ext = ext_for_mime(&existing.mime_type);
            let blob_path = blob_file_path(cache_root, &existing.sha256_hex, ext);
            if blob_path.exists() {
                let mut missing = Vec::new();
                for &w in variant.target_widths() {
                    if let Ok(w_i32) = i32::try_from(w)
                        && !existing.prewarmed_widths.contains(&w_i32)
                    {
                        missing.push(w);
                    }
                }
                let needs_thumbhash = existing.thumbhash.is_none();
                if !missing.is_empty()
                    && let Ok(bytes) = tokio::fs::read(&blob_path).await
                {
                    let (generated, thumbhash) = self
                        .ensure_thumbnails_with_thumbhash(
                            cache_root,
                            &existing.sha256_hex,
                            &existing.mime_type,
                            Bytes::from(bytes),
                            &missing,
                            needs_thumbhash,
                        )
                        .await?;
                    if !generated.is_empty() {
                        existing = MediaRepo::upsert_image_asset(
                            pool,
                            source_url,
                            &existing.sha256_hex,
                            &existing.mime_type,
                            existing.orig_width,
                            existing.orig_height,
                            &generated,
                        )
                        .await?;
                    }
                    if let Some(th) = thumbhash {
                        let _ =
                            MediaRepo::set_image_thumbhash(pool, &existing.sha256_hex, &th).await;
                        existing.thumbhash = Some(th);
                    }
                } else if needs_thumbhash
                    && let Some(th) = self
                        .compute_thumbhash_for_cached(
                            cache_root,
                            &existing.sha256_hex,
                            &existing.mime_type,
                        )
                        .await
                {
                    let _ = MediaRepo::set_image_thumbhash(pool, &existing.sha256_hex, &th).await;
                    existing.thumbhash = Some(th);
                }
                return Ok(existing);
            }
        }

        self.fetch_store_and_prewarm(pool, cache_root, source_url, variant.target_widths())
            .await
    }

    async fn fetch_store_and_prewarm(
        &self,
        pool: &PgPool,
        cache_root: &Path,
        source_url: &str,
        target_widths: &[u32],
    ) -> Result<ImageAssetRecord, MediaError> {
        let resp = meridian_core::outbound::shared_client()
            .map_err(|err| MediaError::ImageStore(format!("下载图片失败: {err}")))?
            .get(source_url)
            .timeout(std::time::Duration::from_secs(25))
            .header(reqwest::header::USER_AGENT, "Meridian/0.1")
            .send()
            .await
            .map_err(|err| MediaError::ImageStore(format!("下载图片失败: {err}")))?;
        if !resp.status().is_success() {
            return Err(MediaError::ImageStore(format!(
                "上游图片接口返回状态码 {}",
                resp.status()
            )));
        }

        let header_mime = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let bytes = resp
            .bytes()
            .await
            .map_err(|err| MediaError::ImageStore(format!("读取图片流失败: {err}")))?;

        let (sha256_hex, mime_type, orig_w, orig_h, generated, thumbhash) = self
            .store_owned_bytes_with_prewarm(
                cache_root,
                bytes,
                header_mime.as_deref(),
                target_widths,
                true,
            )
            .await?;

        let mut record = MediaRepo::upsert_image_asset(
            pool,
            source_url,
            &sha256_hex,
            &mime_type,
            orig_w,
            orig_h,
            &generated,
        )
        .await?;
        if let Some(th) = thumbhash {
            let _ = MediaRepo::set_image_thumbhash(pool, &sha256_hex, &th).await;
            record.thumbhash = Some(th);
        }
        Ok(record)
    }

    /// Persists raw image bytes deduplicated by SHA-256 and creates prewarmed thumbnails
    /// without re-encoding whenever `orig_width <= target_width` (`scale >= 1`).
    pub async fn store_bytes_with_prewarm(
        &self,
        cache_root: &Path,
        bytes: &[u8],
        hint_mime: Option<&str>,
        target_widths: &[u32],
    ) -> Result<(String, String, Option<i32>, Option<i32>, Vec<i32>), MediaError> {
        let (sha, mime, orig_w, orig_h, widths, _) = self
            .store_owned_bytes_with_prewarm(
                cache_root,
                Bytes::copy_from_slice(bytes),
                hint_mime,
                target_widths,
                false,
            )
            .await?;
        Ok((sha, mime, orig_w, orig_h, widths))
    }

    #[allow(clippy::type_complexity)]
    async fn store_owned_bytes_with_prewarm(
        &self,
        cache_root: &Path,
        bytes: Bytes,
        hint_mime: Option<&str>,
        target_widths: &[u32],
        compute_thumbhash: bool,
    ) -> Result<
        (
            String,
            String,
            Option<i32>,
            Option<i32>,
            Vec<i32>,
            Option<String>,
        ),
        MediaError,
    > {
        let sha256_hex = sha256_hex_of(&bytes);
        let format = image::guess_format(&bytes).ok();
        let mime_type = detect_mime(format, hint_mime);
        let ext = ext_for_mime(&mime_type);
        let blob_path = blob_file_path(cache_root, &sha256_hex, ext);

        if let Some(parent) = blob_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        if !blob_path.exists() {
            let tmp = blob_path.with_extension(format!("tmp.{}", uuid::Uuid::now_v7()));
            tokio::fs::write(&tmp, &bytes).await?;
            tokio::fs::rename(&tmp, &blob_path).await?;
            self.invalidate_paths(sha256_hex.as_str());
        }

        let dims = image::ImageReader::new(Cursor::new(&bytes))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.into_dimensions().ok());
        let orig_w = dims.and_then(|(w, _)| i32::try_from(w).ok());
        let orig_h = dims.and_then(|(_, h)| i32::try_from(h).ok());

        let (generated, thumbhash) = self
            .ensure_thumbnails_with_thumbhash(
                cache_root,
                &sha256_hex,
                &mime_type,
                bytes,
                target_widths,
                compute_thumbhash,
            )
            .await?;

        Ok((sha256_hex, mime_type, orig_w, orig_h, generated, thumbhash))
    }

    async fn ensure_thumbnails_with_thumbhash(
        &self,
        cache_root: &Path,
        sha256_hex: &str,
        mime_type: &str,
        bytes: Bytes,
        widths: &[u32],
        compute_thumbhash: bool,
    ) -> Result<(Vec<i32>, Option<String>), MediaError> {
        if widths.is_empty() && !compute_thumbhash {
            return Ok((Vec::new(), None));
        }
        let permit = Arc::clone(&self.resize_semaphore)
            .acquire_owned()
            .await
            .map_err(|_| MediaError::ImageStore("缩放信号量已关闭".to_owned()))?;

        let cache_root_owned = cache_root.to_path_buf();
        let sha_owned = sha256_hex.to_owned();
        let mime_owned = mime_type.to_owned();
        let widths_owned = widths.to_vec();

        let paths = self.path_cache.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let result = generate_thumbnails_and_thumbhash_sync(
                &cache_root_owned,
                &sha_owned,
                &mime_owned,
                &bytes,
                &widths_owned,
                compute_thumbhash,
            );
            if !widths_owned.is_empty() {
                let _ = paths.invalidate_entries_if(move |(_, sha, _), _| *sha == sha_owned);
            }
            result
        })
        .await
        .map_err(|err| MediaError::ImageStore(format!("缩放任务线程异常: {err}")))?
    }

    async fn compute_thumbhash_for_cached(
        &self,
        cache_root: &Path,
        sha256_hex: &str,
        mime_type: &str,
    ) -> Option<String> {
        if !is_valid_sha256_hex(sha256_hex) {
            return None;
        }
        let path =
            Self::resolve_smallest_cached_file_async(cache_root, sha256_hex, mime_type).await?;
        let permit = Arc::clone(&self.resize_semaphore)
            .acquire_owned()
            .await
            .ok()?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let bytes = fs::read(&path).ok()?;
            let img = image::load_from_memory(&bytes).ok()?;
            thumbhash::encode_dynamic_image(&img)
        })
        .await
        .ok()
        .flatten()
    }

    async fn resolve_smallest_cached_file_async(
        cache_root: &Path,
        sha256_hex: &str,
        mime_type: &str,
    ) -> Option<PathBuf> {
        for width in [ACTOR_THUMB_WIDTH, POSTER_THUMB_WIDTH, BACKDROP_THUMB_WIDTH] {
            for ext in THUMB_EXTS {
                let candidate = thumb_file_path(cache_root, sha256_hex, width, ext);
                if tokio::fs::try_exists(&candidate).await.unwrap_or(false) {
                    return Some(candidate);
                }
            }
        }
        let blob = blob_file_path(cache_root, sha256_hex, ext_for_mime(mime_type));
        if tokio::fs::try_exists(&blob).await.unwrap_or(false) {
            return Some(blob);
        }
        None
    }

    /// Low-priority background backfill computing `ThumbHash` placeholders for existing
    /// cached images that predate migration `00026`.
    pub async fn backfill_missing_thumbhashes(
        &self,
        pool: &PgPool,
        cache_root: &Path,
        mut shutdown: watch::Receiver<bool>,
    ) {
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(5)) => {}
            _ = shutdown.changed() => return,
        }
        if *shutdown.borrow() {
            return;
        }

        let mut skipped: Vec<String> = Vec::new();
        let mut updated = 0_usize;

        while !*shutdown.borrow() {
            let batch =
                match MediaRepo::list_image_assets_missing_thumbhash(pool, &skipped, 32).await {
                    Ok(rows) => rows,
                    Err(err) => {
                        tracing::warn!(error = %err, "thumbhash backfill query failed");
                        return;
                    }
                };
            if batch.is_empty() {
                if updated > 0 {
                    tracing::info!(
                        updated,
                        skipped = skipped.len(),
                        "thumbhash backfill completed"
                    );
                }
                return;
            }

            for (sha256_hex, mime_type) in batch {
                if *shutdown.borrow() {
                    return;
                }
                if let Some(th) = self
                    .compute_thumbhash_for_cached(cache_root, &sha256_hex, &mime_type)
                    .await
                {
                    match MediaRepo::set_image_thumbhash(pool, &sha256_hex, &th).await {
                        Ok(_) => updated += 1,
                        Err(err) => {
                            tracing::warn!(
                                sha256 = %sha256_hex,
                                error = %err,
                                "failed to store backfilled thumbhash"
                            );
                            skipped.push(sha256_hex);
                        }
                    }
                } else {
                    skipped.push(sha256_hex);
                }
            }

            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
                _ = shutdown.changed() => return,
            }
        }
    }

    /// Removes only the blob and thumbnails with this exact cache digest.
    pub fn remove_cached_asset(
        &self,
        cache_root: &Path,
        sha256_hex: &str,
    ) -> Result<usize, MediaError> {
        if !is_valid_sha256_hex(sha256_hex) {
            return Ok(0);
        }
        let cache_root = match fs::canonicalize(cache_root) {
            Ok(path) => path,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(err.into()),
        };
        let mut removed = 0;
        for kind in ["blobs", "thumbs"] {
            let path = cache_root.join(kind).join(&sha256_hex[..2]);
            match fs::canonicalize(&path) {
                Ok(actual) if actual == path => {}
                Ok(_) => {
                    return Err(MediaError::SafetyBlocked(
                        "图片缓存目录含符号链接".to_owned(),
                    ));
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            }
            for entry in fs::read_dir(&path)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                let Some(suffix) = name.strip_prefix(sha256_hex) else {
                    continue;
                };
                let matches = if kind == "blobs" {
                    matches!(suffix, ".jpg" | ".png" | ".webp" | ".gif")
                } else {
                    suffix.starts_with("_w")
                };
                if matches && entry.file_type()?.is_file() {
                    match fs::remove_file(entry.path()) {
                        Ok(()) => removed += 1,
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                        Err(err) => return Err(err.into()),
                    }
                }
            }
            let _ = fs::remove_dir(path);
        }
        self.invalidate_paths(sha256_hex);
        Ok(removed)
    }

    pub(crate) fn has_prewarmed_variant(
        root: &Path,
        asset: &ImageAssetRecord,
        variant: ImageVariant,
    ) -> bool {
        let sha = &asset.sha256_hex;
        if !is_valid_sha256_hex(sha)
            || !blob_file_path(root, sha, ext_for_mime(&asset.mime_type)).is_file()
        {
            return false;
        }
        variant.target_widths().iter().all(|&width| {
            THUMB_EXTS
                .iter()
                .any(|ext| thumb_file_path(root, sha, width, ext).is_file())
                || asset
                    .orig_width
                    .and_then(|w| u32::try_from(w).ok())
                    .is_some_and(|orig| orig <= width)
        })
    }

    fn invalidate_paths(&self, sha: &str) {
        let sha = sha.to_owned();
        let _ = self
            .path_cache
            .invalidate_entries_if(move |(_, key, _), _| *key == sha);
    }

    /// Resolves the current on-disk variant without blocking an async worker.
    pub async fn resolve_cached_file_async(
        &self,
        cache_root: &Path,
        sha256_hex: &str,
        mime_type: &str,
        requested_width: Option<u32>,
    ) -> Result<(PathBuf, String), MediaError> {
        if !is_valid_sha256_hex(sha256_hex) {
            return Err(MediaError::ImageStore("无效的图片哈希标识".to_owned()));
        }
        let key = (
            cache_root.to_path_buf(),
            sha256_hex.to_owned(),
            requested_width,
        );
        if let Some(found) = self.path_cache.get(&key) {
            if tokio::fs::try_exists(&found.0).await? {
                return Ok(found);
            }
            self.path_cache.invalidate(&key);
        }
        if let Some(width) = requested_width {
            for ext in THUMB_EXTS {
                let thumb = thumb_file_path(cache_root, sha256_hex, width, ext);
                if tokio::fs::try_exists(&thumb).await? {
                    let found = (thumb, mime_for_ext(ext).to_owned());
                    self.path_cache.insert(key, found.clone());
                    return Ok(found);
                }
            }
        }
        let blob = blob_file_path(cache_root, sha256_hex, ext_for_mime(mime_type));
        if tokio::fs::try_exists(&blob).await? {
            let found = (blob, mime_type.to_owned());
            // Don't pin an original when this width has no thumbnail yet.
            if requested_width.is_none() {
                self.path_cache.insert(key, found.clone());
            }
            return Ok(found);
        }
        Err(MediaError::ImageStore("缓存图片文件不存在".to_owned()))
    }

    /// Resolves the best local cached file path and MIME type for serving `/api/v1/images/{sha256}`.
    pub fn resolve_cached_file(
        &self,
        cache_root: &Path,
        sha256_hex: &str,
        mime_type: &str,
        requested_width: Option<u32>,
    ) -> Result<(PathBuf, String), MediaError> {
        if !is_valid_sha256_hex(sha256_hex) {
            return Err(MediaError::ImageStore("无效的图片哈希标识".to_owned()));
        }
        if let Some(w) = requested_width {
            for ext in THUMB_EXTS {
                let direct_thumb = thumb_file_path(cache_root, sha256_hex, w, ext);
                if direct_thumb.exists() {
                    return Ok((direct_thumb, mime_for_ext(ext).to_owned()));
                }
            }
        }

        let ext = ext_for_mime(mime_type);
        let blob = blob_file_path(cache_root, sha256_hex, ext);
        if blob.exists() {
            return Ok((blob, mime_type.to_owned()));
        }

        Err(MediaError::ImageStore("缓存图片文件不存在".to_owned()))
    }
}

#[cfg(test)]
fn generate_thumbnails_sync(
    cache_root: &Path,
    sha256_hex: &str,
    mime_type: &str,
    bytes: &[u8],
    widths: &[u32],
) -> Result<Vec<i32>, MediaError> {
    generate_thumbnails_and_thumbhash_sync(cache_root, sha256_hex, mime_type, bytes, widths, false)
        .map(|(produced, _)| produced)
}

fn generate_thumbnails_and_thumbhash_sync(
    cache_root: &Path,
    sha256_hex: &str,
    mime_type: &str,
    bytes: &[u8],
    widths: &[u32],
    compute_thumbhash: bool,
) -> Result<(Vec<i32>, Option<String>), MediaError> {
    let ext = ext_for_mime(mime_type);
    let blob_path = blob_file_path(cache_root, sha256_hex, ext);

    let (orig_w, orig_h) = if widths.is_empty() {
        (0, 0)
    } else {
        image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()?
            .into_dimensions()
            .map_err(|err| MediaError::ImageStore(format!("读取图片尺寸失败: {err}")))?
    };
    let mut decoded = None;

    let mut produced = Vec::new();
    for &target_w in widths {
        if target_w == 0 {
            continue;
        }
        // `scale >= 1` zero-reencode invariant (`DOC-08` §2.3): reuse original file untouched
        // when upstream width is already `<= target_w`.
        if orig_w <= target_w {
            let thumb_same = thumb_file_path(cache_root, sha256_hex, target_w, ext);
            if let Some(parent) = thumb_same.parent() {
                fs::create_dir_all(parent)?;
            }
            if !thumb_same.exists() && fs::hard_link(&blob_path, &thumb_same).is_err() {
                fs::copy(&blob_path, &thumb_same)?;
            }
            if let Ok(w_i32) = i32::try_from(target_w) {
                produced.push(w_i32);
            }
            continue;
        }

        let thumb_webp = thumb_file_path(cache_root, sha256_hex, target_w, "webp");
        let thumb_jpg = thumb_file_path(cache_root, sha256_hex, target_w, "jpg");
        if thumb_webp.exists() || thumb_jpg.exists() {
            if let Ok(w_i32) = i32::try_from(target_w) {
                produced.push(w_i32);
            }
            continue;
        }
        if let Some(parent) = thumb_webp.parent() {
            fs::create_dir_all(parent)?;
        }

        #[allow(clippy::cast_possible_truncation)]
        let target_h =
            ((u64::from(orig_h) * u64::from(target_w)) / u64::from(orig_w.max(1))).max(1) as u32;
        let source = match &mut decoded {
            Some(image) => image,
            slot @ None => slot.insert(
                image::load_from_memory(bytes)
                    .map_err(|err| MediaError::ImageStore(format!("解码图片失败: {err}")))?,
            ),
        };
        let resized = source.resize(target_w, target_h, FilterType::Triangle);

        let mut buf = Cursor::new(Vec::new());
        let target = if ext == "jpg" && !resized.color().has_alpha() {
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 82)
                .encode_image(&resized)
                .map_err(|err| MediaError::ImageStore(format!("编码 JPEG 缩略图失败: {err}")))?;
            thumb_jpg
        } else {
            resized
                .write_to(&mut buf, ImageFormat::WebP)
                .map_err(|err| MediaError::ImageStore(format!("编码 WebP 缩略图失败: {err}")))?;
            thumb_webp
        };
        let tmp = target.with_extension(format!("tmp.{}", uuid::Uuid::now_v7()));
        fs::write(&tmp, buf.into_inner())?;
        fs::rename(&tmp, &target)?;
        if let Ok(w_i32) = i32::try_from(target_w) {
            produced.push(w_i32);
        }
    }

    let encoded_thumbhash = if compute_thumbhash {
        match decoded.as_ref() {
            Some(img) => thumbhash::encode_dynamic_image(img),
            None => image::load_from_memory(bytes)
                .ok()
                .and_then(|img| thumbhash::encode_dynamic_image(&img)),
        }
    } else {
        None
    };

    Ok((produced, encoded_thumbhash))
}

/// Validates that `sha256_hex` is strictly 64 lowercase hexadecimal chars (preventing traversal).
#[must_use]
pub fn is_valid_sha256_hex(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn sha256_hex_of(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn blob_file_path(cache_root: &Path, sha256_hex: &str, ext: &str) -> PathBuf {
    let prefix = &sha256_hex[..2];
    cache_root
        .join("blobs")
        .join(prefix)
        .join(format!("{sha256_hex}.{ext}"))
}

fn thumb_file_path(cache_root: &Path, sha256_hex: &str, width: u32, ext: &str) -> PathBuf {
    let prefix = &sha256_hex[..2];
    cache_root
        .join("thumbs")
        .join(prefix)
        .join(format!("{sha256_hex}_w{width}.{ext}"))
}

fn detect_mime(fmt: Option<ImageFormat>, hint: Option<&str>) -> String {
    match fmt {
        Some(ImageFormat::Jpeg) => "image/jpeg".to_owned(),
        Some(ImageFormat::Png) => "image/png".to_owned(),
        Some(ImageFormat::WebP) => "image/webp".to_owned(),
        Some(ImageFormat::Gif) => "image/gif".to_owned(),
        _ => hint
            .and_then(|s| s.split(';').next())
            .map(str::trim)
            .filter(|s| s.starts_with("image/"))
            .unwrap_or("image/jpeg")
            .to_owned(),
    }
}

pub(crate) fn ext_for_mime(mime: &str) -> &'static str {
    if mime.contains("png") {
        "png"
    } else if mime.contains("webp") {
        "webp"
    } else if mime.contains("gif") {
        "gif"
    } else {
        "jpg"
    }
}

const THUMB_EXTS: [&str; 3] = ["webp", "jpg", "png"];

fn mime_for_ext(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => "image/jpeg",
    }
}

#[cfg(test)]
mod tests {
    use image::{Rgba, RgbaImage};

    use super::*;

    #[test]
    fn removes_only_the_selected_cache_digest() {
        let root =
            std::env::temp_dir().join(format!("meridian-img-delete-{}", uuid::Uuid::now_v7()));
        let sha = "a".repeat(64);
        let other = format!("aa{}", "b".repeat(62));
        let target = [
            blob_file_path(&root, &sha, "png"),
            thumb_file_path(&root, &sha, 360, "webp"),
        ];
        let retained = blob_file_path(&root, &other, "png");
        for path in target.iter().chain(std::iter::once(&retained)) {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"data").unwrap();
        }
        assert_eq!(
            ImageStore::new().remove_cached_asset(&root, &sha).unwrap(),
            2
        );
        assert!(target.iter().all(|p| !p.exists()) && retained.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn no_resize_paths_do_not_decode_pixels() {
        let root =
            std::env::temp_dir().join(format!("meridian-img-header-{}", uuid::Uuid::now_v7()));
        let mut buffer = Cursor::new(Vec::new());
        RgbaImage::from_pixel(800, 1200, Rgba([32, 64, 128, 255]))
            .write_to(&mut buffer, ImageFormat::Png)
            .unwrap();
        let data = buffer.into_inner();
        let truncated = (33..data.len())
            .map(|n| &data[..n])
            .find(|bytes| {
                image::ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png)
                    .into_dimensions()
                    .is_ok()
                    && image::load_from_memory(bytes).is_err()
            })
            .expect("PNG with readable dimensions and truncated pixel data");
        let sha = sha256_hex_of(truncated);
        let blob = blob_file_path(&root, &sha, "png");
        let thumb = thumb_file_path(&root, &sha, 360, "webp");
        for file in [&blob, &thumb] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
        }
        fs::write(&blob, truncated).unwrap();
        fs::write(&thumb, b"existing").unwrap();
        assert_eq!(
            generate_thumbnails_sync(&root, &sha, "image/png", truncated, &[360, 900]).unwrap(),
            [360, 900]
        );
        assert_eq!(
            fs::read(thumb_file_path(&root, &sha, 900, "png")).unwrap(),
            truncated
        );
        assert!(generate_thumbnails_sync(&root, &sha, "image/png", truncated, &[720]).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn deduplicates_by_sha256_and_skips_reencode_when_scale_ge_1() {
        let tmp_dir =
            std::env::temp_dir().join(format!("meridian-imgstore-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&tmp_dir).expect("temp dir");

        let small = RgbaImage::from_pixel(120, 180, Rgba([24, 120, 220, 255]));
        let mut small_buf = Cursor::new(Vec::new());
        small
            .write_to(&mut small_buf, ImageFormat::Png)
            .expect("encode small png");
        let small_bytes = small_buf.into_inner();

        let large = RgbaImage::from_pixel(800, 1200, Rgba([220, 60, 80, 255]));
        let mut large_buf = Cursor::new(Vec::new());
        large
            .write_to(&mut large_buf, ImageFormat::Png)
            .expect("encode large png");
        let large_bytes = large_buf.into_inner();

        let store = ImageStore::new();
        let (sha_small, mime_small, w1, h1, widths1) = store
            .store_bytes_with_prewarm(&tmp_dir, &small_bytes, None, &[360])
            .await
            .expect("store small");
        assert_eq!(mime_small, "image/png");
        assert_eq!((w1, h1), (Some(120), Some(180)));
        assert_eq!(widths1, vec![360]);

        // Small image (120 <= 360) must keep original PNG without re-encoding to WebP.
        let (resolved_small, resolved_mime) = store
            .resolve_cached_file(&tmp_dir, &sha_small, &mime_small, Some(360))
            .expect("resolve small");
        assert_eq!(resolved_mime, "image/png");
        assert_eq!(fs::read(&resolved_small).expect("read small"), small_bytes);

        // Large image (800 > 360) produces WebP thumbnail.
        let (sha_large, mime_large, _, _, widths2) = store
            .store_bytes_with_prewarm(&tmp_dir, &large_bytes, None, &[360])
            .await
            .expect("store large");
        assert_eq!(widths2, vec![360]);
        let (resolved_large, thumb_mime) = store
            .resolve_cached_file(&tmp_dir, &sha_large, &mime_large, Some(360))
            .expect("resolve large");
        assert_eq!(thumb_mime, "image/webp");
        assert!(resolved_large.exists());

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
