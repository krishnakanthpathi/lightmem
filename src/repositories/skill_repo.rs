use crate::models::{SkillChunkRecord, SkillIndexMeta, SkillRecord, SkillSearchHit};
use crate::repositories::sqlite_repo::{
    dedup_tokens, extract_clean_fts_tokens, format_fts5_and_expr, format_fts5_or_expr,
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct SkillRepository {
    conn: Mutex<Connection>,
    db_path: PathBuf,
}

impl SkillRepository {
    pub fn open<P: AsRef<Path>>(db_path: P) -> Result<Self> {
        let db_path = db_path.as_ref().to_path_buf();
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("Failed to create parent directory for {:?}", db_path)
                })?;
            }
        }
        let conn = Connection::open(&db_path)
            .with_context(|| format!("Failed to open skills SQLite DB at {:?}", db_path))?;
        let _ = conn.busy_timeout(std::time::Duration::from_millis(5000));
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let repo = Self {
            conn: Mutex::new(conn),
            db_path,
        };
        repo.init_schema()?;
        Ok(repo)
    }

    pub fn path(&self) -> &Path {
        &self.db_path
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| anyhow::anyhow!("SkillRepository SQLite mutex poisoned"))
    }

    fn init_schema(&self) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS skills (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL UNIQUE,
                description TEXT NOT NULL,
                tags TEXT NOT NULL,
                keywords TEXT NOT NULL DEFAULT '[]',
                keyword_source TEXT NOT NULL DEFAULT 'local',
                folder_path TEXT NOT NULL,
                skill_md_path TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                file_count INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS skill_chunks (
                id TEXT PRIMARY KEY,
                skill_id TEXT NOT NULL,
                skill_name TEXT NOT NULL,
                source_rel_path TEXT NOT NULL,
                chunk_kind TEXT NOT NULL,
                chunk_index INTEGER NOT NULL,
                content TEXT NOT NULL,
                FOREIGN KEY(skill_id) REFERENCES skills(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_skill_chunks_skill_id ON skill_chunks(skill_id);

            CREATE VIRTUAL TABLE IF NOT EXISTS skill_chunks_fts USING fts5(
                id UNINDEXED,
                skill_name,
                source_rel_path,
                content,
                tokenize='porter unicode61'
            );

            CREATE TRIGGER IF NOT EXISTS trg_skill_chunks_ad AFTER DELETE ON skill_chunks BEGIN
                DELETE FROM skill_chunks_fts WHERE id = old.id;
            END;
            ",
        )?;

        // Migrate legacy v0.14.0 vector-based skills.db cleanly without breaking existing installs.
        let skill_cols = table_columns(&conn, "skills")?;
        let has_legacy_chunk_cols =
            skill_cols.contains("chunk_count") || !skill_cols.contains("keywords");
        if has_legacy_chunk_cols {
            conn.execute_batch(
                "
                DROP TABLE IF EXISTS skill_vectors;
                DROP TABLE IF EXISTS skill_embedding_state;
                DROP TRIGGER IF EXISTS trg_skill_chunks_ad;
                DROP TABLE IF EXISTS skill_chunks_fts;
                DROP TABLE IF EXISTS skill_chunks;

                CREATE TABLE skills_v2 (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL UNIQUE,
                    description TEXT NOT NULL,
                    tags TEXT NOT NULL,
                    keywords TEXT NOT NULL DEFAULT '[]',
                    keyword_source TEXT NOT NULL DEFAULT 'local',
                    folder_path TEXT NOT NULL,
                    skill_md_path TEXT NOT NULL,
                    content_hash TEXT NOT NULL,
                    file_count INTEGER NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );

                INSERT INTO skills_v2 (id, name, description, tags, keywords, keyword_source, folder_path, skill_md_path, content_hash, file_count, created_at, updated_at)
                SELECT id, name, description, tags, '[]', 'local', folder_path, skill_md_path, content_hash, file_count, created_at, updated_at FROM skills;

                DROP TABLE skills;
                ALTER TABLE skills_v2 RENAME TO skills;

                CREATE TABLE skill_chunks (
                    id TEXT PRIMARY KEY,
                    skill_id TEXT NOT NULL,
                    skill_name TEXT NOT NULL,
                    source_rel_path TEXT NOT NULL,
                    chunk_kind TEXT NOT NULL,
                    chunk_index INTEGER NOT NULL,
                    content TEXT NOT NULL,
                    FOREIGN KEY(skill_id) REFERENCES skills(id) ON DELETE CASCADE
                );

                CREATE INDEX idx_skill_chunks_skill_id ON skill_chunks(skill_id);

                CREATE VIRTUAL TABLE skill_chunks_fts USING fts5(
                    id UNINDEXED,
                    skill_name,
                    source_rel_path,
                    content,
                    tokenize='porter unicode61'
                );

                CREATE TRIGGER trg_skill_chunks_ad AFTER DELETE ON skill_chunks BEGIN
                    DELETE FROM skill_chunks_fts WHERE id = old.id;
                END;
                ",
            )?;
        } else {
            conn.execute_batch(
                "
                DROP TABLE IF EXISTS skill_vectors;
                DROP TABLE IF EXISTS skill_embedding_state;
                ",
            )?;
        }
        Ok(())
    }

    pub fn upsert_skill(&self, record: &SkillRecord, chunks: &[SkillChunkRecord]) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;

        let existing_created_at: Option<String> = tx
            .query_row(
                "SELECT created_at FROM skills WHERE name = ?1",
                params![record.name],
                |r| r.get(0),
            )
            .optional()?;
        let created_at = existing_created_at.unwrap_or_else(|| record.created_at.to_rfc3339());

        // Cascade-deletes prior skill_chunks and skill_chunks_fts (via trigger)
        tx.execute(
            "DELETE FROM skills WHERE name = ?1 OR id = ?2",
            params![record.name, record.id],
        )?;

        let tags_json = serde_json::to_string(&record.tags)?;
        let keywords_json = serde_json::to_string(&record.keywords)?;
        tx.execute(
            "INSERT INTO skills (id, name, description, tags, keywords, keyword_source, folder_path, skill_md_path, content_hash, file_count, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                record.id,
                record.name,
                record.description,
                tags_json,
                keywords_json,
                record.keyword_source,
                record.folder_path,
                record.skill_md_path,
                record.content_hash,
                record.file_count as i64,
                created_at,
                record.updated_at.to_rfc3339(),
            ],
        )?;

        for chunk in chunks {
            tx.execute(
                "INSERT INTO skill_chunks (id, skill_id, skill_name, source_rel_path, chunk_kind, chunk_index, content)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    chunk.id,
                    chunk.skill_id,
                    chunk.skill_name,
                    chunk.source_rel_path,
                    chunk.chunk_kind,
                    chunk.chunk_index as i64,
                    chunk.content,
                ],
            )?;
            tx.execute(
                "INSERT INTO skill_chunks_fts (id, skill_name, source_rel_path, content)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    chunk.id,
                    chunk.skill_name,
                    chunk.source_rel_path,
                    chunk.content
                ],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    pub fn get_skill(&self, name: &str) -> Result<Option<SkillRecord>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT id, name, description, tags, keywords, keyword_source, folder_path, skill_md_path, content_hash, file_count, created_at, updated_at
             FROM skills WHERE name = ?1",
            params![name],
            row_to_skill,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_skills(&self) -> Result<Vec<SkillRecord>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, name, description, tags, keywords, keyword_source, folder_path, skill_md_path, content_hash, file_count, created_at, updated_at
             FROM skills ORDER BY name ASC",
        )?;
        let rows = stmt.query_map([], row_to_skill)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn remove_skill(&self, name: &str) -> Result<Option<SkillRecord>> {
        let existing = self.get_skill(name)?;
        if existing.is_none() {
            return Ok(None);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM skills WHERE name = ?1", params![name])?;
        tx.commit()?;
        Ok(existing)
    }

    pub fn index_meta(&self, active_extractor: &str) -> Result<SkillIndexMeta> {
        let skills = self.list_skills()?;
        let keywords_count: usize = skills.iter().map(|s| s.keywords.len()).sum();
        Ok(SkillIndexMeta {
            mode: "keywords".to_string(),
            keyword_extractor: active_extractor.to_string(),
            skills_count: skills.len(),
            keywords_count,
        })
    }

    /// Keyword + FTS5 BM25 search across stored skill keywords and indexed skill sections/files.
    pub fn search_skills(
        &self,
        query_keywords: &[String],
        raw_query: &str,
        limit: usize,
        min_score: Option<f32>,
        include_body: bool,
    ) -> Result<Vec<SkillSearchHit>> {
        let trimmed = raw_query.trim();
        anyhow::ensure!(
            !trimmed.is_empty() || !query_keywords.is_empty(),
            "Skill search query cannot be blank"
        );
        if let Some(min) = min_score {
            anyhow::ensure!(
                min.is_finite() && (0.0..=1.0).contains(&min),
                "min_score must be between 0.0 and 1.0"
            );
        }
        if limit == 0 {
            return Ok(Vec::new());
        }

        let conn = self.lock_conn()?;
        let skills = {
            let mut stmt = conn.prepare(
                "SELECT id, name, description, tags, keywords, keyword_source, folder_path, skill_md_path, content_hash, file_count, created_at, updated_at
                 FROM skills",
            )?;
            let rows = stmt.query_map([], row_to_skill)?;
            let mut list = Vec::new();
            for r in rows {
                list.push(r?);
            }
            list
        };
        if skills.is_empty() {
            return Ok(Vec::new());
        }

        let mut search_terms: Vec<String> = Vec::new();
        let mut seen_terms: HashSet<String> = HashSet::new();
        for kw in query_keywords {
            let low = kw.trim().to_ascii_lowercase();
            if !low.is_empty() && seen_terms.insert(low.clone()) {
                search_terms.push(low.clone());
            }
            for sub in split_match_tokens(&low) {
                if seen_terms.insert(sub.clone()) {
                    search_terms.push(sub);
                }
            }
        }
        for tok in extract_clean_fts_tokens(trimmed) {
            let low = tok.to_ascii_lowercase();
            if !low.is_empty() && seen_terms.insert(low.clone()) {
                search_terms.push(low.clone());
            }
            for sub in split_match_tokens(&low) {
                if seen_terms.insert(sub.clone()) {
                    search_terms.push(sub);
                }
            }
        }
        if search_terms.is_empty() {
            return Ok(Vec::new());
        }

        // 1. FTS5 BM25 over sections and extra files
        let fetch_limit = limit.saturating_mul(24).max(120);
        let fts_source = if query_keywords.is_empty() {
            trimmed.to_string()
        } else {
            format!("{} {}", trimmed, query_keywords.join(" "))
        };
        let fts_tokens = dedup_tokens(&extract_clean_fts_tokens(&fts_source), 16);
        let mut bm25_ranks: HashMap<String, usize> = HashMap::new();
        if !fts_tokens.is_empty() {
            let mut ranked_ids = Vec::new();
            let direct_tokens = dedup_tokens(&extract_clean_fts_tokens(trimmed), 10);
            if !direct_tokens.is_empty() {
                let and_expr = format_fts5_and_expr(&direct_tokens);
                if !and_expr.is_empty() {
                    ranked_ids.extend(run_chunk_fts(&conn, &and_expr, fetch_limit)?);
                }
            }
            if ranked_ids.len() < fetch_limit {
                let mut seen: HashSet<String> = ranked_ids.iter().cloned().collect();
                let or_expr = format_fts5_or_expr(&fts_tokens);
                for id in run_chunk_fts(&conn, &or_expr, fetch_limit)? {
                    if seen.insert(id.clone()) {
                        ranked_ids.push(id);
                    }
                }
            }
            for (idx, id) in ranked_ids.into_iter().take(fetch_limit).enumerate() {
                bm25_ranks.insert(id, idx + 1);
            }
        }

        struct ChunkHit {
            source_rel_path: String,
            content: String,
            bm25_rank: usize,
        }

        let mut chunks_by_skill: HashMap<String, Vec<ChunkHit>> = HashMap::new();
        if !bm25_ranks.is_empty() {
            let cand_list: Vec<String> = bm25_ranks.keys().cloned().collect();
            for batch in cand_list.chunks(400) {
                let placeholders = std::iter::repeat_n("?", batch.len())
                    .collect::<Vec<_>>()
                    .join(",");
                let sql = format!(
                    "SELECT id, skill_id, source_rel_path, content
                     FROM skill_chunks WHERE id IN ({})",
                    placeholders
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(batch), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })?;
                for row in rows {
                    let (id, skill_id, source_rel_path, content) = row?;
                    if let Some(&rank) = bm25_ranks.get(&id) {
                        chunks_by_skill.entry(skill_id).or_default().push(ChunkHit {
                            source_rel_path,
                            content,
                            bm25_rank: rank,
                        });
                    }
                }
            }
        }

        // 2. Score each skill by keyword matches + FTS5 BM25
        let base_term_count = search_terms.len().clamp(1, 6) as f32;
        let mut hits: Vec<SkillSearchHit> = Vec::new();
        for skill in skills {
            let mut skill_phrases: HashSet<String> = HashSet::new();
            let mut skill_words: HashSet<String> = HashSet::new();
            let mut name_or_tag_words: HashSet<String> = HashSet::new();

            let mut add_term = |raw: &str, is_priority: bool| {
                let low = raw.trim().to_ascii_lowercase();
                if low.is_empty() {
                    return;
                }
                skill_phrases.insert(low.clone());
                if is_priority {
                    name_or_tag_words.insert(low.clone());
                }
                for sub in split_match_tokens(&low) {
                    skill_words.insert(sub.clone());
                    if is_priority {
                        name_or_tag_words.insert(sub);
                    }
                }
            };

            add_term(&skill.name, true);
            for t in &skill.tags {
                add_term(t, true);
            }
            for k in &skill.keywords {
                add_term(k, false);
            }
            for d in extract_clean_fts_tokens(&skill.description) {
                add_term(&d, false);
            }

            let mut matched_keywords: Vec<String> = Vec::new();
            let mut priority_hit = false;
            for qt in &search_terms {
                let exact = skill_phrases.contains(qt) || skill_words.contains(qt);
                let stem_match = !exact
                    && qt.len() >= 4
                    && skill_words.iter().any(|sw| {
                        sw.len() >= 4
                            && ((sw.starts_with(qt) && sw.len() - qt.len() <= 4)
                                || (qt.starts_with(sw) && qt.len() - sw.len() <= 4))
                    });
                if exact || stem_match {
                    matched_keywords.push(qt.clone());
                    if name_or_tag_words.contains(qt) {
                        priority_hit = true;
                    }
                }
            }

            let mut chunk_hits = chunks_by_skill.remove(&skill.id).unwrap_or_default();
            chunk_hits.sort_by_key(|c| c.bm25_rank);
            let best_bm25_rank = chunk_hits.first().map(|c| c.bm25_rank);

            if matched_keywords.is_empty() && best_bm25_rank.is_none() {
                continue;
            }

            let kw_ratio = (matched_keywords.len() as f32 / base_term_count).clamp(0.0, 1.0);
            let bm25_signal = best_bm25_rank
                .map(|r| 1.0 / (1.0 + (r.saturating_sub(1)) as f32 * 0.2))
                .unwrap_or(0.0);
            let priority_bonus = if priority_hit { 0.08 } else { 0.0 };

            let score = if !matched_keywords.is_empty() && best_bm25_rank.is_some() {
                (0.60 * kw_ratio + 0.35 * bm25_signal + priority_bonus).clamp(0.05, 1.0)
            } else if !matched_keywords.is_empty() {
                (0.75 * kw_ratio + priority_bonus).clamp(0.05, 1.0)
            } else {
                (0.55 * bm25_signal).clamp(0.05, 1.0)
            };

            if let Some(min) = min_score {
                if score < min {
                    continue;
                }
            }

            let mut matched_files: Vec<String> = Vec::new();
            for c in &chunk_hits {
                let clean = c
                    .source_rel_path
                    .strip_suffix("#header")
                    .unwrap_or(&c.source_rel_path)
                    .to_string();
                if !matched_files.contains(&clean) {
                    matched_files.push(clean);
                    if matched_files.len() >= 5 {
                        break;
                    }
                }
            }
            if matched_files.is_empty() {
                matched_files.push("SKILL.md".to_string());
            }

            let (matched_source, matched_excerpt) = if let Some(top) = chunk_hits.first() {
                (
                    top.source_rel_path.clone(),
                    truncate_excerpt(&top.content, 240),
                )
            } else {
                (
                    "SKILL.md#keywords".to_string(),
                    truncate_excerpt(&skill.description, 240),
                )
            };

            let skill_md = if include_body {
                std::fs::read_to_string(&skill.skill_md_path).ok()
            } else {
                None
            };

            hits.push(SkillSearchHit {
                skill,
                score,
                matched_keywords,
                bm25_rank: best_bm25_rank,
                matched_source,
                matched_excerpt,
                matched_files,
                skill_md,
            });
        }

        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| b.matched_keywords.len().cmp(&a.matched_keywords.len()))
                .then_with(|| match (a.bm25_rank, b.bm25_rank) {
                    (Some(x), Some(y)) => x.cmp(&y),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                })
                .then_with(|| a.skill.name.cmp(&b.skill.name))
        });
        hits.truncate(limit);
        Ok(hits)
    }
}

fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({})", table))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    let mut cols = HashSet::new();
    for r in rows {
        cols.insert(r?);
    }
    Ok(cols)
}

fn split_match_tokens(raw: &str) -> Vec<String> {
    raw.split(|c: char| !c.is_alphanumeric())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.len() >= 2)
        .collect()
}

fn run_chunk_fts(conn: &Connection, expr: &str, limit: usize) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT id FROM skill_chunks_fts
         WHERE skill_chunks_fts MATCH ?1
         ORDER BY bm25(skill_chunks_fts, 4.0, 2.0, 1.0)
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![expr, limit as i64], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn row_to_skill(r: &rusqlite::Row<'_>) -> rusqlite::Result<SkillRecord> {
    let tags_str: String = r.get(3)?;
    let tags: Vec<String> = serde_json::from_str(&tags_str).unwrap_or_default();
    let kw_str: String = r.get(4)?;
    let keywords: Vec<String> = serde_json::from_str(&kw_str).unwrap_or_default();
    let keyword_source: String = r.get(5)?;
    let created_str: String = r.get(10)?;
    let updated_str: String = r.get(11)?;
    let created_at = DateTime::parse_from_rfc3339(&created_str)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    let updated_at = DateTime::parse_from_rfc3339(&updated_str)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    Ok(SkillRecord {
        id: r.get(0)?,
        name: r.get(1)?,
        description: r.get(2)?,
        tags,
        keywords,
        keyword_source,
        folder_path: r.get(6)?,
        skill_md_path: r.get(7)?,
        content_hash: r.get(8)?,
        file_count: r.get::<_, i64>(9)?.max(0) as usize,
        created_at,
        updated_at,
    })
}

fn truncate_excerpt(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let truncated: String = collapsed.chars().take(max_chars).collect();
        format!("{}...", truncated)
    }
}
