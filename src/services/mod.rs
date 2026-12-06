pub mod api_server;
pub mod bundle;
pub mod connect;
pub mod embeddings;
pub mod exporter;
pub mod graph_view;
pub mod history;
pub mod http;
pub mod importer;
#[cfg(feature = "mcp")]
pub mod mcp;
pub mod observer;
pub mod remote_client;
pub mod reranker;
pub mod search;
pub mod skills;

pub use api_server::{
    serve_api, AnswerRequest, AttachmentPayload, AutolinkRequest, ClearPayload, ConflictsRequest,
    ForgetPayload, LinkRequest, ObserveRequest, RecallRequest, RememberRequest, ServerOptions,
    SkillAddRequest, SkillGetResponse, SkillListResponse, SkillReindexRequest, SkillRemoveRequest,
    SkillSearchRequest, SkillSyncRequest, UnlinkRequest, UpdateRequest,
};
pub use bundle::{
    BundleAttachmentEntry, BundleImportResult, BundleManifest, BundleProgress, BundleService,
    BundleStats,
};
pub use connect::{ConnectResult, ConnectService, PlatformInfo};
#[cfg(feature = "mcp")]
pub use mcp::McpServer;

pub use embeddings::{
    cosine_similarity, EmbeddingChunkSpec, EmbeddingProvider, HashEmbeddingProvider,
    MultimodalInput, OllamaEmbeddingProvider, OnnxEmbeddingProvider,
};
pub use exporter::{ExportFilter, Exporter};
pub use graph_view::render_terminal;
pub use history::{CommandHistoryEntry, HistoryService};
pub use importer::{
    extract_imported_links, ImportCandidate, JsonMemoryImporter, MemoryImporter, OkfMemoryImporter,
};
pub use observer::{ObservedCandidate, ObserverService};
pub use remote_client::{LinkResult, RemoteClient};
pub use reranker::{
    AnswerResult, LlmReranker, OllamaReranker, OnnxQaReranker, PrecisionReranker, Reranker,
    Top1Reranker,
};
pub use search::HybridSearchEngine;
pub use skills::{
    collect_skill_extra_files, parse_skill_markdown, prepare_skill_from_dir,
    ParsedSkillFrontmatter, PreparedSkill, SkillProgress,
};
