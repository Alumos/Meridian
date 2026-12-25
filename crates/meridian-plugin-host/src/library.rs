//! Bridge between the `host-library` imports and the server's media libraries.
//!
//! The plugin host does not know how libraries and images are stored; the server
//! implements [`LibraryBridge`] and hands it to [`crate::PluginRuntimeService`].

use async_trait::async_trait;
use uuid::Uuid;

/// A media library as plugins see it.
#[derive(Debug, Clone)]
pub struct LibraryInfo {
    pub id: Uuid,
    pub name: String,
    /// `movie`, `tv`, `anime` or `mixed`.
    pub kind: String,
    pub item_count: u32,
    pub has_cover: bool,
}

/// Artwork of one title; image ids are the SHA-256 of the cached image.
#[derive(Debug, Clone)]
pub struct LibraryArtwork {
    pub item_id: Uuid,
    pub title: String,
    pub year: Option<u16>,
    pub poster: Option<String>,
    pub backdrop: Option<String>,
}

/// Server-side access to libraries and the image cache. Errors are user-facing text.
#[async_trait]
pub trait LibraryBridge: Send + Sync {
    async fn list_libraries(&self) -> Result<Vec<LibraryInfo>, String>;
    async fn list_artwork(
        &self,
        library_id: Uuid,
        limit: u32,
    ) -> Result<Vec<LibraryArtwork>, String>;
    /// The image re-encoded as JPEG, no wider than `max_width`.
    async fn read_image(&self, image_id: &str, max_width: u32) -> Result<Vec<u8>, String>;
    async fn set_cover(&self, library_id: Uuid, mime: &str, data: Vec<u8>) -> Result<(), String>;
}
