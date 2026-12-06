use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillRecord {
    pub id: String,
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub keyword_source: String,
    pub folder_path: String,
    pub skill_md_path: String,
    pub content_hash: String,
    pub file_count: usize,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillChunkRecord {
    pub id: String,
    pub skill_id: String,
    pub skill_name: String,
    pub source_rel_path: String,
    pub chunk_kind: String,
    pub chunk_index: usize,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillSearchHit {
    pub skill: SkillRecord,
    pub score: f32,
    #[serde(default)]
    pub matched_keywords: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bm25_rank: Option<usize>,
    pub matched_source: String,
    pub matched_excerpt: String,
    pub matched_files: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill_md: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillIndexMeta {
    pub mode: String,
    pub keyword_extractor: String,
    pub skills_count: usize,
    pub keywords_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillSyncReport {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub unchanged: Vec<String>,
    pub removed: Vec<String>,
    pub keyword_extractor: String,
}

#[derive(Debug, Clone)]
pub struct SkillAddOptions {
    pub name: Option<String>,
    pub symlink: bool,
    pub skip_files: bool,
    pub max_file_bytes: usize,
    pub max_extra_files: usize,
}

impl Default for SkillAddOptions {
    fn default() -> Self {
        Self {
            name: None,
            symlink: false,
            skip_files: false,
            max_file_bytes: 256 * 1024,
            max_extra_files: 500,
        }
    }
}
