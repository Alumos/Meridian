//! `host-library` for plugins: library listings, artwork from the image cache,
//! and library covers (served to Emby clients as the library's Primary image).

use std::io::Cursor;
use std::path::PathBuf;

use async_trait::async_trait;
use image::ImageFormat;
use image::imageops::FilterType;
use meridian_db::{MediaRepo, PgPool, PluginMarketRepo};
use meridian_media::MediaPipelineService;
use meridian_plugin_host::{LibraryArtwork, LibraryBridge, LibraryInfo};
use uuid::Uuid;

use crate::events::EventBus;

pub struct LibraryCovers {
    pool: PgPool,
    pipeline: MediaPipelineService,
    event_bus: Option<EventBus>,
}

impl LibraryCovers {
    #[must_use]
    pub fn new(pool: PgPool, pipeline: MediaPipelineService) -> Self {
        Self {
            pool,
            pipeline,
            event_bus: None,
        }
    }

    #[must_use]
    pub fn with_event_bus(mut self, event_bus: EventBus) -> Self {
        self.event_bus = Some(event_bus);
        self
    }

    async fn cache_root(&self) -> Result<PathBuf, String> {
        self.pipeline
            .load_storage_paths()
            .await
            .map(|p| PathBuf::from(p.cache_images_dir))
            .map_err(|e| format!("读取图片缓存目录失败：{e}"))
    }
}

fn db_err(e: impl std::fmt::Display) -> String {
    format!("数据库错误：{e}")
}

use crate::plugin_theme::raster_mime as sniff_mime;

fn to_jpeg(bytes: &[u8], max_width: u32) -> Result<Vec<u8>, String> {
    let img = image::load_from_memory(bytes).map_err(|e| format!("解码图片失败：{e}"))?;
    let img = if img.width() > max_width {
        let h = (u64::from(img.height()) * u64::from(max_width) / u64::from(img.width())).max(1);
        img.resize_exact(
            max_width,
            u32::try_from(h).unwrap_or(1),
            FilterType::Triangle,
        )
    } else {
        img
    };
    let mut out = Cursor::new(Vec::new());
    img.to_rgb8()
        .write_to(&mut out, ImageFormat::Jpeg)
        .map_err(|e| format!("编码图片失败：{e}"))?;
    Ok(out.into_inner())
}

#[async_trait]
impl LibraryBridge for LibraryCovers {
    async fn list_libraries(&self) -> Result<Vec<LibraryInfo>, String> {
        let rows = PluginMarketRepo::library_summaries(&self.pool)
            .await
            .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|r| LibraryInfo {
                id: r.id,
                name: r.name,
                kind: match r.media_kind.as_str() {
                    k @ ("movie" | "tv" | "anime") => k.to_owned(),
                    _ => "mixed".to_owned(),
                },
                item_count: u32::try_from(r.item_count).unwrap_or(u32::MAX),
                has_cover: r.cover_sha256.is_some(),
            })
            .collect())
    }

    async fn list_artwork(
        &self,
        library_id: Uuid,
        limit: u32,
    ) -> Result<Vec<LibraryArtwork>, String> {
        let rows = PluginMarketRepo::library_artwork(&self.pool, library_id, i64::from(limit))
            .await
            .map_err(db_err)?;
        let clean = |p: Option<String>| {
            p.map(|s| s.trim().to_owned())
                .filter(|s| meridian_media::scrape::imagestore::is_valid_sha256_hex(s))
        };
        Ok(rows
            .into_iter()
            .map(|r| LibraryArtwork {
                item_id: r.id,
                title: r.title,
                year: r.release_year.and_then(|y| u16::try_from(y).ok()),
                poster: clean(r.poster_path),
                backdrop: clean(r.backdrop_path),
            })
            .collect())
    }

    async fn read_image(&self, image_id: &str, max_width: u32) -> Result<Vec<u8>, String> {
        let asset = MediaRepo::get_image_asset_by_sha256(&self.pool, image_id)
            .await
            .map_err(db_err)?
            .ok_or_else(|| "图片不在缓存里".to_owned())?;
        let root = self.cache_root().await?;
        let (path, _) = self
            .pipeline
            .image_store
            .resolve_cached_file(&root, image_id, &asset.mime_type, None)
            .map_err(|e| e.to_string())?;
        let bytes = tokio::fs::read(&path)
            .await
            .map_err(|_| "图片文件不可读".to_owned())?;
        tokio::task::spawn_blocking(move || to_jpeg(&bytes, max_width))
            .await
            .map_err(|e| e.to_string())?
    }

    async fn set_cover(&self, library_id: Uuid, mime: &str, data: Vec<u8>) -> Result<(), String> {
        if sniff_mime(&data) != Some(mime) {
            return Err(format!("封面内容与声明的格式 {mime} 不符"));
        }
        let root = self.cache_root().await?;
        let (sha, stored_mime, ..) = self
            .pipeline
            .image_store
            .store_bytes_with_prewarm(&root, &data, Some(mime), &[])
            .await
            .map_err(|e| format!("保存封面失败：{e}"))?;
        let found = PluginMarketRepo::set_library_cover(&self.pool, library_id, &sha, &stored_mime)
            .await
            .map_err(db_err)?;
        if found {
            if let Some(bus) = &self.event_bus {
                bus.publish_admin(
                    "library.cover.updated",
                    serde_json::json!({"library_id": library_id}),
                );
            }
            Ok(())
        } else {
            Err("媒体库不存在".to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_cover_formats() {
        assert_eq!(sniff_mime(b"GIF89a...."), Some("image/gif"));
        assert_eq!(sniff_mime(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(sniff_mime(b"<svg"), None);
    }

    #[test]
    fn scales_down_to_jpeg() {
        let img = image::RgbImage::from_pixel(400, 200, image::Rgb([200, 10, 10]));
        let mut png = Cursor::new(Vec::new());
        img.write_to(&mut png, ImageFormat::Png).unwrap();
        let jpeg = to_jpeg(&png.into_inner(), 100).unwrap();
        let back = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((back.width(), back.height()), (100, 50));
    }
}
