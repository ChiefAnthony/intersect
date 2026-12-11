pub mod chunker;
pub mod config;
pub mod credentials;
pub mod index;
mod toc;
pub mod vault;
pub mod vec_ext;
pub mod watcher;

pub use chunker::{
    ChunkedSource, SourceError, chunk_source_path, chunk_source_path_with_mode,
    format_chunk_excerpt, parse_pdftotext_pages,
};
pub use config::{
    EmbeddingConfig, HarnessKind, PdfExtractorMode, ProviderConfig, RoleEfforts, RoleEffortsPatch,
    RoleModels, RoleModelsPatch, SettingsUpdate, SourceConfig, VaultConfig, WireProtocol,
    effort_levels, provider_availability, provider_binary, recommended_efforts, recommended_models,
    suggested_models,
};
pub use credentials::{ApiKey, ApiKeySource, api_key, store_api_key, use_credentials_file};
pub use index::{FtsHit, IndexError, MemoryError, SqliteIndex};
pub use vault::{
    ConflictKind, ReconcileConflict, ReconcileReport, RemovalOperation, RemovalOutcome,
    RemovalPreview, RemovalTarget, SessionLock, SettingsError, SettingsPlan, TopicRef, VaultError,
    VaultStore, belief_id_for, new_capture_id, source_id_for,
};
pub use watcher::{SyncOutcome, VaultWatcher, WatcherHandle, sync_path};
