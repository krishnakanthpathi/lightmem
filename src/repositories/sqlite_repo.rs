use crate::models::{
    compute_sha256_hex, encode_base64, extract_wikilinks, AttachmentInput, AttachmentMetadata,
    EntityFilter, EntityRecord, EntitySummary, GraphEdge, GraphNode, GraphSnapshot, ListSort,
    MemoryLink, MemoryRecord, MemoryStatus, MemoryType, PaginatedMemories, RelatedMemory,
    StorageStats,
};
use crate::services::embeddings::{
    cosine_similarity, validate_vector, EmbeddingProvider, MultimodalInput,
};
use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct Bm25HybridResult {
    pub ranked_ids: Vec<(String, f32)>,
    pub corrected_query: Option<String>,
    pub resolved_tokens: Vec<String>,
}

pub struct Storage {
    conn: Arc<Mutex<Connection>>,
    path: PathBuf,
    context: Option<crate::models::MemoryContext>,
}

impl Storage {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path_buf = path.as_ref().to_path_buf();
        if let Some(parent) = path_buf.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create parent directory for {:?}", path_buf))?;
        }

        let conn = Connection::open(&path_buf)
            .with_context(|| format!("Failed to open SQLite database at {:?}", path_buf))?;

        #[cfg(unix)]
        if path_buf != Path::new(":memory:") {
            use std::os::unix::fs::PermissionsExt;
            if path_buf.exists() {
                let _ = std::fs::set_permissions(&path_buf, std::fs::Permissions::from_mode(0o600));
            }
            let wal = PathBuf::from(format!("{}-wal", path_buf.display()));
            if wal.exists() {
                let _ = std::fs::set_permissions(&wal, std::fs::Permissions::from_mode(0o600));
            }
            let shm = PathBuf::from(format!("{}-shm", path_buf.display()));
            if shm.exists() {
                let _ = std::fs::set_permissions(&shm, std::fs::Permissions::from_mode(0o600));
            }
        }

        // Set busy timeout for WAL concurrency (10 seconds)
        conn.busy_timeout(std::time::Duration::from_secs(10))?;

        // Enable WAL mode for high concurrency & speed
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;

        let storage = Self {
            conn: Arc::new(Mutex::new(conn)),
            path: path_buf,
            context: None,
        };

        storage.migrate()?;
        Ok(storage)
    }

    /// Inspect a vault database safely in read-only mode to retrieve count and embedding identity without holding locks.
    pub fn inspect_vault_state(path: &Path) -> Result<(i64, Option<String>)> {
        if !path.exists() {
            return Ok((0, None));
        }
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("Cannot inspect selected vault {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_millis(250))?;
        let count: i64 = conn
            .query_row("SELECT count(*) FROM memories", [], |r| r.get(0))
            .unwrap_or(0);
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='embedding_state' AND type='table')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        let identity = if exists {
            conn.query_row(
                "SELECT identity FROM embedding_state WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        };
        Ok((count, identity))
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let storage = Self {
            conn: Arc::new(Mutex::new(conn)),
            path: PathBuf::from(":memory:"),
            context: None,
        };
        conn_settings(&storage)?;
        storage.migrate()?;
        Ok(storage)
    }

    pub fn with_context(mut self, context: crate::models::MemoryContext) -> Self {
        self.context = Some(context);
        self
    }

    pub fn clone_with_context(&self, context: Option<crate::models::MemoryContext>) -> Self {
        Self {
            conn: Arc::clone(&self.conn),
            path: self.path.clone(),
            context,
        }
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Database lock poisoned or unavailable"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn source_context(&self) -> Option<&crate::models::MemoryContext> {
        self.context.as_ref()
    }

    pub fn revision(&self) -> Result<i64> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("Storage lock unavailable"))?;
        conn.query_row(
            "SELECT revision FROM storage_revision WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .map_err(Into::into)
    }

    fn migrate(&self) -> Result<()> {
        let mut conn = self.lock_conn()?;

        // Fast-path: Check user_version and need for repair first on connection before acquiring an Immediate write lock
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        anyhow::ensure!(
            version <= 7,
            "Database schema is newer than this version of LightMem"
        );
        if version == 6 {
            let has_memories: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='memories')",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            let needs_tag_or_key_repair = if has_memories {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM memories WHERE tags NOT LIKE '[%' OR (dedup_key = '' AND TRIM(content) != ''))",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(false)
            } else {
                false
            };
            if !needs_tag_or_key_repair {
                return Ok(());
            }
        }

        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        anyhow::ensure!(
            version <= 7,
            "Database schema is newer than this version of LightMem"
        );
        if version >= 4 {
            if version == 7 {
                tx.execute_batch(
                    r#"
                    DROP TRIGGER IF EXISTS revision_tombstones_ai;
                    DROP TRIGGER IF EXISTS revision_tombstones_au;
                    DROP TRIGGER IF EXISTS revision_tombstones_ad;
                    DROP TRIGGER IF EXISTS revision_links_ai;
                    DROP TRIGGER IF EXISTS revision_links_au;
                    DROP TRIGGER IF EXISTS revision_links_ad;
                    DROP TRIGGER IF EXISTS revision_entities_ai;
                    DROP TRIGGER IF EXISTS revision_entities_ad;
                    DROP TABLE IF EXISTS memory_tombstones;
                    "#,
                )?;
                tx.pragma_update(None, "user_version", 6)?;
            }
            if version == 4 {
                tx.execute("ALTER TABLE memories ADD COLUMN context_json TEXT", [])?;
                tx.pragma_update(None, "user_version", 5)?;
            }
            if version < 6 {
                tx.execute_batch(
                    r#"
                    CREATE TABLE IF NOT EXISTS memory_entities (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        memory_id TEXT NOT NULL,
                        entity_name TEXT NOT NULL,
                        entity_val TEXT NOT NULL,
                        created_at TEXT NOT NULL,
                        FOREIGN KEY (memory_id) REFERENCES memories(id) ON DELETE CASCADE
                    );
                    CREATE INDEX IF NOT EXISTS idx_entities_memory_id ON memory_entities(memory_id);
                    CREATE INDEX IF NOT EXISTS idx_entities_lookup ON memory_entities(entity_name, entity_val);
                    "#,
                )?;
                tx.pragma_update(None, "user_version", 6)?;
            }
            let needs_tag_or_key_repair: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM memories WHERE tags NOT LIKE '[%' OR (dedup_key = '' AND TRIM(content) != ''))",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if needs_tag_or_key_repair {
                repair_legacy_tags_and_dedup_keys(&tx)?;
            }
            tx.commit()?;
            return Ok(());
        }

        if version < 2 {
            tx.execute_batch(
                r#"
                -- Core memories table
                CREATE TABLE IF NOT EXISTS memories (
                    id TEXT PRIMARY KEY,
                    category TEXT NOT NULL,
                    title TEXT NOT NULL,
                    content TEXT NOT NULL,
                    tags TEXT NOT NULL,
                    confidence REAL NOT NULL,
                    status TEXT NOT NULL,
                    provenance TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    expired_at TEXT
                );

                CREATE INDEX IF NOT EXISTS idx_memories_category ON memories(category);
                CREATE INDEX IF NOT EXISTS idx_memories_status ON memories(status);
                CREATE INDEX IF NOT EXISTS idx_memories_created_at ON memories(created_at);

                -- FTS5 full-text index
                CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
                    id UNINDEXED,
                    title,
                    content,
                    tags,
                    tokenize='porter unicode61'
                );

                -- FTS synchronization triggers
                CREATE TRIGGER IF NOT EXISTS trg_memories_ai AFTER INSERT ON memories BEGIN
                    INSERT INTO memories_fts(id, title, content, tags) 
                    VALUES (new.id, new.title, new.content, new.tags);
                END;

                CREATE TRIGGER IF NOT EXISTS trg_memories_ad AFTER DELETE ON memories BEGIN
                    DELETE FROM memories_fts WHERE id = old.id;
                END;

                CREATE TRIGGER IF NOT EXISTS trg_memories_au AFTER UPDATE OF title, content, tags ON memories
                WHEN old.title IS NOT new.title OR old.content IS NOT new.content OR old.tags IS NOT new.tags
                BEGIN
                    DELETE FROM memories_fts WHERE id = old.id;
                    INSERT INTO memories_fts(id, title, content, tags) 
                    VALUES (new.id, new.title, new.content, new.tags);
                END;

                -- Vector embeddings table
                CREATE TABLE IF NOT EXISTS memory_vectors (
                    id TEXT PRIMARY KEY,
                    embedding BLOB NOT NULL,
                    dims INTEGER NOT NULL,
                    FOREIGN KEY(id) REFERENCES memories(id) ON DELETE CASCADE
                );
                "#,
            )?;

            // Upgrade legacy databases atomically and repair duplicate/stale FTS rows.
            tx.execute_batch("DELETE FROM memories_fts;
                INSERT INTO memories_fts(id, title, content, tags) SELECT id, title, content, tags FROM memories;
                CREATE TABLE IF NOT EXISTS embedding_state (singleton INTEGER PRIMARY KEY CHECK(singleton=1), identity TEXT NOT NULL, dims INTEGER NOT NULL);
                CREATE TABLE IF NOT EXISTS storage_revision (singleton INTEGER PRIMARY KEY CHECK(singleton=1), revision INTEGER NOT NULL);
                INSERT OR IGNORE INTO storage_revision VALUES (1, 0);
                CREATE TRIGGER IF NOT EXISTS revision_ai AFTER INSERT ON memories BEGIN UPDATE storage_revision SET revision=revision+1; END;
                CREATE TRIGGER IF NOT EXISTS revision_au AFTER UPDATE ON memories BEGIN UPDATE storage_revision SET revision=revision+1; END;
                CREATE TRIGGER IF NOT EXISTS revision_ad AFTER DELETE ON memories BEGIN UPDATE storage_revision SET revision=revision+1; END;")?;
            let has_key = {
                let mut stmt = tx.prepare("PRAGMA table_info(memories)")?;
                let names = stmt
                    .query_map([], |r| r.get::<_, String>(1))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                names.iter().any(|name| name == "dedup_key")
            };
            if !has_key {
                tx.execute(
                    "ALTER TABLE memories ADD COLUMN dedup_key TEXT NOT NULL DEFAULT ''",
                    [],
                )?;
            }
            tx.execute("CREATE INDEX IF NOT EXISTS idx_memories_dedup ON memories(status, category, dedup_key)", [])?;
            // Store tags as JSON so commas inside a tag survive a round trip.
            repair_legacy_tags_and_dedup_keys(&tx)?;
        } else {
            let needs_tag_or_key_repair: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM memories WHERE tags NOT LIKE '[%' OR (dedup_key = '' AND TRIM(content) != ''))",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if needs_tag_or_key_repair {
                repair_legacy_tags_and_dedup_keys(&tx)?;
            }
        }

        // Schema v3: memory_links table
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS memory_links (
                source_id TEXT NOT NULL,
                target_id TEXT NOT NULL,
                relation TEXT NOT NULL DEFAULT 'relates_to',
                weight REAL NOT NULL DEFAULT 1.0,
                created_at TEXT NOT NULL,
                PRIMARY KEY (source_id, target_id, relation),
                FOREIGN KEY (source_id) REFERENCES memories(id) ON DELETE CASCADE,
                FOREIGN KEY (target_id) REFERENCES memories(id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_links_source ON memory_links(source_id);
            CREATE INDEX IF NOT EXISTS idx_links_target ON memory_links(target_id);
            "#,
        )?;

        // Schema v4: isolated memory_attachments table with immutable binary BLOBs & FTS metadata sync
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS memory_attachments (
                id TEXT PRIMARY KEY,
                memory_id TEXT NOT NULL,
                filename TEXT NOT NULL,
                mime_type TEXT NOT NULL,
                media_kind TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                sha256 TEXT NOT NULL,
                dimensions TEXT,
                duration_secs REAL,
                data BLOB NOT NULL,
                created_at TEXT NOT NULL,
                FOREIGN KEY (memory_id) REFERENCES memories(id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_attachments_memory_id ON memory_attachments(memory_id);
            CREATE INDEX IF NOT EXISTS idx_attachments_media_kind ON memory_attachments(media_kind);
            CREATE INDEX IF NOT EXISTS idx_attachments_sha256 ON memory_attachments(sha256);
            CREATE UNIQUE INDEX IF NOT EXISTS idx_attachments_mem_sha256 ON memory_attachments(memory_id, sha256);

            CREATE TRIGGER IF NOT EXISTS trg_attachments_immutable
            BEFORE UPDATE ON memory_attachments
            BEGIN
                SELECT RAISE(ABORT, 'Attachment binary payload is immutable; only LightMem may delete and replace attachments');
            END;

            DROP TRIGGER IF EXISTS trg_memories_ai;
            DROP TRIGGER IF EXISTS trg_memories_au;

            CREATE TRIGGER trg_memories_ai AFTER INSERT ON memories BEGIN
                INSERT INTO memories_fts(id, title, content, tags)
                VALUES (
                    new.id,
                    new.title,
                    new.content || COALESCE(' ' || (SELECT group_concat(filename || ' ' || media_kind || ' ' || mime_type || ' ' || COALESCE(dimensions, '') || ' ' || sha256, ' ') FROM memory_attachments WHERE memory_id = new.id), ''),
                    new.tags
                );
            END;

            CREATE TRIGGER trg_memories_au AFTER UPDATE OF title, content, tags ON memories
            WHEN old.title IS NOT new.title OR old.content IS NOT new.content OR old.tags IS NOT new.tags
            BEGIN
                DELETE FROM memories_fts WHERE id = old.id;
                INSERT INTO memories_fts(id, title, content, tags)
                VALUES (
                    new.id,
                    new.title,
                    new.content || COALESCE(' ' || (SELECT group_concat(filename || ' ' || media_kind || ' ' || mime_type || ' ' || COALESCE(dimensions, '') || ' ' || sha256, ' ') FROM memory_attachments WHERE memory_id = new.id), ''),
                    new.tags
                );
            END;

            CREATE TRIGGER IF NOT EXISTS trg_attachments_ai AFTER INSERT ON memory_attachments BEGIN
                DELETE FROM memories_fts WHERE id = new.memory_id;
                INSERT INTO memories_fts(id, title, content, tags)
                SELECT
                    m.id,
                    m.title,
                    m.content || COALESCE(' ' || (SELECT group_concat(filename || ' ' || media_kind || ' ' || mime_type || ' ' || COALESCE(dimensions, '') || ' ' || sha256, ' ') FROM memory_attachments WHERE memory_id = m.id), ''),
                    m.tags
                FROM memories m WHERE m.id = new.memory_id;
                UPDATE storage_revision SET revision = revision + 1;
            END;

            CREATE TRIGGER IF NOT EXISTS trg_attachments_ad AFTER DELETE ON memory_attachments BEGIN
                DELETE FROM memories_fts WHERE id = old.memory_id;
                INSERT INTO memories_fts(id, title, content, tags)
                SELECT
                    m.id,
                    m.title,
                    m.content || COALESCE(' ' || (SELECT group_concat(filename || ' ' || media_kind || ' ' || mime_type || ' ' || COALESCE(dimensions, '') || ' ' || sha256, ' ') FROM memory_attachments WHERE memory_id = m.id), ''),
                    m.tags
                FROM memories m WHERE m.id = old.memory_id;
                UPDATE storage_revision SET revision = revision + 1;
            END;
            "#,
        )?;
        let has_context: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('memories') WHERE name='context_json')",
            [],
            |r| r.get(0),
        )?;
        if !has_context {
            tx.execute("ALTER TABLE memories ADD COLUMN context_json TEXT", [])?;
        }
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS memory_entities (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                memory_id TEXT NOT NULL,
                entity_name TEXT NOT NULL,
                entity_val TEXT NOT NULL,
                created_at TEXT NOT NULL,
                FOREIGN KEY (memory_id) REFERENCES memories(id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_entities_memory_id ON memory_entities(memory_id);
            CREATE INDEX IF NOT EXISTS idx_entities_lookup ON memory_entities(entity_name, entity_val);
            "#,
        )?;
        tx.pragma_update(None, "user_version", 6)?;
        tx.commit()?;
        Ok(())
    }

    pub fn insert_memory(&self, memory: &MemoryRecord, vector: Option<&[f32]>) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Low-level writes cannot prove the embedding model identity. Invalidate it.
        tx.execute("DELETE FROM embedding_state", [])?;
        write_record(&tx, memory, self.context.as_ref(), true, |merged| {
            if merged.to_card_text() != memory.to_card_text() {
                return Ok(None);
            }
            Ok(vector.map(<[f32]>::to_vec))
        })?;
        tx.commit()?;
        Ok(())
    }

    pub fn embedding_identity(&self) -> Result<Option<String>> {
        let conn = self.lock_conn()?;
        Ok(conn
            .query_row(
                "SELECT identity FROM embedding_state WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn check_embedding_identity(&self, identity: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        check_identity(&conn, identity)
    }

    pub fn insert_indexed_batch(
        &self,
        memories: &[MemoryRecord],
        embedder: &dyn EmbeddingProvider,
        identity: &str,
        merge: bool,
    ) -> Result<Vec<MemoryRecord>> {
        self.insert_indexed_batch_with_attachments(memories, &[], embedder, identity, merge)
    }

    pub fn insert_indexed_with_attachments(
        &self,
        memory: &MemoryRecord,
        attachments: &[AttachmentInput],
        embedder: &dyn EmbeddingProvider,
        identity: &str,
        merge: bool,
    ) -> Result<MemoryRecord> {
        let mut mem = memory.clone();
        mem.attachments = attachments.iter().map(|a| a.metadata.clone()).collect();
        let paired = vec![(mem.id.clone(), attachments.to_vec())];
        let mut batch =
            self.insert_indexed_batch_with_attachments(&[mem], &paired, embedder, identity, merge)?;
        batch
            .pop()
            .with_context(|| "Failed to insert indexed memory: empty batch returned")
    }

    fn get_primary_multimodal_payload_from_inputs(
        inputs: &[AttachmentInput],
    ) -> Option<(Option<String>, Option<String>)> {
        let mut best_img = None;
        let mut best_aud = None;
        for att in inputs {
            let kind = att.metadata.media_kind.as_str();
            if kind == "image" && best_img.is_none() {
                best_img = Some(encode_base64(&att.data));
            } else if kind == "video" && best_img.is_none() {
                if let Some(frame) =
                    crate::services::observer::ObserverService::extract_video_keyframe_jpeg(
                        &att.data,
                    )
                {
                    best_img = Some(encode_base64(&frame));
                }
            } else if kind == "audio"
                && best_aud.is_none()
                && att.metadata.duration_secs.unwrap_or(0.0) >= 0.5
            {
                best_aud = Some(encode_base64(&att.data));
            }
        }
        if best_img.is_some() || best_aud.is_some() {
            Some((best_img, best_aud))
        } else {
            None
        }
    }

    pub fn insert_indexed_batch_with_attachments(
        &self,
        memories: &[MemoryRecord],
        attachments_by_mem: &[(String, Vec<AttachmentInput>)],
        embedder: &dyn EmbeddingProvider,
        identity: &str,
        merge: bool,
    ) -> Result<Vec<MemoryRecord>> {
        for memory in memories {
            anyhow::ensure!(
                !memory.id.trim().is_empty() && !memory.content.trim().is_empty(),
                "Memory ID and content cannot be blank"
            );
            anyhow::ensure!(
                memory.confidence.is_finite() && (0.0..=1.0).contains(&memory.confidence),
                "Confidence must be between 0 and 1"
            );
        }

        // 1. Compute embeddings upfront OUTSIDE of SQLite write lock
        let mut precomputed_vectors = Vec::with_capacity(memories.len());
        for chunk in memories.chunks(32) {
            let texts: Vec<String> = chunk.iter().map(MemoryRecord::to_card_text).collect();
            let vectors = if embedder.supports_multimodal() {
                let media_payloads: Vec<Option<(Option<String>, Option<String>)>> = chunk
                    .iter()
                    .map(|mem| {
                        attachments_by_mem
                            .iter()
                            .find(|(id, _)| *id == mem.id)
                            .and_then(|(_, atts)| {
                                Self::get_primary_multimodal_payload_from_inputs(atts)
                            })
                    })
                    .collect();
                let inputs: Vec<MultimodalInput> = texts
                    .iter()
                    .zip(&media_payloads)
                    .map(|(text, media)| match media.as_ref() {
                        Some((Some(img), _)) => {
                            MultimodalInput::with_image(text.as_str(), img.as_str())
                        }
                        Some((_, Some(aud))) => {
                            MultimodalInput::with_audio(text.as_str(), aud.as_str())
                        }
                        _ => MultimodalInput::text_only(text.as_str()),
                    })
                    .collect();
                embedder.embed_multimodal_batch(&inputs)?
            } else {
                embedder.embed_batch(&texts)?
            };
            anyhow::ensure!(
                vectors.len() == chunk.len(),
                "Embedding provider returned the wrong batch size"
            );
            for vector in vectors {
                validate_vector(&vector)?;
                precomputed_vectors.push(vector);
            }
        }

        // 2. Fast atomic SQLite write transaction (holding lock only for brief SQL execution)
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        check_identity(&tx, identity)?;
        let empty: bool = tx.query_row("SELECT NOT EXISTS(SELECT 1 FROM memories)", [], |r| {
            r.get(0)
        })?;
        if empty {
            tx.execute("DELETE FROM embedding_state", [])?;
        }
        let mut records = Vec::with_capacity(memories.len());
        for memory in memories {
            let written = write_record(&tx, memory, self.context.as_ref(), merge, |_| Ok(None))?;
            if let Some((_, att_inputs)) =
                attachments_by_mem.iter().find(|(id, _)| *id == memory.id)
            {
                for att in att_inputs {
                    write_attachment(&tx, &written.id, att)?;
                }
            }
            records.push(written);
        }
        // Later rows in one import may merge away an earlier survivor. Resolve all
        // returned records to their final survivor before embedding the final cards.
        for record in &mut records {
            let exact = tx.query_row("SELECT id, category, title, content, tags, confidence, status, provenance, created_at, updated_at, expired_at, context_json FROM memories WHERE id=?1", [&record.id], row_to_memory).optional()?;
            let mut resolved = match exact {
                Some(current) => current,
                None if merge && record.status == MemoryStatus::Active => tx.query_row("SELECT id, category, title, content, tags, confidence, status, provenance, created_at, updated_at, expired_at, context_json FROM memories WHERE status='active' AND category=?1 AND dedup_key=?2 ORDER BY created_at ASC, id ASC LIMIT 1", params![record.category.as_str(), duplicate_key_for_record(record)], row_to_memory)?,
                None => anyhow::bail!("An imported record unexpectedly disappeared"),
            };
            resolved.attachments = load_attachments_for_id(&tx, &resolved.id)?;
            resolved.entities = load_entities_for_id(&tx, &resolved.id)?;
            *record = resolved;
        }

        let mut unique = std::collections::BTreeMap::new();
        for record in &records {
            unique.insert(record.id.clone(), record.clone());
        }
        let final_records: Vec<_> = unique.into_values().collect();

        let precomputed_map: std::collections::HashMap<String, (String, Vec<f32>)> = memories
            .iter()
            .zip(precomputed_vectors)
            .map(|(m, v)| (m.id.clone(), (m.to_card_text(), v)))
            .collect();

        for batch in final_records.chunks(32) {
            let mut batch_vectors: Vec<Option<Vec<f32>>> = Vec::with_capacity(batch.len());
            let mut need_embed_indices = Vec::new();
            let mut need_embed_records = Vec::new();

            for (idx, rec) in batch.iter().enumerate() {
                let card_text = rec.to_card_text();
                if let Some((orig_text, v)) = precomputed_map.get(&rec.id) {
                    if *orig_text == card_text {
                        batch_vectors.push(Some(v.clone()));
                        continue;
                    }
                }
                batch_vectors.push(None);
                need_embed_indices.push(idx);
                need_embed_records.push(rec);
            }

            if !need_embed_records.is_empty() {
                let texts: Vec<_> = need_embed_records
                    .iter()
                    .map(|r| r.to_card_text())
                    .collect();
                let vectors = if embedder.supports_multimodal() {
                    let mut media_payloads = Vec::with_capacity(need_embed_records.len());
                    for rec in &need_embed_records {
                        let media = if !rec.attachments.is_empty() {
                            load_primary_multimodal_payload(&tx, &rec.id)?
                        } else {
                            None
                        };
                        media_payloads.push(media);
                    }
                    let inputs: Vec<MultimodalInput> = texts
                        .iter()
                        .zip(&media_payloads)
                        .map(|(text, media)| match media.as_ref() {
                            Some((Some(img), _)) => MultimodalInput::with_image(text, img.as_str()),
                            Some((_, Some(aud))) => MultimodalInput::with_audio(text, aud.as_str()),
                            _ => MultimodalInput::text_only(text),
                        })
                        .collect();
                    embedder.embed_multimodal_batch(&inputs)?
                } else {
                    embedder.embed_batch(&texts)?
                };
                anyhow::ensure!(
                    vectors.len() == need_embed_records.len(),
                    "Embedding provider returned the wrong batch size"
                );
                for (idx, vec) in need_embed_indices.into_iter().zip(vectors) {
                    validate_vector(&vec)?;
                    batch_vectors[idx] = Some(vec);
                }
            }

            for (memory, vector_opt) in batch.iter().zip(batch_vectors) {
                let vector = vector_opt.expect("Vector must be present");
                bind_identity(&tx, identity, vector.len())?;
                tx.execute(
                    "INSERT INTO memory_vectors VALUES (?1, ?2, ?3)
                     ON CONFLICT(id) DO UPDATE SET embedding=excluded.embedding, dims=excluded.dims",
                    params![memory.id, serialize_f32_slice(&vector), vector.len() as i64],
                )?;
            }
        }
        tx.commit()?;
        Ok(records)
    }

    /// Snapshot memory rows and a monotonic revision together for optimistic index migration.
    pub fn index_snapshot(&self) -> Result<(i64, Vec<MemoryRecord>)> {
        let conn = self.lock_conn()?;
        let tx = conn.unchecked_transaction()?;
        let revision = tx.query_row("SELECT revision FROM storage_revision", [], |r| r.get(0))?;
        let records = all_records(&tx)?;
        tx.commit()?;
        Ok((revision, records))
    }

    pub fn replace_index(
        &self,
        revision: i64,
        identity: &str,
        vectors: &[(String, Vec<f32>)],
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current: i64 =
            tx.query_row("SELECT revision FROM storage_revision", [], |r| r.get(0))?;
        anyhow::ensure!(
            revision == current,
            "Memories changed during migration; old index preserved. Retry reindex."
        );
        let ids: std::collections::HashSet<String> =
            all_records(&tx)?.into_iter().map(|m| m.id).collect();
        let supplied: std::collections::HashSet<String> =
            vectors.iter().map(|(id, _)| id.clone()).collect();
        anyhow::ensure!(
            ids == supplied && ids.len() == vectors.len(),
            "Migration must cover every memory exactly once"
        );
        tx.execute("DELETE FROM memory_vectors", [])?;
        tx.execute("DELETE FROM embedding_state", [])?;
        for (id, vector) in vectors {
            validate_vector(vector)?;
            bind_identity(&tx, identity, vector.len())?;
            tx.execute(
                "INSERT INTO memory_vectors VALUES (?1, ?2, ?3)",
                params![id, serialize_f32_slice(vector), vector.len() as i64],
            )?;
        }
        // Empty databases will bind their dimensions on the first write.
        tx.execute("UPDATE storage_revision SET revision=revision+1", [])?;
        tx.commit()?;
        Ok(())
    }

    pub fn deduplicate_and_merge(&self) -> Result<usize> {
        self.deduplicate_with(None)
    }

    pub fn deduplicate_indexed(
        &self,
        embedder: &dyn EmbeddingProvider,
        identity: &str,
    ) -> Result<usize> {
        self.deduplicate_with(Some((embedder, identity)))
    }

    fn deduplicate_with(&self, indexed: Option<(&dyn EmbeddingProvider, &str)>) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some((_, identity)) = indexed {
            check_identity(&tx, identity)?;
        }
        let records = all_records(&tx)?;
        let mut groups: std::collections::BTreeMap<(String, String), Vec<MemoryRecord>> =
            std::collections::BTreeMap::new();
        for record in records
            .into_iter()
            .filter(|m| m.status == MemoryStatus::Active)
        {
            groups
                .entry((
                    record.category.as_str().into(),
                    duplicate_key_for_record(&record),
                ))
                .or_default()
                .push(record);
        }
        let mut removed = 0;
        for records in groups.into_values().filter(|g| g.len() > 1) {
            let primary = &records[0]; // all_records orders oldest first, with a stable ID tie-break.
            write_record(&tx, primary, self.context.as_ref(), true, |merged| {
                if let Some((embedder, identity)) = indexed {
                    let v = embedder.embed(&merged.to_card_text())?;
                    validate_vector(&v)?;
                    bind_identity(&tx, identity, v.len())?;
                    Ok(Some(v))
                } else {
                    Ok(None)
                }
            })?;
            removed += records.len() - 1;
        }
        if removed > 0 && indexed.is_none() {
            tx.execute("DELETE FROM embedding_state", [])?;
        }
        tx.commit()?;
        Ok(removed)
    }

    pub fn expire_due_memories(&self) -> Result<usize> {
        let conn = self.lock_conn()?;
        expire_due_conn(&conn)
    }

    pub fn get_memory(&self, id: &str) -> Result<Option<MemoryRecord>> {
        let conn = self.lock_conn()?;
        let _ = expire_due_conn(&conn);
        let Some(id) = resolve_id(&conn, id)? else {
            return Ok(None);
        };
        let mut opt = conn
            .query_row(
                "SELECT id, category, title, content, tags, confidence, status, provenance, created_at, updated_at, expired_at, context_json FROM memories WHERE id=?1",
                [id],
                row_to_memory,
            )
            .optional()?;
        if let Some(ref mut rec) = opt {
            rec.attachments = load_attachments_for_id(&conn, &rec.id)?;
            rec.entities = load_entities_for_id(&conn, &rec.id)?;
        }
        Ok(opt)
    }

    pub fn get_memories_exact(
        &self,
        ids: &[String],
    ) -> Result<std::collections::HashMap<String, MemoryRecord>> {
        let conn = self.lock_conn()?;
        let _ = expire_due_conn(&conn);
        let mut records = std::collections::HashMap::new();
        let has_atts: bool = conn
            .query_row("SELECT EXISTS(SELECT 1 FROM memory_attachments)", [], |r| {
                r.get(0)
            })
            .unwrap_or(false);
        for chunk in ids.chunks(400) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!("SELECT id, category, title, content, tags, confidence, status, provenance, created_at, updated_at, expired_at, context_json FROM memories WHERE id IN ({})", placeholders);
            let mut stmt = conn.prepare(&sql)?;
            for row in stmt.query_map(rusqlite::params_from_iter(chunk), row_to_memory)? {
                let mut record = row?;
                if has_atts {
                    record.attachments = load_attachments_for_id(&conn, &record.id)?;
                }
                record.entities = load_entities_for_id(&conn, &record.id)?;
                records.insert(record.id.clone(), record);
            }
        }
        Ok(records)
    }

    pub fn get_memory_by_id_or_title(&self, term: &str) -> Result<Option<MemoryRecord>> {
        let conn = self.lock_conn()?;
        let _ = expire_due_conn(&conn);
        let Some(id) = resolve_id_or_title(&conn, term)? else {
            return Ok(None);
        };
        let mut opt = conn
            .query_row(
                "SELECT id, category, title, content, tags, confidence, status, provenance, created_at, updated_at, expired_at, context_json FROM memories WHERE id=?1",
                [id],
                row_to_memory,
            )
            .optional()?;
        if let Some(ref mut rec) = opt {
            rec.attachments = load_attachments_for_id(&conn, &rec.id)?;
            rec.entities = load_entities_for_id(&conn, &rec.id)?;
        }
        Ok(opt)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_memory(
        &self,
        term: &str,
        new_content: Option<&str>,
        new_title: Option<&str>,
        new_category: Option<MemoryType>,
        new_tags: Option<&[String]>,
        new_confidence: Option<f32>,
        embedder: Option<&dyn EmbeddingProvider>,
        identity: Option<&str>,
    ) -> Result<MemoryRecord> {
        self.update_memory_full(
            term,
            new_content,
            new_title,
            new_category,
            new_tags,
            &[],
            &[],
            new_confidence,
            None,
            None,
            None,
            &[],
            embedder,
            identity,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_memory_full(
        &self,
        term: &str,
        new_content: Option<&str>,
        new_title: Option<&str>,
        new_category: Option<MemoryType>,
        replace_tags: Option<&[String]>,
        add_tags: &[String],
        remove_tags: &[String],
        new_confidence: Option<f32>,
        new_provenance: Option<&str>,
        new_expired_at: Option<Option<DateTime<Utc>>>,
        new_entities: Option<&[EntityRecord]>,
        new_attachments: &[AttachmentInput],
        embedder: Option<&dyn EmbeddingProvider>,
        identity: Option<&str>,
    ) -> Result<MemoryRecord> {
        let mut conn = self.lock_conn()?;
        let _ = expire_due_conn(&conn);
        let id = resolve_id_or_title(&conn, term)?
            .with_context(|| format!("Memory '{}' not found", term))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(identity) = identity {
            check_identity(&tx, identity)?;
        }
        let mut record = tx.query_row(
            "SELECT id, category, title, content, tags, confidence, status, provenance, created_at, updated_at, expired_at, context_json FROM memories WHERE id=?1",
            [&id],
            row_to_memory,
        )?;
        record.attachments = load_attachments_for_id(&tx, &id)?;
        record.entities = load_entities_for_id(&tx, &id)?;

        let mut changed_card = false;
        if let Some(c) = new_content {
            let trimmed = c.trim();
            anyhow::ensure!(!trimmed.is_empty(), "Memory content cannot be blank");
            if record.content != trimmed {
                record.content = trimmed.to_string();
                changed_card = true;
            }
        }
        if let Some(t) = new_title {
            let trimmed = t.trim();
            anyhow::ensure!(!trimmed.is_empty(), "Memory title cannot be blank");
            if record.title != trimmed {
                record.title = trimmed.to_string();
                changed_card = true;
            }
        }
        if let Some(cat) = new_category {
            if record.category != cat {
                record.category = cat;
                changed_card = true;
            }
        }

        let old_tags = record.tags.clone();
        if let Some(tags) = replace_tags {
            let mut clean_tags = Vec::new();
            for s in tags {
                let t = s.trim();
                if !t.is_empty()
                    && !clean_tags
                        .iter()
                        .any(|ex: &String| ex.eq_ignore_ascii_case(t))
                {
                    clean_tags.push(t.to_string());
                }
            }
            record.tags = clean_tags;
        }
        for s in add_tags {
            let t = s.trim();
            if !t.is_empty() && !record.tags.iter().any(|ex| ex.eq_ignore_ascii_case(t)) {
                record.tags.push(t.to_string());
            }
        }
        if !remove_tags.is_empty() {
            record.tags.retain(|ex| {
                !remove_tags
                    .iter()
                    .any(|rm| !rm.trim().is_empty() && ex.eq_ignore_ascii_case(rm.trim()))
            });
        }
        if record.tags != old_tags {
            changed_card = true;
        }

        if let Some(conf) = new_confidence {
            anyhow::ensure!(
                conf.is_finite() && (0.0..=1.0).contains(&conf),
                "Confidence must be between 0.0 and 1.0"
            );
            record.confidence = conf;
        }
        if let Some(prov) = new_provenance {
            let trimmed = prov.trim();
            anyhow::ensure!(!trimmed.is_empty(), "Provenance cannot be blank");
            record.provenance = trimmed.to_string();
        }
        if let Some(exp_opt) = new_expired_at {
            record.expired_at = exp_opt;
        }

        for att in new_attachments {
            if !record
                .attachments
                .iter()
                .any(|existing| existing.sha256 == att.metadata.sha256)
            {
                write_attachment(&tx, &record.id, att)?;
                changed_card = true;
            }
        }
        if !new_attachments.is_empty() {
            record.attachments = load_attachments_for_id(&tx, &record.id)?;
        }

        if let Some(ents) = new_entities {
            tx.execute(
                "DELETE FROM memory_entities WHERE memory_id=?1",
                [&record.id],
            )?;
            let now_str = Utc::now().to_rfc3339();
            let mut seen_ent = std::collections::HashSet::new();
            for ent in ents {
                let n = ent.name.trim().to_lowercase();
                let v = ent.val.trim().to_string();
                if !n.is_empty() && !v.is_empty() && seen_ent.insert((n.clone(), v.clone())) {
                    tx.execute(
                        "INSERT INTO memory_entities (memory_id, entity_name, entity_val, created_at) VALUES (?1, ?2, ?3, ?4)",
                        params![record.id, n, v, now_str],
                    )?;
                }
            }
            record.entities = load_entities_for_id(&tx, &record.id)?;
            changed_card = true;
        }

        record.updated_at = Utc::now();
        let final_dedup_key = duplicate_key_for_record(&record);

        tx.execute(
            "UPDATE memories SET category=?1, title=?2, content=?3, tags=?4, confidence=?5, provenance=?6, expired_at=?7, updated_at=?8, dedup_key=?9 WHERE id=?10",
            params![
                record.category.as_str(),
                record.title,
                record.content,
                serde_json::to_string(&record.tags)?,
                record.confidence,
                record.provenance,
                record.expired_at.map(|t| t.to_rfc3339()),
                record.updated_at.to_rfc3339(),
                final_dedup_key,
                record.id,
            ],
        )?;

        if changed_card {
            if let Some(embedder) = embedder {
                let card_text = record.to_card_text();
                let vector = if embedder.supports_multimodal() {
                    match load_primary_multimodal_payload(&tx, &record.id)? {
                        Some((Some(img), _)) => embedder.embed_multimodal(
                            &MultimodalInput::with_image(&card_text, img.as_str()),
                        )?,
                        Some((_, Some(aud))) => embedder.embed_multimodal(
                            &MultimodalInput::with_audio(&card_text, aud.as_str()),
                        )?,
                        _ => embedder.embed(&card_text)?,
                    }
                } else {
                    embedder.embed(&card_text)?
                };
                validate_vector(&vector)?;
                if let Some(identity) = identity {
                    bind_identity(&tx, identity, vector.len())?;
                }
                tx.execute("DELETE FROM memory_vectors WHERE id=?1", [&record.id])?;
                tx.execute(
                    "INSERT INTO memory_vectors VALUES (?1,?2,?3)",
                    params![record.id, serialize_f32_slice(&vector), vector.len() as i64],
                )?;
            }
        }

        tx.commit()?;
        Ok(record)
    }

    pub fn list_all_entities(&self, name_filter: Option<&str>) -> Result<Vec<EntitySummary>> {
        let conn = self.lock_conn()?;
        let _ = expire_due_conn(&conn);
        let filter_norm = name_filter
            .map(|n| n.trim().to_lowercase())
            .filter(|n| !n.is_empty());
        let rows = if let Some(ref nf) = filter_norm {
            let mut stmt = conn.prepare(
                "SELECT e.entity_name, e.entity_val, COUNT(*) as cnt
                 FROM memory_entities e
                 INNER JOIN memories m ON m.id = e.memory_id
                 WHERE m.status = 'active' AND e.entity_name = ?1
                 GROUP BY e.entity_name, e.entity_val
                 ORDER BY cnt DESC, e.entity_name ASC, e.entity_val ASC",
            )?;
            let collected = stmt
                .query_map([nf], |r| {
                    Ok(EntitySummary {
                        name: r.get(0)?,
                        val: r.get(1)?,
                        count: r.get::<_, i64>(2)?.max(0) as usize,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            collected
        } else {
            let mut stmt = conn.prepare(
                "SELECT e.entity_name, e.entity_val, COUNT(*) as cnt
                 FROM memory_entities e
                 INNER JOIN memories m ON m.id = e.memory_id
                 WHERE m.status = 'active'
                 GROUP BY e.entity_name, e.entity_val
                 ORDER BY cnt DESC, e.entity_name ASC, e.entity_val ASC",
            )?;
            let collected = stmt
                .query_map([], |r| {
                    Ok(EntitySummary {
                        name: r.get(0)?,
                        val: r.get(1)?,
                        count: r.get::<_, i64>(2)?.max(0) as usize,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            collected
        };
        Ok(rows)
    }

    pub fn get_all_tags(&self) -> Result<Vec<(String, usize)>> {
        let conn = self.lock_conn()?;
        let _ = expire_due_conn(&conn);
        let mut stmt = conn.prepare("SELECT tags FROM memories WHERE status = 'active'")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut counts: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        for tags_str in rows.flatten() {
            let parsed_tags: Vec<String> = if tags_str.trim().starts_with('[') {
                serde_json::from_str(&tags_str).unwrap_or_default()
            } else {
                tags_str
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            };
            for tag in parsed_tags {
                let clean = tag.trim().to_lowercase();
                if !clean.is_empty() {
                    *counts.entry(clean).or_insert(0) += 1;
                }
            }
        }
        let mut result: Vec<(String, usize)> = counts.into_iter().collect();
        result.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(result)
    }

    /// Recovery must include archived/deleted titles and reject ambiguous matches.
    pub fn get_memory_for_restore(&self, term: &str) -> Result<Option<MemoryRecord>> {
        let id = {
            let conn = self.lock_conn()?;
            let clean = term.trim();
            if clean.is_empty() {
                return Ok(None);
            }
            if let Some(id) = resolve_id(&conn, clean)? {
                Some(id)
            } else {
                // Prefer soft-deleted (`expired`) candidates so an existing active duplicate
                // does not block restoring a uniquely identifiable deleted record.
                let mut expired_stmt = conn.prepare(
                    "SELECT id FROM memories WHERE LOWER(title)=LOWER(?1) AND status='expired' ORDER BY id LIMIT 2",
                )?;
                let expired_ids = expired_stmt
                    .query_map([clean], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                anyhow::ensure!(
                    expired_ids.len() <= 1,
                    "Multiple memories have this title. Restore using an exact memory ID from 'lmem list --status expired'."
                );
                if let Some(expired_id) = expired_ids.into_iter().next() {
                    Some(expired_id)
                } else {
                    let mut active_stmt = conn.prepare(
                        "SELECT id FROM memories WHERE LOWER(title)=LOWER(?1) AND status='active' ORDER BY id LIMIT 2",
                    )?;
                    let active_ids = active_stmt
                        .query_map([clean], |row| row.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    anyhow::ensure!(
                        active_ids.len() <= 1,
                        "Multiple memories have this title. Restore using an exact memory ID from 'lmem list --status expired'."
                    );
                    active_ids.into_iter().next()
                }
            }
        };
        id.map(|id| self.get_memory(&id))
            .transpose()
            .map(Option::flatten)
    }

    pub fn find_by_entity(&self, name: &str, val: Option<&str>) -> Result<Vec<MemoryRecord>> {
        let conn = self.lock_conn()?;
        let _ = expire_due_conn(&conn);
        let name_lower = name.trim().to_lowercase();
        let mut records = if let Some(v) = val {
            let mut stmt = conn.prepare(
                "SELECT m.id, m.category, m.title, m.content, m.tags, m.confidence, m.status, m.provenance, m.created_at, m.updated_at, m.expired_at, m.context_json
                 FROM memories m
                 INNER JOIN memory_entities e ON m.id = e.memory_id
                 WHERE e.entity_name = ?1 AND e.entity_val = ?2 AND m.status = 'active'
                 ORDER BY m.updated_at DESC",
            )?;
            let rows = stmt.query_map(params![name_lower, v.trim()], row_to_memory)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            let mut stmt = conn.prepare(
                "SELECT m.id, m.category, m.title, m.content, m.tags, m.confidence, m.status, m.provenance, m.created_at, m.updated_at, m.expired_at, m.context_json
                 FROM memories m
                 INNER JOIN memory_entities e ON m.id = e.memory_id
                 WHERE e.entity_name = ?1 AND m.status = 'active'
                 ORDER BY m.updated_at DESC",
            )?;
            let rows = stmt.query_map(params![name_lower], row_to_memory)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for rec in &mut records {
            rec.attachments = load_attachments_for_id(&conn, &rec.id)?;
            rec.entities = load_entities_for_id(&conn, &rec.id)?;
        }
        Ok(records)
    }

    pub fn find_existing_ids(&self, ids: &[String]) -> Result<Vec<String>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn()?;
        let mut conflicts = Vec::new();
        let mut stmt = conn.prepare("SELECT 1 FROM memories WHERE id=?1")?;
        for id in ids {
            if stmt.exists([id])? {
                conflicts.push(id.clone());
            }
        }
        Ok(conflicts)
    }

    /// Retrieve verified binary attachment payloads `(AttachmentMetadata, Vec<u8>)` for all attachments in vault
    pub fn all_attachments_data(&self) -> Result<Vec<(AttachmentMetadata, Vec<u8>)>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, memory_id, filename, mime_type, media_kind, size_bytes, sha256, dimensions, duration_secs, created_at, data
             FROM memory_attachments
             ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let meta = row_to_attachment_metadata(r)?;
            let data: Vec<u8> = r.get(10)?;
            Ok((meta, data))
        })?;
        let mut out = Vec::new();
        for item in rows {
            let (meta, data) = item?;
            let actual_sha = compute_sha256_hex(&data);
            anyhow::ensure!(
                actual_sha == meta.sha256 && data.len() as u64 == meta.size_bytes,
                "Attachment integrity verification failed for '{}' (expected sha256:{}, got sha256:{})",
                meta.filename,
                meta.sha256,
                actual_sha
            );
            out.push((meta, data));
        }
        Ok(out)
    }

    /// Retrieve primary multimodal payload (image base64 or audio base64) for memory embedding
    pub fn primary_multimodal_payload(
        &self,
        memory_id: &str,
    ) -> Result<Option<(Option<String>, Option<String>)>> {
        let conn = self.lock_conn()?;
        load_primary_multimodal_payload(&conn, memory_id)
    }

    /// Snapshot and defragment database into a standalone single SQLite file (flushing WAL)
    pub fn backup_to_file(&self, target_path: &Path) -> Result<()> {
        let conn = self.lock_conn()?;
        if target_path.exists() {
            let _ = std::fs::remove_file(target_path);
        }
        let target_str = target_path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Invalid target path: {}", target_path.display()))?;
        if conn
            .execute("VACUUM INTO ?1", rusqlite::params![target_str])
            .is_err()
        {
            let mut dst = rusqlite::Connection::open(target_path)?;
            let backup = rusqlite::backup::Backup::new(&conn, &mut dst)?;
            backup.run_to_completion(10_000, std::time::Duration::from_millis(0), None)?;
        }
        Ok(())
    }

    /// Restore and replace active database completely from an external SQLite file
    pub fn restore_from_db_file(&self, src_db_path: &Path) -> Result<()> {
        let src_conn = rusqlite::Connection::open_with_flags(
            src_db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        // Copy into a private staging connection first. Schema checks and migrations
        // must never run against the live vault until the candidate is usable.
        let mut staged_conn = Connection::open_in_memory()?;
        {
            let backup = rusqlite::backup::Backup::new(&src_conn, &mut staged_conn)?;
            backup.run_to_completion(10_000, std::time::Duration::from_millis(0), None)?;
        }
        let staged = Self {
            conn: Arc::new(Mutex::new(staged_conn)),
            path: PathBuf::from(":memory:"),
            context: None,
        };
        conn_settings(&staged)?;
        staged.migrate()?;
        let staged_conn = staged.conn.lock().unwrap();
        let integrity: String =
            staged_conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        anyhow::ensure!(
            integrity == "ok",
            "Restore integrity check failed: {integrity}"
        );
        let foreign_key_error = staged_conn
            .prepare("PRAGMA foreign_key_check")?
            .exists([])?;
        anyhow::ensure!(!foreign_key_error, "Restore contains invalid foreign keys");
        drop(staged_conn);

        let mut conn = self.lock_conn()?;
        let staged_conn = staged.conn.lock().unwrap();
        // SQLite's backup transaction publishes the validated snapshot atomically;
        // an interrupted/failed backup rolls back the destination transaction.
        let backup = rusqlite::backup::Backup::new(&staged_conn, &mut conn)?;
        backup.run_to_completion(10_000, std::time::Duration::from_millis(0), None)?;
        Ok(())
    }

    /// Merge records, vectors, attachments, and graph links from another SQLite storage instance
    pub fn merge_vault(&self, src: &Storage, replace: bool) -> Result<usize> {
        if Arc::ptr_eq(&self.conn, &src.conn) {
            return Ok(0);
        }

        let (mut conn, src_conn) =
            if (Arc::as_ptr(&self.conn) as usize) < (Arc::as_ptr(&src.conn) as usize) {
                let c = self.lock_conn()?;
                let sc = src.lock_conn()?;
                (c, sc)
            } else {
                let sc = src.lock_conn()?;
                let c = self.lock_conn()?;
                (c, sc)
            };
        let tx = conn.transaction()?;

        let mut stmt = src_conn.prepare(
            "SELECT id, category, title, content, tags, confidence, status, provenance, created_at, updated_at, expired_at, context_json, dedup_key FROM memories"
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, f64>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, Option<String>>(11)?,
                r.get::<_, String>(12)?,
            ))
        })?;

        let mut count = 0;
        // Child rows belong only to the source memories accepted by this merge.
        // An existing target ID is not permission to import source-owned children.
        let mut accepted_ids = std::collections::HashSet::new();
        for row in rows {
            let (
                id,
                category,
                title,
                content,
                tags,
                confidence,
                status,
                provenance,
                created_at,
                updated_at,
                expired_at,
                context_json,
                dedup_key,
            ) = row?;
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM memories WHERE id=?1)",
                [&id],
                |r| r.get(0),
            )?;
            if exists && !replace {
                continue;
            }
            if exists && replace {
                tx.execute("DELETE FROM memories WHERE id=?1", [&id])?;
            }
            tx.execute(
                "INSERT INTO memories (id, category, title, content, tags, confidence, status, provenance, created_at, updated_at, expired_at, context_json, dedup_key)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                rusqlite::params![
                    id, category, title, content, tags, confidence, status, provenance, created_at,
                    updated_at, expired_at, context_json, dedup_key
                ],
            )?;
            accepted_ids.insert(id);
            count += 1;
        }

        // Vectors
        let mut vec_stmt = src_conn.prepare("SELECT id, embedding, dims FROM memory_vectors")?;
        let vec_rows = vec_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Vec<u8>>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        let mut accepted_vectors = Vec::new();
        for row in vec_rows {
            let vector = row?;
            if accepted_ids.contains(&vector.0) {
                accepted_vectors.push(vector);
            }
        }

        if !accepted_vectors.is_empty() {
            let target_state: Option<(String, i64)> = tx
                .query_row(
                    "SELECT identity, dims FROM embedding_state WHERE singleton=1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let src_state: Option<(String, i64)> = src_conn
                .query_row(
                    "SELECT identity, dims FROM embedding_state WHERE singleton=1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;

            let target_vec_dims: Option<i64> = tx
                .query_row("SELECT dims FROM memory_vectors LIMIT 1", [], |r| r.get(0))
                .optional()?;
            let src_vec_dims = accepted_vectors.first().map(|v| v.2);

            let target_dims = target_state.as_ref().map(|s| s.1).or(target_vec_dims);
            let src_dims = src_state.as_ref().map(|s| s.1).or(src_vec_dims);

            if let (Some(td), Some(sd)) = (target_dims, src_dims) {
                anyhow::ensure!(
                    td == sd,
                    "Incompatible embedding dimensions: target has {} dims, source has {} dims",
                    td,
                    sd
                );
            }

            if let (Some(ts), Some(ss)) = (&target_state, &src_state) {
                anyhow::ensure!(
                    ts.0 == ss.0,
                    "Incompatible embedding models: target uses '{}', source uses '{}'",
                    ts.0,
                    ss.0
                );
            }

            let target_vec_count: i64 = tx
                .query_row("SELECT COUNT(*) FROM memory_vectors", [], |r| r.get(0))
                .unwrap_or(0);
            if target_vec_count == 0 && target_state.is_none() {
                if let Some((ref s_id, s_dims)) = src_state {
                    tx.execute(
                        "INSERT OR REPLACE INTO embedding_state (singleton, identity, dims) VALUES (1, ?1, ?2)",
                        params![s_id, s_dims],
                    )?;
                }
            } else if target_state.is_some() && src_state.is_none() {
                tx.execute("DELETE FROM embedding_state", [])?;
            }

            for (id, emb, dims) in accepted_vectors {
                if replace {
                    tx.execute(
                        "INSERT INTO memory_vectors (id, embedding, dims) VALUES (?1, ?2, ?3)
                         ON CONFLICT(id) DO UPDATE SET embedding=excluded.embedding, dims=excluded.dims",
                        rusqlite::params![id, emb, dims],
                    )?;
                } else {
                    tx.execute(
                        "INSERT OR IGNORE INTO memory_vectors (id, embedding, dims) VALUES (?1, ?2, ?3)",
                        rusqlite::params![id, emb, dims],
                    )?;
                }
            }
        }

        // Attachments
        let mut att_stmt = src_conn.prepare(
            "SELECT id, memory_id, filename, mime_type, media_kind, size_bytes, sha256, dimensions, duration_secs, data, created_at FROM memory_attachments"
        )?;
        let att_rows = att_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<f64>>(8)?,
                r.get::<_, Vec<u8>>(9)?,
                r.get::<_, String>(10)?,
            ))
        })?;
        for a in att_rows {
            let (
                id,
                memory_id,
                filename,
                mime_type,
                media_kind,
                size_bytes,
                sha256,
                dimensions,
                duration_secs,
                data,
                created_at,
            ) = a?;
            if accepted_ids.contains(&memory_id) {
                tx.execute(
                    "INSERT OR IGNORE INTO memory_attachments (id, memory_id, filename, mime_type, media_kind, size_bytes, sha256, dimensions, duration_secs, data, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    rusqlite::params![
                        id,
                        memory_id,
                        filename,
                        mime_type,
                        media_kind,
                        size_bytes,
                        sha256,
                        dimensions,
                        duration_secs,
                        data,
                        created_at
                    ],
                )?;
            }
        }

        // Entities
        let has_entities: bool = src_conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='memory_entities')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if has_entities {
            let mut ent_stmt = src_conn.prepare(
                "SELECT e.memory_id, e.entity_name, e.entity_val, e.created_at
                 FROM memory_entities e
                 INNER JOIN memories m ON e.memory_id = m.id
                 WHERE m.status = 'active'",
            )?;
            let ent_rows = ent_stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for e in ent_rows {
                let (memory_id, entity_name, entity_val, created_at) = e?;
                let mem_exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM memories WHERE id=?1 AND status='active')",
                    [&memory_id],
                    |r| r.get(0),
                )?;
                if accepted_ids.contains(&memory_id) && mem_exists {
                    let already_exists: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM memory_entities WHERE memory_id=?1 AND entity_name=?2 AND entity_val=?3)",
                        rusqlite::params![memory_id, entity_name, entity_val],
                        |r| r.get(0),
                    )?;
                    if !already_exists {
                        tx.execute(
                            "INSERT INTO memory_entities (memory_id, entity_name, entity_val, created_at) VALUES (?1, ?2, ?3, ?4)",
                            rusqlite::params![memory_id, entity_name, entity_val, created_at],
                        )?;
                    }
                }
            }
        }

        // Links
        let mut link_stmt = src_conn.prepare(
            "SELECT source_id, target_id, relation, weight, created_at FROM memory_links",
        )?;
        let link_rows = link_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, f64>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        for l in link_rows {
            let (s, t, rel, weight, created_at) = l?;
            if accepted_ids.contains(&s) && accepted_ids.contains(&t) {
                tx.execute(
                    "INSERT OR IGNORE INTO memory_links (source_id, target_id, relation, weight, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![s, t, rel, weight, created_at],
                )?;
            }
        }

        tx.commit()?;
        Ok(count)
    }

    /// Retrieve verified binary attachment payloads `(AttachmentMetadata, Vec<u8>)` for a memory
    pub fn get_memory_attachments_data(
        &self,
        memory_term: &str,
    ) -> Result<Vec<(AttachmentMetadata, Vec<u8>)>> {
        let conn = self.lock_conn()?;
        let id = resolve_id_or_title(&conn, memory_term)?
            .with_context(|| format!("Memory '{}' not found", memory_term))?;
        let mut stmt = conn.prepare(
            "SELECT id, memory_id, filename, mime_type, media_kind, size_bytes, sha256, dimensions, duration_secs, created_at, data
             FROM memory_attachments
             WHERE memory_id = ?1
             ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([&id], |r| {
            let meta = row_to_attachment_metadata(r)?;
            let data: Vec<u8> = r.get(10)?;
            Ok((meta, data))
        })?;
        let mut out = Vec::new();
        for item in rows {
            let (meta, data) = item?;
            let actual_sha = compute_sha256_hex(&data);
            anyhow::ensure!(
                actual_sha == meta.sha256 && data.len() as u64 == meta.size_bytes,
                "Attachment integrity verification failed for '{}' (expected sha256:{}, got sha256:{})",
                meta.filename,
                meta.sha256,
                actual_sha
            );
            out.push((meta, data));
        }
        Ok(out)
    }

    /// Export all attachments of a memory to a target directory or file path on disk (verifying SHA-256 integrity)
    pub fn save_attachments_to(&self, memory_term: &str, target: &Path) -> Result<Vec<PathBuf>> {
        self.save_memories_attachments_to(&[memory_term.to_string()], target)
    }

    /// Export all attachments across one or more memories to a target directory or file path on disk (verifying SHA-256 integrity)
    pub fn save_memories_attachments_to(
        &self,
        memory_terms: &[String],
        target: &Path,
    ) -> Result<Vec<PathBuf>> {
        let mut items = Vec::new();
        for term in memory_terms {
            let mut mem_items = self.get_memory_attachments_data(term)?;
            items.append(&mut mem_items);
        }
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let mut written_paths = Vec::new();
        let treat_as_dir = target.is_dir()
            || target
                .to_string_lossy()
                .ends_with(std::path::MAIN_SEPARATOR)
            || target.to_string_lossy().ends_with('/')
            || target.extension().is_none();

        if treat_as_dir {
            std::fs::create_dir_all(target)
                .with_context(|| format!("Failed to create directory {}", target.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o700));
            }
            let mut used_in_batch = std::collections::HashSet::new();
            let _ = target;
            for (idx, (meta, data)) in items.iter().enumerate() {
                let safe_filename = Path::new(&meta.filename)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| {
                        !s.is_empty() && !s.contains("..") && !s.contains('/') && !s.contains('\\')
                    })
                    .unwrap_or("attachment.bin");
                let mut file_path = target.join(safe_filename);
                anyhow::ensure!(
                    file_path.starts_with(target)
                        || file_path.parent().map(|p| p == target).unwrap_or(false),
                    "Refusing to write attachment outside target directory: {}",
                    file_path.display()
                );
                let mut already_verified_on_disk = false;

                if file_path.exists() && !used_in_batch.contains(&file_path) {
                    if let Ok(existing_bytes) = std::fs::read(&file_path) {
                        if existing_bytes.len() as u64 == meta.size_bytes
                            && compute_sha256_hex(&existing_bytes) == meta.sha256
                        {
                            already_verified_on_disk = true;
                        }
                    }
                }

                if !already_verified_on_disk
                    && (used_in_batch.contains(&file_path) || file_path.exists())
                {
                    let stem = Path::new(safe_filename)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("attachment");
                    let ext = Path::new(safe_filename)
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("");
                    let short_sha = &meta.sha256[..meta.sha256.len().min(8)];
                    file_path = if ext.is_empty() {
                        target.join(format!("{}_{}_{}", stem, idx + 1, short_sha))
                    } else {
                        target.join(format!("{}_{}_{}.{}", stem, idx + 1, short_sha, ext))
                    };
                }

                if !already_verified_on_disk {
                    std::fs::write(&file_path, data)
                        .with_context(|| format!("Failed to write {}", file_path.display()))?;
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(
                        &file_path,
                        std::fs::Permissions::from_mode(0o600),
                    );
                }
                used_in_batch.insert(file_path.clone());
                written_paths.push(file_path);
            }
        } else {
            let parent = target
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            std::fs::create_dir_all(parent)?;
            let base_stem = target
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("attachment");
            let base_ext = target.extension().and_then(|e| e.to_str()).unwrap_or("");

            for (idx, (meta, data)) in items.iter().enumerate() {
                let file_path = if idx == 0 {
                    target.to_path_buf()
                } else {
                    let short_sha = &meta.sha256[..meta.sha256.len().min(8)];
                    if base_ext.is_empty() {
                        parent.join(format!("{}_{}_{}", base_stem, idx + 1, short_sha))
                    } else {
                        parent.join(format!(
                            "{}_{}_{}.{}",
                            base_stem,
                            idx + 1,
                            short_sha,
                            base_ext
                        ))
                    }
                };
                std::fs::write(&file_path, data)
                    .with_context(|| format!("Failed to write {}", file_path.display()))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(
                        &file_path,
                        std::fs::Permissions::from_mode(0o600),
                    );
                }
                written_paths.push(file_path);
            }
        }
        Ok(written_paths)
    }

    /// Copy attachment rows from `from_memory_id` to `to_memory_id` (deduplicated by `sha256` per memory)
    pub fn copy_attachments_between_memories(
        &self,
        from_memory_id: &str,
        to_memory_id: &str,
    ) -> Result<usize> {
        if from_memory_id == to_memory_id {
            return Ok(0);
        }
        let conn = self.lock_conn()?;
        let rows = conn.execute(
            "INSERT OR IGNORE INTO memory_attachments (id, memory_id, filename, mime_type, media_kind, size_bytes, sha256, dimensions, duration_secs, data, created_at)
             SELECT lower(hex(randomblob(16))), ?1, filename, mime_type, media_kind, size_bytes, sha256, dimensions, duration_secs, data, created_at
             FROM memory_attachments
             WHERE memory_id = ?2",
            params![to_memory_id, from_memory_id],
        )?;
        Ok(rows)
    }

    /// Copy directional graph links from `from_memory_id` to `to_memory_id` (excluding self-loops)
    pub fn copy_links_between_memories(
        &self,
        from_memory_id: &str,
        to_memory_id: &str,
    ) -> Result<usize> {
        if from_memory_id == to_memory_id {
            return Ok(0);
        }
        let conn = self.lock_conn()?;
        let out_rows = conn.execute(
            "INSERT OR IGNORE INTO memory_links (source_id, target_id, relation, weight, created_at)
             SELECT ?1, target_id, relation, weight, created_at
             FROM memory_links
             WHERE source_id = ?2 AND target_id != ?1",
            params![to_memory_id, from_memory_id],
        )?;
        let in_rows = conn.execute(
            "INSERT OR IGNORE INTO memory_links (source_id, target_id, relation, weight, created_at)
             SELECT source_id, ?1, relation, weight, created_at
             FROM memory_links
             WHERE target_id = ?2 AND source_id != ?1",
            params![to_memory_id, from_memory_id],
        )?;
        Ok(out_rows + in_rows)
    }

    /// Retrieve all knowledge graph links in the database for backup/export
    pub fn all_links(&self) -> Result<Vec<MemoryLink>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT source_id, target_id, relation, weight, created_at
             FROM memory_links
             ORDER BY created_at ASC, source_id ASC, target_id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let created_at_str: String = r.get(4)?;
            let created_at = DateTime::parse_from_rfc3339(&created_at_str)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            Ok(MemoryLink {
                source_id: r.get(0)?,
                target_id: r.get(1)?,
                relation: r.get(2)?,
                weight: r.get::<_, f64>(3)? as f32,
                created_at,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Restore a batch of knowledge graph links (resolving IDs/titles if needed and skipping missing endpoints)
    pub fn restore_links(&self, links: &[MemoryLink]) -> Result<usize> {
        if links.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut count = 0;
        for link in links {
            let src = resolve_id_or_title(&tx, &link.source_id)?;
            let dst = resolve_id_or_title(&tx, &link.target_id)?;
            if let (Some(s), Some(d)) = (src, dst) {
                if s != d {
                    let rel = if link.relation.trim().is_empty() {
                        "relates_to"
                    } else {
                        link.relation.trim()
                    };
                    let w = link.weight.clamp(0.01, 10.0);
                    count += tx.execute(
                        "INSERT INTO memory_links (source_id, target_id, relation, weight, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(source_id, target_id, relation) DO UPDATE SET weight=?4",
                        params![s, d, rel, w, link.created_at.to_rfc3339()],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(count)
    }

    /// Check whether any attachment row in the database still references a given SHA-256 digest
    pub fn is_attachment_sha_referenced(&self, sha256: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM memory_attachments WHERE sha256 = ?1)",
                [sha256],
                |r| r.get(0),
            )
            .unwrap_or(false);
        Ok(exists)
    }

    /// Find all memories referencing a given attachment SHA-256 digest: returns Vec<(memory_id, filename)>
    pub fn find_attachments_by_sha256(&self, sha256: &str) -> Result<Vec<(String, String)>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT memory_id, filename FROM memory_attachments WHERE sha256 = ?1 ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([sha256], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut results = Vec::new();
        for item in rows {
            results.push(item?);
        }
        Ok(results)
    }

    pub fn add_link(
        &self,
        source_term: &str,
        target_term: &str,
        relation: Option<&str>,
        weight: Option<f32>,
    ) -> Result<(String, String)> {
        let conn = self.lock_conn()?;
        let src = resolve_id_or_title(&conn, source_term)?
            .with_context(|| format!("Source memory '{}' not found", source_term))?;
        let dst = resolve_id_or_title(&conn, target_term)?
            .with_context(|| format!("Target memory '{}' not found", target_term))?;
        anyhow::ensure!(src != dst, "Cannot link a memory to itself");

        let rel = relation
            .map(|r| r.trim())
            .filter(|r| !r.is_empty())
            .unwrap_or("relates_to");
        let w = weight.unwrap_or(1.0).clamp(0.01, 10.0);
        let now = Utc::now().to_rfc3339();

        conn.execute(
            "INSERT INTO memory_links (source_id, target_id, relation, weight, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(source_id, target_id, relation) DO UPDATE SET weight=?4",
            params![src, dst, rel, w, now],
        )?;

        Ok((src, dst))
    }

    pub fn remove_link(
        &self,
        source_term: &str,
        target_term: &str,
        relation: Option<&str>,
    ) -> Result<bool> {
        let conn = self.lock_conn()?;
        let src = resolve_id_or_title(&conn, source_term)?
            .with_context(|| format!("Source memory '{}' not found", source_term))?;
        let dst = resolve_id_or_title(&conn, target_term)?
            .with_context(|| format!("Target memory '{}' not found", target_term))?;

        let rows = if let Some(rel) = relation.map(|r| r.trim()).filter(|r| !r.is_empty()) {
            conn.execute(
                "DELETE FROM memory_links WHERE source_id = ?1 AND target_id = ?2 AND relation = ?3",
                params![src, dst, rel],
            )?
        } else {
            conn.execute(
                "DELETE FROM memory_links WHERE (source_id = ?1 AND target_id = ?2) OR (source_id = ?2 AND target_id = ?1)",
                params![src, dst],
            )?
        };

        Ok(rows > 0)
    }

    pub fn get_links_for_memory(&self, memory_term: &str) -> Result<Vec<MemoryLink>> {
        let conn = self.lock_conn()?;
        let id = resolve_id_or_title(&conn, memory_term)?
            .with_context(|| format!("Memory '{}' not found", memory_term))?;
        let is_active: bool = conn
            .query_row(
                "SELECT status = 'active' FROM memories WHERE id = ?1",
                [&id],
                |r| r.get(0),
            )
            .unwrap_or(false);
        let sql = if is_active {
            "SELECT l.source_id, l.target_id, l.relation, l.weight, l.created_at
             FROM memory_links l
             JOIN memories s ON l.source_id = s.id
             JOIN memories t ON l.target_id = t.id
             WHERE (l.source_id = ?1 OR l.target_id = ?1)
               AND s.status = 'active' AND t.status = 'active'
             ORDER BY l.created_at DESC"
        } else {
            "SELECT source_id, target_id, relation, weight, created_at
             FROM memory_links
             WHERE source_id = ?1 OR target_id = ?1
             ORDER BY created_at DESC"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([id], |r| {
            let created_at_str: String = r.get(4)?;
            let created_at = DateTime::parse_from_rfc3339(&created_at_str)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            Ok(MemoryLink {
                source_id: r.get(0)?,
                target_id: r.get(1)?,
                relation: r.get(2)?,
                weight: r.get::<_, f64>(3)? as f32,
                created_at,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn traverse_multi_hop(
        &self,
        start_term: &str,
        max_hops: usize,
    ) -> Result<Vec<RelatedMemory>> {
        let conn = self.lock_conn()?;
        let _ = expire_due_conn(&conn);
        let Some(start_id) = resolve_id_or_title(&conn, start_term)? else {
            return Ok(Vec::new());
        };
        let start_active: bool = conn
            .query_row(
                "SELECT status = 'active' FROM memories WHERE id = ?1",
                [&start_id],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if !start_active {
            return Ok(Vec::new());
        }

        let max_hops = max_hops.clamp(1, 10);
        let mut visited = std::collections::HashSet::new();
        visited.insert(start_id.clone());

        // Queue: (node_id, current_hop, relation_path, cumulative_score)
        let mut queue = std::collections::VecDeque::new();
        queue.push_back((start_id, 0usize, Vec::<String>::new(), 1.0f32));

        let mut results = Vec::new();

        while let Some((curr_id, curr_hop, path, score)) = queue.pop_front() {
            if curr_hop >= max_hops {
                continue;
            }

            let mut stmt = conn.prepare(
                r#"
                SELECT m.id, l.relation, l.weight
                FROM memory_links l
                JOIN memories m ON l.target_id = m.id
                WHERE l.source_id = ?1 AND m.status = 'active'
                UNION ALL
                SELECT m.id, l.relation || ' (incoming)' as relation, l.weight
                FROM memory_links l
                JOIN memories m ON l.source_id = m.id
                WHERE l.target_id = ?1 AND m.status = 'active'
                "#,
            )?;

            let neighbors = stmt
                .query_map([&curr_id], |r| {
                    let neighbor_id: String = r.get(0)?;
                    let relation: String = r.get(1)?;
                    let weight: f64 = r.get(2)?;
                    Ok((neighbor_id, relation, weight as f32))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            for (neighbor_id, relation, weight) in neighbors {
                if visited.contains(&neighbor_id) {
                    continue;
                }
                visited.insert(neighbor_id.clone());

                let next_hop = curr_hop + 1;
                let mut next_path = path.clone();
                next_path.push(relation);
                let next_score = (score * weight) / (next_hop as f32);

                if let Some(mut mem) = conn
                    .query_row(
                        "SELECT id, category, title, content, tags, confidence, status, provenance, created_at, updated_at, expired_at, context_json FROM memories WHERE id=?1",
                        [&neighbor_id],
                        row_to_memory,
                    )
                    .optional()?
                {
                    mem.attachments = load_attachments_for_id(&conn, &mem.id)?;
                    mem.entities = load_entities_for_id(&conn, &mem.id)?;
                    results.push(RelatedMemory {
                        memory: mem,
                        distance: next_hop,
                        relation_path: next_path.clone(),
                        score: next_score,
                    });
                }

                if next_hop < max_hops {
                    queue.push_back((neighbor_id, next_hop, next_path, next_score));
                }
            }
        }

        results.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Ok(results)
    }

    pub fn get_graph_snapshot(
        &self,
        focus_term: Option<&str>,
        max_hops: Option<usize>,
    ) -> Result<GraphSnapshot> {
        let conn = self.lock_conn()?;
        let _ = expire_due_conn(&conn);

        let allowed_ids: Option<std::collections::HashSet<String>> = if let Some(focus) = focus_term
        {
            if let Some(start_id) = resolve_id_or_title(&conn, focus)? {
                let start_active: bool = conn
                    .query_row(
                        "SELECT status = 'active' FROM memories WHERE id = ?1",
                        [&start_id],
                        |r| r.get(0),
                    )
                    .unwrap_or(false);
                if !start_active {
                    return Ok(GraphSnapshot {
                        nodes: Vec::new(),
                        edges: Vec::new(),
                    });
                }
                let hops = max_hops.unwrap_or(2).clamp(1, 10);
                let mut set = std::collections::HashSet::new();
                set.insert(start_id.clone());
                let mut queue = std::collections::VecDeque::new();
                queue.push_back((start_id, 0usize));
                while let Some((curr, h)) = queue.pop_front() {
                    if h >= hops {
                        continue;
                    }
                    let mut stmt = conn.prepare(
                        r#"
                        SELECT l.target_id
                        FROM memory_links l
                        JOIN memories m ON m.id = l.target_id
                        WHERE l.source_id = ?1 AND m.status = 'active'
                        UNION
                        SELECT l.source_id
                        FROM memory_links l
                        JOIN memories m ON m.id = l.source_id
                        WHERE l.target_id = ?1 AND m.status = 'active'
                        "#,
                    )?;
                    let nbrs = stmt
                        .query_map([&curr], |r| r.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    for nbr in nbrs {
                        if set.insert(nbr.clone()) && h + 1 < hops {
                            queue.push_back((nbr, h + 1));
                        }
                    }
                }
                Some(set)
            } else {
                return Ok(GraphSnapshot {
                    nodes: Vec::new(),
                    edges: Vec::new(),
                });
            }
        } else {
            None
        };

        let mut stmt = conn.prepare(
            "SELECT id, title, category, tags, confidence, content FROM memories WHERE status = 'active'",
        )?;
        let mut nodes_map = std::collections::HashMap::new();
        let rows = stmt.query_map([], |r| {
            let id: String = r.get(0)?;
            let title: String = r.get(1)?;
            let category: String = r.get(2)?;
            let tags_str: String = r.get(3)?;
            let confidence: f64 = r.get(4)?;
            let content: String = r.get(5)?;
            let tags = parse_tags_column(&tags_str);
            let snippet = if content.chars().count() > 140 {
                format!("{}...", content.chars().take(140).collect::<String>())
            } else {
                content.clone()
            };
            Ok((
                id.clone(),
                GraphNode {
                    id,
                    label: if title.trim().is_empty() {
                        content.chars().take(30).collect()
                    } else {
                        title
                    },
                    category,
                    tags,
                    confidence: confidence as f32,
                    degree: 0,
                    snippet,
                },
            ))
        })?;

        for r in rows {
            let (id, node) = r?;
            if let Some(ref allowed) = allowed_ids {
                if !allowed.contains(&id) {
                    continue;
                }
            }
            nodes_map.insert(id, node);
        }

        let mut stmt =
            conn.prepare("SELECT source_id, target_id, relation, weight FROM memory_links")?;
        let mut edges = Vec::new();
        let edge_rows = stmt.query_map([], |r| {
            Ok(GraphEdge {
                source: r.get(0)?,
                target: r.get(1)?,
                relation: r.get(2)?,
                weight: r.get::<_, f64>(3)? as f32,
            })
        })?;

        for edge_res in edge_rows {
            let edge = edge_res?;
            if nodes_map.contains_key(&edge.source) && nodes_map.contains_key(&edge.target) {
                if let Some(src_node) = nodes_map.get_mut(&edge.source) {
                    src_node.degree += 1;
                }
                if let Some(dst_node) = nodes_map.get_mut(&edge.target) {
                    dst_node.degree += 1;
                }
                edges.push(edge);
            }
        }

        let nodes = nodes_map.into_values().collect();
        Ok(GraphSnapshot { nodes, edges })
    }

    pub fn auto_link_memory(&self, memory_id: &str, text: &str) -> Result<usize> {
        let conn = self.lock_conn()?;
        let Some(source_id) = resolve_id(&conn, memory_id)? else {
            return Ok(0);
        };

        let mut linked = 0;
        let wikilinks = extract_wikilinks(text);
        let now = Utc::now().to_rfc3339();

        for target in wikilinks {
            if let Some(target_id) = resolve_id_or_title(&conn, &target)? {
                if target_id != source_id {
                    let rows = conn.execute(
                        "INSERT OR IGNORE INTO memory_links (source_id, target_id, relation, weight, created_at)
                         VALUES (?1, ?2, 'references', 1.0, ?3)",
                        params![source_id, target_id, now],
                    )?;
                    linked += rows;
                }
            }
        }

        // Also check if any existing active memories have wikilinks pointing to this memory's title or id
        if let Some(title) = conn
            .query_row(
                "SELECT title FROM memories WHERE id = ?1",
                [&source_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            let clean_title = title.trim();
            if !clean_title.is_empty() {
                let pattern = format!("%[[{}]]%", clean_title);
                let mut stmt = conn.prepare(
                    "SELECT id FROM memories WHERE content LIKE ?1 AND status = 'active' AND id != ?2",
                )?;
                let backward_ids = stmt
                    .query_map(params![pattern, source_id], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;

                for back_id in backward_ids {
                    let rows = conn.execute(
                        "INSERT OR IGNORE INTO memory_links (source_id, target_id, relation, weight, created_at)
                         VALUES (?1, ?2, 'references', 1.0, ?3)",
                        params![back_id, source_id, now],
                    )?;
                    linked += rows;
                }
            }
        }

        Ok(linked)
    }

    pub fn autolink_vault(&self, min_similarity: f32) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let _ = expire_due_conn(&conn);
        let now = Utc::now().to_rfc3339();

        struct Candidate {
            id: String,
            title: String,
            content_lower: String,
            tags: Vec<String>,
        }

        let mut stmt =
            conn.prepare("SELECT id, title, content, tags FROM memories WHERE status = 'active'")?;
        let rows = stmt.query_map([], |r| {
            let id: String = r.get(0)?;
            let title: String = r.get(1)?;
            let content: String = r.get(2)?;
            let tags_str: String = r.get(3)?;
            Ok(Candidate {
                id,
                title: title.trim().to_string(),
                content_lower: content.to_lowercase(),
                tags: parse_tags_column(&tags_str),
            })
        })?;
        let candidates: Vec<Candidate> = rows.collect::<rusqlite::Result<_>>()?;

        let mut vec_stmt = conn.prepare(
            "SELECT v.id, v.embedding FROM memory_vectors v JOIN memories m ON v.id = m.id WHERE m.status = 'active'",
        )?;
        let mut vectors: std::collections::HashMap<String, Vec<f32>> =
            std::collections::HashMap::new();
        let vec_rows = vec_stmt.query_map([], |r| {
            let id: String = r.get(0)?;
            let blob: Vec<u8> = r.get(1)?;
            Ok((id, deserialize_f32_slice(&blob)))
        })?;
        for item in vec_rows {
            let (id, vec) = item?;
            vectors.insert(id, vec);
        }
        drop(stmt);
        drop(vec_stmt);

        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut insert_stmt = tx.prepare(
            "INSERT OR IGNORE INTO memory_links (source_id, target_id, relation, weight, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;

        let mut total_created = 0;

        const GENERIC_TITLES: &[&str] = &[
            "untitled", "note", "fact", "decision", "memory", "scratch", "test", "todo", "temp",
        ];
        const GENERIC_TAGS: &[&str] = &[
            "fact", "decision", "imported", "auto", "default", "quick", "general", "temp",
        ];

        // 1. Title mentions
        for b in &candidates {
            let b_title_clean = b.title.trim();
            if b_title_clean.chars().count() >= 4 {
                let b_title_lower = b_title_clean.to_lowercase();
                if !GENERIC_TITLES.contains(&b_title_lower.as_str()) {
                    for a in &candidates {
                        if a.id != b.id && a.content_lower.contains(&b_title_lower) {
                            if let Some(idx) = a.content_lower.find(&b_title_lower) {
                                let before_ok = if idx == 0 {
                                    true
                                } else {
                                    let prev = a.content_lower.as_bytes()[idx - 1] as char;
                                    !prev.is_alphanumeric()
                                };
                                let after_idx = idx + b_title_lower.len();
                                let after_ok = if after_idx >= a.content_lower.len() {
                                    true
                                } else {
                                    let next = a.content_lower.as_bytes()[after_idx] as char;
                                    !next.is_alphanumeric()
                                };
                                if before_ok && after_ok {
                                    total_created += insert_stmt
                                        .execute(params![&a.id, &b.id, "mentions", 1.0f32, &now])?;
                                }
                            }
                        }
                    }
                }
            }
        }

        // 2. Shared non-generic tags (>= 2)
        for i in 0..candidates.len() {
            let a = &candidates[i];
            let a_tags: std::collections::HashSet<String> = a
                .tags
                .iter()
                .map(|t| t.trim().to_lowercase())
                .filter(|t| !t.is_empty() && !GENERIC_TAGS.contains(&t.as_str()))
                .collect();
            if a_tags.is_empty() {
                continue;
            }

            for b in candidates.iter().skip(i + 1) {
                let shared_count = b
                    .tags
                    .iter()
                    .map(|t| t.trim().to_lowercase())
                    .filter(|t| a_tags.contains(t))
                    .count();

                if shared_count >= 2 {
                    total_created +=
                        insert_stmt.execute(params![&a.id, &b.id, "shared_topic", 0.8f32, &now])?;
                    total_created +=
                        insert_stmt.execute(params![&b.id, &a.id, "shared_topic", 0.8f32, &now])?;
                }
            }
        }

        // 3. Semantic vector cosine similarity (>= min_similarity)
        for i in 0..candidates.len() {
            let a_id = &candidates[i].id;
            let Some(a_vec) = vectors.get(a_id) else {
                continue;
            };

            for b in candidates.iter().skip(i + 1) {
                let b_id = &b.id;
                let Some(b_vec) = vectors.get(b_id) else {
                    continue;
                };

                let sim = cosine_similarity(a_vec, b_vec);
                if sim >= min_similarity {
                    let weight = ((sim * 100.0).round() / 100.0).clamp(0.1, 1.0);
                    total_created +=
                        insert_stmt.execute(params![a_id, b_id, "relates_to", weight, &now])?;
                    total_created +=
                        insert_stmt.execute(params![b_id, a_id, "relates_to", weight, &now])?;
                }
            }
        }

        drop(insert_stmt);
        tx.commit()?;
        Ok(total_created)
    }

    pub fn forget_memory(&self, term: &str, hard_delete: bool) -> Result<bool> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let id = if hard_delete {
            resolve_id_or_unique_title(&tx, term, true)?
        } else if let Some(active_id) = resolve_id_or_unique_title(&tx, term, false)? {
            Some(active_id)
        } else {
            // Soft-delete is idempotent on already-deleted records referenced by ID or unique title.
            resolve_id_or_unique_title(&tx, term, true)?
        };
        let Some(id) = id else {
            return Ok(false);
        };
        let handled = if hard_delete {
            tx.execute("DELETE FROM memories WHERE id=?1", [&id])? > 0
        } else {
            let status: Option<String> = tx
                .query_row("SELECT status FROM memories WHERE id=?1", [&id], |r| {
                    r.get(0)
                })
                .optional()?;
            match status.as_deref() {
                Some("active") => {
                    tx.execute(
                        "UPDATE memories SET status='expired', expired_at=?1, updated_at=?1 WHERE id=?2 AND status='active'",
                        params![Utc::now().to_rfc3339(), &id],
                    )? > 0
                }
                Some(_) => true,
                None => false,
            }
        };
        tx.commit()?;
        Ok(handled)
    }

    pub fn clear_all(&self, hard_delete: bool) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let rows = if hard_delete {
            let deleted = tx.execute("DELETE FROM memories", [])?;
            tx.execute("DELETE FROM embedding_state", [])?;
            deleted
        } else {
            tx.execute(
                "UPDATE memories SET status='expired', expired_at=?1, updated_at=?1 WHERE status='active'",
                params![Utc::now().to_rfc3339()],
            )?
        };
        tx.commit()?;
        Ok(rows)
    }

    pub fn count_memories(
        &self,
        category: Option<MemoryType>,
        status: Option<MemoryStatus>,
        as_of: Option<DateTime<Utc>>,
    ) -> Result<usize> {
        self.count_memories_filtered(category, status, as_of, None, None, None)
    }

    pub fn count_memories_filtered(
        &self,
        category: Option<MemoryType>,
        status: Option<MemoryStatus>,
        as_of: Option<DateTime<Utc>>,
        on_date: Option<NaiveDate>,
        media: Option<&str>,
        tag: Option<&str>,
    ) -> Result<usize> {
        let tags: Vec<String> = tag.map(|t| vec![t.to_string()]).unwrap_or_default();
        self.count_memories_filtered_full(
            category, status, as_of, on_date, media, &tags, None, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn count_memories_filtered_full(
        &self,
        category: Option<MemoryType>,
        status: Option<MemoryStatus>,
        as_of: Option<DateTime<Utc>>,
        on_date: Option<NaiveDate>,
        media: Option<&str>,
        tags: &[String],
        session_id: Option<&str>,
        entity: Option<&EntityFilter>,
    ) -> Result<usize> {
        let conn = self.lock_conn()?;
        let _ = expire_due_conn(&conn);
        let mut query = String::from("SELECT COUNT(*) FROM memories WHERE 1=1");
        let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        append_memory_filters_sql(
            &mut query,
            &mut params_vec,
            category,
            status,
            as_of,
            on_date,
            media,
            tags,
            session_id,
            entity,
        );

        let param_refs: Vec<&dyn rusqlite::ToSql> = params_vec.iter().map(|p| p.as_ref()).collect();
        let total: i64 = conn.query_row(&query, param_refs.as_slice(), |r| r.get(0))?;
        Ok(total as usize)
    }

    pub fn list_memories_paginated(
        &self,
        category: Option<MemoryType>,
        status: Option<MemoryStatus>,
        as_of: Option<DateTime<Utc>>,
        limit: usize,
        offset: usize,
    ) -> Result<PaginatedMemories> {
        self.list_memories_filtered(category, status, as_of, None, None, None, limit, offset)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn list_memories_filtered(
        &self,
        category: Option<MemoryType>,
        status: Option<MemoryStatus>,
        as_of: Option<DateTime<Utc>>,
        on_date: Option<NaiveDate>,
        media: Option<&str>,
        tag: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<PaginatedMemories> {
        let tags: Vec<String> = tag.map(|t| vec![t.to_string()]).unwrap_or_default();
        self.list_memories_filtered_full(
            category,
            status,
            as_of,
            on_date,
            media,
            &tags,
            None,
            None,
            ListSort::Newest,
            limit,
            offset,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn list_memories_filtered_full(
        &self,
        category: Option<MemoryType>,
        status: Option<MemoryStatus>,
        as_of: Option<DateTime<Utc>>,
        on_date: Option<NaiveDate>,
        media: Option<&str>,
        tags: &[String],
        session_id: Option<&str>,
        entity: Option<&EntityFilter>,
        sort: ListSort,
        limit: usize,
        offset: usize,
    ) -> Result<PaginatedMemories> {
        let total = self.count_memories_filtered_full(
            category, status, as_of, on_date, media, tags, session_id, entity,
        )?;

        let conn = self.lock_conn()?;
        let mut query = String::from(
            "SELECT id, category, title, content, tags, confidence, status, provenance, created_at, updated_at, expired_at, context_json FROM memories WHERE 1=1",
        );
        let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        append_memory_filters_sql(
            &mut query,
            &mut params_vec,
            category,
            status,
            as_of,
            on_date,
            media,
            tags,
            session_id,
            entity,
        );

        query.push(' ');
        query.push_str(sort.order_by_sql());

        if limit > 0 {
            params_vec.push(Box::new(limit as i64));
            query.push_str(&format!(" LIMIT ?{}", params_vec.len()));
            params_vec.push(Box::new(offset as i64));
            query.push_str(&format!(" OFFSET ?{}", params_vec.len()));
        } else if offset > 0 {
            params_vec.push(Box::new(-1i64));
            query.push_str(&format!(" LIMIT ?{}", params_vec.len()));
            params_vec.push(Box::new(offset as i64));
            query.push_str(&format!(" OFFSET ?{}", params_vec.len()));
        }

        let mut stmt = conn.prepare(&query)?;
        let param_refs: Vec<&dyn rusqlite::ToSql> = params_vec.iter().map(|p| p.as_ref()).collect();
        let rows = stmt.query_map(param_refs.as_slice(), row_to_memory)?;

        let mut items = Vec::new();
        for r in rows {
            items.push(r?);
        }
        drop(stmt);
        if !items.is_empty() {
            let has_atts: bool = conn
                .query_row("SELECT EXISTS(SELECT 1 FROM memory_attachments)", [], |r| {
                    r.get(0)
                })
                .unwrap_or(false);
            if has_atts {
                for item in &mut items {
                    item.attachments = load_attachments_for_id(&conn, &item.id)?;
                }
            }
            for item in &mut items {
                item.entities = load_entities_for_id(&conn, &item.id)?;
            }
        }

        let effective_limit = if limit == 0 { total.max(1) } else { limit };
        let page = (offset / effective_limit) + 1;
        let total_pages = if total == 0 {
            1
        } else {
            total.div_ceil(effective_limit)
        };
        let has_more = offset + items.len() < total;

        Ok(PaginatedMemories {
            items,
            total,
            limit,
            offset,
            page,
            total_pages,
            has_more,
        })
    }

    pub fn list_memories(
        &self,
        category: Option<MemoryType>,
        status: Option<MemoryStatus>,
        as_of: Option<DateTime<Utc>>,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>> {
        Ok(self
            .list_memories_paginated(category, status, as_of, limit, 0)?
            .items)
    }

    pub fn search_bm25(
        &self,
        query: &str,
        category: Option<MemoryType>,
        status: Option<MemoryStatus>,
        as_of: Option<DateTime<Utc>>,
        limit: usize,
    ) -> Result<Vec<(String, f32)>> {
        let tokens = extract_clean_fts_tokens(query);
        if tokens.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.lock_conn()?;
        let _ = expire_due_conn(&conn);

        let and_expr = format_fts5_and_expr(&tokens);
        let mut results = run_fts5_bm25_query(&conn, &and_expr, category, status, as_of, limit)?;

        if results.is_empty() && tokens.len() >= 2 {
            let unique_tokens = dedup_tokens(&tokens, 8);
            if unique_tokens.len() >= 3 {
                let mut pairs = Vec::new();
                for i in 0..unique_tokens.len() {
                    for j in (i + 1)..unique_tokens.len() {
                        pairs.push(format!(
                            "(\"{}\"* \"{}\"*)",
                            unique_tokens[i], unique_tokens[j]
                        ));
                    }
                }
                results = run_fts5_bm25_query(
                    &conn,
                    &pairs.join(" OR "),
                    category,
                    status,
                    as_of,
                    limit,
                )?;
            }
            if results.is_empty() && !unique_tokens.is_empty() {
                let or_expr = format_fts5_or_expr(&unique_tokens);
                results = run_fts5_bm25_query(&conn, &or_expr, category, status, as_of, limit)?;
            }
        }
        Ok(results)
    }

    /// Hybrid-search BM25 pass: resolves typos against vault vocabulary, runs weighted FTS5 AND,
    /// and supplements with qualified multi-token/metadata OR and entity-table matches.
    pub fn search_bm25_hybrid(
        &self,
        query: &str,
        category: Option<MemoryType>,
        status: Option<MemoryStatus>,
        as_of: Option<DateTime<Utc>>,
        limit: usize,
    ) -> Result<Bm25HybridResult> {
        let raw_tokens = extract_clean_fts_tokens(query);
        if raw_tokens.is_empty() {
            return Ok(Bm25HybridResult {
                ranked_ids: Vec::new(),
                corrected_query: None,
                resolved_tokens: Vec::new(),
            });
        }

        let conn = self.lock_conn()?;
        let _ = expire_due_conn(&conn);

        let corrections = resolve_fuzzy_query_tokens(&conn, &raw_tokens, category, status, as_of)?;
        let resolved_tokens: Vec<String> = raw_tokens
            .iter()
            .map(|t| {
                let low = t.to_ascii_lowercase();
                corrections.get(&low).cloned().unwrap_or(low)
            })
            .collect();
        let corrected_query = if corrections.is_empty() {
            None
        } else {
            Some(rewrite_query_with_corrections(query, &corrections))
        };

        let and_expr = format_fts5_and_expr(&resolved_tokens);
        let mut ranked_ids = run_fts5_bm25_query(&conn, &and_expr, category, status, as_of, limit)?;
        let mut seen: HashSet<String> = ranked_ids.iter().map(|(id, _)| id.clone()).collect();

        if ranked_ids.len() < limit && !resolved_tokens.is_empty() {
            let unique_tokens = dedup_tokens(&resolved_tokens, 12);
            let pool_limit = limit.saturating_mul(3).max(120);
            let mut candidate_scores: HashMap<String, f32> = HashMap::new();

            if unique_tokens.len() >= 2 {
                let or_expr = format_fts5_or_expr(&unique_tokens);
                for (id, score) in
                    run_fts5_bm25_query(&conn, &or_expr, category, status, as_of, pool_limit)?
                {
                    if !seen.contains(&id) {
                        candidate_scores.entry(id).or_insert(score);
                    }
                }
            }

            // Include entity-table hits (memories_fts does not index memory_entities)
            for id in find_matching_entity_memory_ids(
                &conn,
                &unique_tokens,
                category,
                status,
                as_of,
                pool_limit,
            )? {
                if !seen.contains(&id) {
                    candidate_scores.entry(id).or_insert(0.0);
                }
            }

            if !candidate_scores.is_empty() {
                let cand_ids: Vec<String> = candidate_scores.keys().cloned().collect();
                let mut qualified: Vec<(bool, usize, f32, String)> = Vec::new();
                for chunk in cand_ids.chunks(400) {
                    let placeholders = std::iter::repeat_n("?", chunk.len())
                        .collect::<Vec<_>>()
                        .join(",");
                    let sql = format!(
                        "SELECT id, title, content, tags FROM memories WHERE id IN ({})",
                        placeholders
                    );
                    let mut stmt = conn.prepare(&sql)?;
                    let rows = stmt.query_map(rusqlite::params_from_iter(chunk), |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    })?;
                    for row in rows {
                        let (id, title, content, tags_raw) = row?;
                        let ents = load_entities_for_id(&conn, &id)?;
                        let (matched_count, high_signal) = score_token_coverage(
                            &unique_tokens,
                            &title,
                            &content,
                            &tags_raw,
                            &ents,
                        );
                        // Prevent a single generic content-only word from hijacking vector Rank 1
                        if unique_tokens.len() >= 2 && matched_count < 2 && !high_signal {
                            continue;
                        }
                        if matched_count == 0 {
                            continue;
                        }
                        let bm25_rank = candidate_scores.get(&id).copied().unwrap_or(0.0);
                        qualified.push((high_signal, matched_count, bm25_rank, id));
                    }
                }

                qualified.sort_by(|a, b| {
                    b.0.cmp(&a.0)
                        .then_with(|| b.1.cmp(&a.1))
                        .then_with(|| a.2.total_cmp(&b.2))
                        .then_with(|| a.3.cmp(&b.3))
                });
                for (_, _, bm25_rank, id) in qualified {
                    if ranked_ids.len() >= limit {
                        break;
                    }
                    if seen.insert(id.clone()) {
                        ranked_ids.push((id, bm25_rank));
                    }
                }
            }
        }

        Ok(Bm25HybridResult {
            ranked_ids,
            corrected_query,
            resolved_tokens,
        })
    }

    pub fn get_candidate_vectors(
        &self,
        category: Option<MemoryType>,
        status: Option<MemoryStatus>,
        as_of: Option<DateTime<Utc>>,
    ) -> Result<Vec<(String, Vec<f32>)>> {
        self.get_candidate_vectors_checked(category, status, as_of, None)
    }

    pub fn get_candidate_vectors_checked(
        &self,
        category: Option<MemoryType>,
        status: Option<MemoryStatus>,
        as_of: Option<DateTime<Utc>>,
        identity: Option<&str>,
    ) -> Result<Vec<(String, Vec<f32>)>> {
        let mut connection = self.lock_conn()?;
        let _ = expire_due_conn(&connection);
        let snapshot = connection.transaction()?;
        let conn = &snapshot;
        if let Some(identity) = identity {
            check_identity(conn, identity)?;
        }
        let mut sql = String::from(
            r#"
            SELECT v.id, v.embedding, v.dims
            FROM memory_vectors v
            JOIN memories m ON m.id = v.id
            WHERE 1=1
            "#,
        );

        let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

        if let Some(cat) = category {
            params_vec.push(Box::new(cat.as_str().to_string()));
            sql.push_str(&format!(" AND m.category = ?{}", params_vec.len()));
        }

        if let Some(as_of_dt) = as_of {
            let as_of_str = as_of_dt.to_rfc3339();
            params_vec.push(Box::new(as_of_str.clone()));
            sql.push_str(&format!(" AND m.created_at <= ?{}", params_vec.len()));
            params_vec.push(Box::new(as_of_str));
            sql.push_str(&format!(
                " AND ((m.status = 'active' AND m.expired_at IS NULL) OR (m.expired_at IS NOT NULL AND m.expired_at > ?{}))",
                params_vec.len()
            ));
        } else if let Some(st) = status {
            params_vec.push(Box::new(st.as_str().to_string()));
            sql.push_str(&format!(" AND m.status = ?{}", params_vec.len()));
        }

        let mut stmt = conn.prepare(&sql)?;
        let param_refs: Vec<&dyn rusqlite::ToSql> = params_vec.iter().map(|p| p.as_ref()).collect();
        let rows = stmt.query_map(param_refs.as_slice(), |row| {
            let id: String = row.get(0)?;
            let blob: Vec<u8> = row.get(1)?;
            let dims: i64 = row.get(2)?;
            if dims <= 0 || !blob.len().is_multiple_of(4) || dims as usize != blob.len() / 4 {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let vec = deserialize_f32_slice(&blob);
            Ok((id, vec))
        })?;

        let mut results = Vec::new();
        for r in rows {
            results.push(r?);
        }
        Ok(results)
    }

    pub fn stats(&self) -> Result<StorageStats> {
        let conn = self.lock_conn()?;
        let _ = expire_due_conn(&conn);

        let total_memories: i64 =
            conn.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?;
        let active_memories: i64 = conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE status = 'active'",
            [],
            |r| r.get(0),
        )?;
        let expired_memories: i64 = conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE status = 'expired'",
            [],
            |r| r.get(0),
        )?;
        let total_vectors: i64 =
            conn.query_row("SELECT COUNT(*) FROM memory_vectors", [], |r| r.get(0))?;

        let mut stmt = conn.prepare(
            "SELECT category, COUNT(*) FROM memories GROUP BY category ORDER BY COUNT(*) DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            let cat: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            Ok((cat, count as usize))
        })?;

        let mut by_category = Vec::new();
        for r in rows {
            by_category.push(r?);
        }

        Ok(StorageStats {
            total_memories: total_memories as usize,
            active_memories: active_memories as usize,
            expired_memories: expired_memories as usize,
            total_vectors: total_vectors as usize,
            by_category,
        })
    }
}

fn expire_due_conn(conn: &Connection) -> Result<usize> {
    let now = Utc::now().to_rfc3339();
    let has_due: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM memories WHERE status='active' AND expired_at IS NOT NULL AND expired_at <= ?1)",
        [&now],
        |r| r.get(0),
    )?;
    if !has_due {
        return Ok(0);
    }
    let expired = conn.execute(
        "UPDATE memories SET status='expired', updated_at=?1 WHERE status='active' AND expired_at IS NOT NULL AND expired_at <= ?1",
        [&now],
    )?;
    Ok(expired)
}

fn parse_tags_column(tags_str: &str) -> Vec<String> {
    let trimmed = tags_str.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if let Ok(parsed) = serde_json::from_str::<Vec<String>>(trimmed) {
        return parsed;
    }
    trimmed
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

fn repair_legacy_tags_and_dedup_keys(tx: &Transaction) -> Result<()> {
    let rows_to_fix: Vec<(String, String, String)> = {
        let mut stmt = tx.prepare("SELECT id, tags, content FROM memories")?;
        let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        mapped.collect::<rusqlite::Result<_>>()?
    };
    let has_attachments_table: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='memory_attachments')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    for (id, tags, content) in rows_to_fix {
        let values = parse_tags_column(&tags);
        let dedup = if has_attachments_table {
            let atts = load_attachments_for_id(tx, &id).unwrap_or_default();
            if atts.is_empty() {
                duplicate_key(&content)
            } else {
                let mut hashes: Vec<&str> = atts.iter().map(|a| a.sha256.as_str()).collect();
                hashes.sort_unstable();
                hashes.dedup();
                format!("{}\0att:{}", duplicate_key(&content), hashes.join(","))
            }
        } else {
            duplicate_key(&content)
        };
        tx.execute(
            "UPDATE memories SET tags=?1, dedup_key=?2 WHERE id=?3",
            params![serde_json::to_string(&values)?, dedup, id],
        )?;
    }
    Ok(())
}

fn row_to_memory(row: &rusqlite::Row) -> rusqlite::Result<MemoryRecord> {
    let id: String = row.get(0)?;
    let category_str: String = row.get(1)?;
    let title: String = row.get(2)?;
    let content: String = row.get(3)?;
    let tags_str: String = row.get(4)?;
    let confidence: f64 = row.get(5)?;
    let status_str: String = row.get(6)?;
    let provenance: String = row.get(7)?;
    let created_at_str: String = row.get(8)?;
    let updated_at_str: String = row.get(9)?;
    let expired_at_str: Option<String> = row.get(10)?;

    let category = category_str.parse::<MemoryType>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            1,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
        )
    })?;
    let status = status_str.parse::<MemoryStatus>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            6,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
        )
    })?;

    let tags: Vec<String> = parse_tags_column(&tags_str);

    let created_at = DateTime::parse_from_rfc3339(&created_at_str)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());

    let updated_at = DateTime::parse_from_rfc3339(&updated_at_str)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());

    let expired_at = expired_at_str.and_then(|s| {
        DateTime::parse_from_rfc3339(&s)
            .map(|dt| dt.with_timezone(&Utc))
            .ok()
    });

    let context_json: Option<String> = row.get(11)?;
    let context = context_json
        .map(|raw| {
            serde_json::from_str(&raw).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    11,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })
        })
        .transpose()?;
    Ok(MemoryRecord {
        context,
        id,
        category,
        title,
        content,
        tags,
        confidence: confidence as f32,
        status,
        provenance,
        created_at,
        updated_at,
        expired_at,
        attachments: Vec::new(),
        entities: Vec::new(),
    })
}

pub(crate) fn serialize_f32_slice(slice: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(slice.len() * 4);
    for &val in slice {
        bytes.extend_from_slice(&val.to_le_bytes());
    }
    bytes
}

pub(crate) fn deserialize_f32_slice(bytes: &[u8]) -> Vec<f32> {
    let mut out = Vec::with_capacity(bytes.len() / 4);
    let (chunks, _) = bytes.as_chunks::<4>();
    for &chunk in chunks {
        out.push(f32::from_le_bytes(chunk));
    }
    out
}

const FTS_STOPWORDS: &[&str] = &[
    "what", "which", "who", "where", "when", "why", "how", "is", "are", "was", "were", "does",
    "do", "did", "the", "a", "an", "in", "on", "at", "to", "for", "of", "with", "by", "from", "as",
    "and", "or", "my", "me", "our", "your", "use", "uses", "used", "run", "runs", "running",
    "please", "tell", "all", "any", "every", "show", "give", "get", "find", "about", "them",
    "these", "those", "their", "there", "here", "have", "has", "had", "can", "could", "would",
    "should", "will", "shall", "may", "might", "without", "into", "onto", "than", "then", "also",
    "just", "only",
];

pub(crate) fn extract_clean_fts_tokens(query: &str) -> Vec<String> {
    let raw_tokens: Vec<&str> = query
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-'))
        .map(|w| w.trim_matches(|c: char| c == '-' || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();

    let filtered: Vec<&str> = raw_tokens
        .iter()
        .copied()
        .filter(|t| !FTS_STOPWORDS.contains(&t.to_ascii_lowercase().as_str()))
        .collect();

    let active = if filtered.is_empty() {
        raw_tokens
    } else {
        filtered
    };
    active.into_iter().map(|s| s.to_string()).collect()
}

pub(crate) fn dedup_tokens(tokens: &[String], max_len: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tok in tokens {
        let low = tok.to_ascii_lowercase();
        if seen.insert(low.clone()) {
            out.push(low);
            if out.len() >= max_len {
                break;
            }
        }
    }
    out
}

pub(crate) fn format_fts5_and_expr(tokens: &[String]) -> String {
    tokens
        .iter()
        .map(|clean| format!("\"{}\"*", clean))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn format_fts5_or_expr(tokens: &[String]) -> String {
    tokens
        .iter()
        .map(|clean| format!("\"{}\"*", clean))
        .collect::<Vec<_>>()
        .join(" OR ")
}

#[cfg_attr(not(test), allow(dead_code))]
fn sanitize_fts5_query(query: &str) -> String {
    let tokens = extract_clean_fts_tokens(query);
    format_fts5_and_expr(&tokens)
}

fn append_scoped_filters(
    sql: &mut String,
    params_vec: &mut Vec<Box<dyn rusqlite::ToSql>>,
    alias: &str,
    category: Option<MemoryType>,
    status: Option<MemoryStatus>,
    as_of: Option<DateTime<Utc>>,
) {
    if let Some(cat) = category {
        params_vec.push(Box::new(cat.as_str().to_string()));
        sql.push_str(&format!(" AND {alias}.category = ?{}", params_vec.len()));
    }
    if let Some(as_of_dt) = as_of {
        let as_of_str = as_of_dt.to_rfc3339();
        params_vec.push(Box::new(as_of_str.clone()));
        sql.push_str(&format!(" AND {alias}.created_at <= ?{}", params_vec.len()));
        params_vec.push(Box::new(as_of_str));
        sql.push_str(&format!(
            " AND (({alias}.status = 'active' AND {alias}.expired_at IS NULL) OR ({alias}.expired_at IS NOT NULL AND {alias}.expired_at > ?{}))",
            params_vec.len()
        ));
    } else if let Some(st) = status {
        params_vec.push(Box::new(st.as_str().to_string()));
        sql.push_str(&format!(" AND {alias}.status = ?{}", params_vec.len()));
    }
}

fn run_fts5_bm25_query(
    conn: &Connection,
    fts_expr: &str,
    category: Option<MemoryType>,
    status: Option<MemoryStatus>,
    as_of: Option<DateTime<Utc>>,
    limit: usize,
) -> Result<Vec<(String, f32)>> {
    if fts_expr.trim().is_empty() {
        return Ok(Vec::new());
    }
    // Weight title (2.5) and tags (2.5) above raw content (1.0); id is UNINDEXED (0.0).
    let mut sql = String::from(
        r#"
        SELECT m.id, bm25(memories_fts, 0.0, 2.5, 1.0, 2.5) as rank
        FROM memories_fts f
        JOIN memories m ON m.id = f.id
        WHERE memories_fts MATCH ?1
        "#,
    );
    let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(fts_expr.to_string())];
    append_scoped_filters(&mut sql, &mut params_vec, "m", category, status, as_of);
    sql.push_str(" ORDER BY rank ASC");
    if limit > 0 {
        params_vec.push(Box::new(limit as i64));
        sql.push_str(&format!(" LIMIT ?{}", params_vec.len()));
    }

    let mut stmt = conn.prepare(&sql)?;
    let param_refs: Vec<&dyn rusqlite::ToSql> = params_vec.iter().map(|p| p.as_ref()).collect();
    let rows = stmt.query_map(param_refs.as_slice(), |row| {
        let id: String = row.get(0)?;
        let rank: f64 = row.get(1)?;
        Ok((id, rank as f32))
    })?;
    let mut results = Vec::new();
    for r in rows {
        results.push(r?);
    }
    Ok(results)
}

fn find_matching_entity_memory_ids(
    conn: &Connection,
    tokens: &[String],
    category: Option<MemoryType>,
    status: Option<MemoryStatus>,
    as_of: Option<DateTime<Utc>>,
    limit: usize,
) -> Result<Vec<String>> {
    let useful: Vec<String> = tokens
        .iter()
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| t.len() >= 3)
        .collect();
    if useful.is_empty() {
        return Ok(Vec::new());
    }
    let mut sql = String::from(
        "SELECT DISTINCT e.memory_id FROM memory_entities e JOIN memories m ON m.id = e.memory_id WHERE (",
    );
    let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    for (idx, tok) in useful.iter().enumerate() {
        if idx > 0 {
            sql.push_str(" OR ");
        }
        params_vec.push(Box::new(format!("%{}%", tok)));
        let p = params_vec.len();
        sql.push_str(&format!(
            "LOWER(e.entity_name) LIKE ?{p} OR LOWER(e.entity_val) LIKE ?{p}"
        ));
    }
    sql.push(')');
    append_scoped_filters(&mut sql, &mut params_vec, "m", category, status, as_of);
    if limit > 0 {
        params_vec.push(Box::new(limit as i64));
        sql.push_str(&format!(" LIMIT ?{}", params_vec.len()));
    }
    let mut stmt = conn.prepare(&sql)?;
    let param_refs: Vec<&dyn rusqlite::ToSql> = params_vec.iter().map(|p| p.as_ref()).collect();
    let rows = stmt.query_map(param_refs.as_slice(), |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn damerau_levenshtein_bounded(a: &str, b: &str, max_dist: usize) -> Option<usize> {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let n = a_chars.len();
    let m = b_chars.len();
    if n.abs_diff(m) > max_dist {
        return None;
    }
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=n {
        let mut row_min = usize::MAX;
        for j in 1..=m {
            let cost = usize::from(a_chars[i - 1] != b_chars[j - 1]);
            let mut val = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1
                && j > 1
                && a_chars[i - 1] == b_chars[j - 2]
                && a_chars[i - 2] == b_chars[j - 1]
            {
                val = val.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = val;
            row_min = row_min.min(val);
        }
        if row_min > max_dist + 1 {
            return None;
        }
    }
    let dist = d[n][m];
    (dist <= max_dist).then_some(dist)
}

fn resolve_fuzzy_query_tokens(
    conn: &Connection,
    tokens: &[String],
    category: Option<MemoryType>,
    status: Option<MemoryStatus>,
    as_of: Option<DateTime<Utc>>,
) -> Result<HashMap<String, String>> {
    let mut missing = Vec::new();
    for raw in tokens {
        let low = raw.to_ascii_lowercase();
        if low.chars().count() < 6 || low.chars().any(|c| c.is_ascii_digit()) {
            continue;
        }
        let expr = format!("\"{}\"*", low);
        let has_fts = !run_fts5_bm25_query(conn, &expr, category, status, as_of, 1)?.is_empty();
        if has_fts {
            continue;
        }
        let has_ent = !find_matching_entity_memory_ids(
            conn,
            std::slice::from_ref(&low),
            category,
            status,
            as_of,
            1,
        )?
        .is_empty();
        if !has_ent && !missing.contains(&low) {
            missing.push(low);
        }
    }
    if missing.is_empty() {
        return Ok(HashMap::new());
    }

    // Build vault vocabulary (word -> (doc_freq, in_title_tag_or_entity))
    let mut vocab: HashMap<String, (usize, bool)> = HashMap::new();
    let mut sql = String::from("SELECT id, title, content, tags FROM memories m WHERE 1=1");
    let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    append_scoped_filters(&mut sql, &mut params_vec, "m", category, status, as_of);
    let mut stmt = conn.prepare(&sql)?;
    let param_refs: Vec<&dyn rusqlite::ToSql> = params_vec.iter().map(|p| p.as_ref()).collect();
    let rows = stmt.query_map(param_refs.as_slice(), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;

    for row in rows {
        let (id, title, content, tags_raw) = row?;
        let mut mem_words: HashMap<String, bool> = HashMap::new();
        for w in title
            .split(|c: char| !c.is_alphanumeric())
            .chain(tags_raw.split(|c: char| !c.is_alphanumeric()))
        {
            let lw = w.to_ascii_lowercase();
            if lw.chars().count() >= 4 && !lw.chars().any(|c| c.is_ascii_digit()) {
                mem_words.insert(lw, true);
            }
        }
        for w in content.split(|c: char| !c.is_alphanumeric()) {
            let lw = w.to_ascii_lowercase();
            if lw.chars().count() >= 4 && !lw.chars().any(|c| c.is_ascii_digit()) {
                mem_words.entry(lw).or_insert(false);
            }
        }
        for ent in load_entities_for_id(conn, &id)? {
            for w in ent
                .name
                .split(|c: char| !c.is_alphanumeric())
                .chain(ent.val.split(|c: char| !c.is_alphanumeric()))
            {
                let lw = w.to_ascii_lowercase();
                if lw.chars().count() >= 4 && !lw.chars().any(|c| c.is_ascii_digit()) {
                    mem_words.insert(lw, true);
                }
            }
        }
        for (word, is_prio) in mem_words {
            let entry = vocab.entry(word).or_insert((0, false));
            entry.0 += 1;
            entry.1 |= is_prio;
        }
    }

    let mut corrections = HashMap::new();
    for miss in missing {
        let miss_len = miss.chars().count();
        let max_dist = if miss_len >= 8 { 2 } else { 1 };
        let miss_first = miss.chars().next();
        let miss_stem = (miss_len >= 5).then(|| miss.strip_suffix('s')).flatten();

        let mut best: Option<(usize, bool, bool, usize, String)> = None;
        for (cand, &(doc_freq, is_prio)) in &vocab {
            if cand.chars().next() != miss_first {
                continue;
            }
            let direct_dist = damerau_levenshtein_bounded(&miss, cand, max_dist);
            let stem_dist = miss_stem.and_then(|s| damerau_levenshtein_bounded(s, cand, 1));
            let (dist, used_stem) = match (direct_dist, stem_dist) {
                (Some(d), _) => (d, false),
                (None, Some(sd)) => (sd, true),
                (None, None) => continue,
            };
            let key = (
                dist,
                used_stem,
                !is_prio,
                std::cmp::Reverse(doc_freq),
                cand.clone(),
            );
            let replace = match &best {
                None => true,
                Some((bd, bs, bnp, bdf, bc)) => {
                    (key.0, key.1, key.2, key.3 .0, &key.4) < (*bd, *bs, *bnp, *bdf, bc)
                }
            };
            if replace {
                best = Some((dist, used_stem, !is_prio, doc_freq, cand.clone()));
            }
        }
        if let Some((_, _, _, _, cand)) = best {
            corrections.insert(miss, cand);
        }
    }
    Ok(corrections)
}

fn rewrite_query_with_corrections(query: &str, corrections: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(query.len());
    let mut buf = String::new();
    for ch in query.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '-' {
            buf.push(ch);
        } else {
            if !buf.is_empty() {
                let low = buf.to_ascii_lowercase();
                if let Some(repl) = corrections.get(&low) {
                    out.push_str(repl);
                } else {
                    out.push_str(&buf);
                }
                buf.clear();
            }
            out.push(ch);
        }
    }
    if !buf.is_empty() {
        let low = buf.to_ascii_lowercase();
        if let Some(repl) = corrections.get(&low) {
            out.push_str(repl);
        } else {
            out.push_str(&buf);
        }
    }
    out
}

fn token_matches_word(word: &str, tok: &str) -> bool {
    if word == tok {
        return true;
    }
    if tok.len() >= 3 && word.starts_with(tok) {
        return true;
    }
    if tok.len() >= 5 {
        if let Some(stem) = tok.strip_suffix('s') {
            if word == stem || word.starts_with(stem) {
                return true;
            }
        }
    }
    if word.len() >= 5 {
        if let Some(wstem) = word.strip_suffix('s') {
            if wstem == tok {
                return true;
            }
        }
    }
    false
}

fn score_token_coverage(
    tokens: &[String],
    title: &str,
    content: &str,
    tags_raw: &str,
    entities: &[EntityRecord],
) -> (usize, bool) {
    let parsed_tags: Vec<String> = serde_json::from_str::<Vec<String>>(tags_raw)
        .unwrap_or_else(|_| {
            tags_raw
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .into_iter()
        .map(|t| t.to_ascii_lowercase())
        .collect();
    let title_words: Vec<String> = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
        .collect();
    let content_words: Vec<String> = content
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
        .collect();
    let entity_words: Vec<String> = entities
        .iter()
        .flat_map(|e| {
            e.name
                .split(|c: char| !c.is_alphanumeric())
                .chain(e.val.split(|c: char| !c.is_alphanumeric()))
        })
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
        .collect();

    let mut matched = 0usize;
    let mut high_signal = false;

    for tok in tokens {
        let sub_toks: Vec<&str> = tok
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        let check_tok = |words: &[String]| -> bool {
            sub_toks
                .iter()
                .all(|st| words.iter().any(|w| token_matches_word(w, st)))
        };

        let in_tag = parsed_tags
            .iter()
            .any(|t| t == tok || t.starts_with(&format!("{tok}-")));
        let in_title = check_tok(&title_words);
        let in_entity = check_tok(&entity_words);
        let in_content = check_tok(&content_words);

        if in_tag || in_title || in_entity || in_content {
            matched += 1;
            if in_tag || in_title || in_entity || tok.chars().any(|c| c.is_ascii_digit()) {
                high_signal = true;
            }
        }
    }
    (matched, high_signal)
}

fn conn_settings(storage: &Storage) -> Result<()> {
    storage
        .conn
        .lock()
        .unwrap()
        .pragma_update(None, "foreign_keys", "ON")?;
    Ok(())
}

/// Only trim outer whitespace. Case, code indentation, and secrets remain significant.
pub fn duplicate_key(content: &str) -> String {
    content.trim().to_string()
}

/// Compute deduplication key including attachment SHA-256 hashes when attachments are present.
pub fn duplicate_key_for_record(record: &MemoryRecord) -> String {
    let base = duplicate_key(&record.content);
    if record.attachments.is_empty() {
        return base;
    }
    let mut hashes: Vec<&str> = record
        .attachments
        .iter()
        .map(|a| a.sha256.as_str())
        .collect();
    hashes.sort_unstable();
    hashes.dedup();
    format!("{}\0att:{}", base, hashes.join(","))
}

fn all_records(conn: &Connection) -> Result<Vec<MemoryRecord>> {
    let mut stmt = conn.prepare("SELECT id, category, title, content, tags, confidence, status, provenance, created_at, updated_at, expired_at, context_json FROM memories ORDER BY created_at ASC, id ASC")?;
    let rows = stmt.query_map([], row_to_memory)?;
    let mut records: Vec<MemoryRecord> = rows.collect::<rusqlite::Result<_>>()?;
    drop(stmt);
    let has_atts: bool = conn
        .query_row("SELECT EXISTS(SELECT 1 FROM memory_attachments)", [], |r| {
            r.get(0)
        })
        .unwrap_or(false);
    if has_atts {
        for rec in &mut records {
            rec.attachments = load_attachments_for_id(conn, &rec.id)?;
        }
    }
    for rec in &mut records {
        rec.entities = load_entities_for_id(conn, &rec.id)?;
    }
    Ok(records)
}

#[allow(clippy::too_many_arguments)]
fn append_memory_filters_sql(
    query: &mut String,
    params_vec: &mut Vec<Box<dyn rusqlite::ToSql>>,
    category: Option<MemoryType>,
    status: Option<MemoryStatus>,
    as_of: Option<DateTime<Utc>>,
    on_date: Option<NaiveDate>,
    media: Option<&str>,
    tags: &[String],
    session_id: Option<&str>,
    entity: Option<&EntityFilter>,
) {
    if let Some(cat) = category {
        params_vec.push(Box::new(cat.as_str().to_string()));
        query.push_str(&format!(" AND category = ?{}", params_vec.len()));
    }

    if let Some(as_of_dt) = as_of {
        let as_of_str = as_of_dt.to_rfc3339();
        params_vec.push(Box::new(as_of_str.clone()));
        query.push_str(&format!(" AND created_at <= ?{}", params_vec.len()));
        params_vec.push(Box::new(as_of_str));
        query.push_str(&format!(
            " AND ((status = 'active' AND expired_at IS NULL) OR (expired_at IS NOT NULL AND expired_at > ?{}))",
            params_vec.len()
        ));
    } else if let Some(st) = status {
        params_vec.push(Box::new(st.as_str().to_string()));
        query.push_str(&format!(" AND status = ?{}", params_vec.len()));
    }

    if let Some(d) = on_date {
        let day_str = d.format("%Y-%m-%d").to_string();
        params_vec.push(Box::new(day_str.clone()));
        let p1 = params_vec.len();
        params_vec.push(Box::new(day_str));
        let p2 = params_vec.len();
        query.push_str(&format!(
            " AND (substr(created_at, 1, 10) = ?{} OR substr(updated_at, 1, 10) = ?{})",
            p1, p2
        ));
    }

    if let Some(m) = media {
        let clean_m = m.trim().to_lowercase();
        if clean_m == "any" || clean_m == "all" {
            query.push_str(
                " AND EXISTS(SELECT 1 FROM memory_attachments a WHERE a.memory_id = memories.id)",
            );
        } else {
            params_vec.push(Box::new(clean_m));
            query.push_str(&format!(
                " AND EXISTS(SELECT 1 FROM memory_attachments a WHERE a.memory_id = memories.id AND a.media_kind = ?{})",
                params_vec.len()
            ));
        }
    }

    for tag in tags {
        let clean_t = tag.trim().to_lowercase();
        if clean_t.is_empty() {
            continue;
        }
        params_vec.push(Box::new(clean_t.clone()));
        let p1 = params_vec.len();
        params_vec.push(Box::new(clean_t));
        let p2 = params_vec.len();
        query.push_str(&format!(
            " AND (CASE WHEN json_valid(tags) THEN EXISTS(SELECT 1 FROM json_each(tags) WHERE LOWER(json_each.value) = ?{}) ELSE instr(',' || replace(LOWER(tags), ' ', '') || ',', ',' || ?{} || ',') > 0 END)",
            p1, p2
        ));
    }

    if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
        params_vec.push(Box::new(sid.to_string()));
        query.push_str(&format!(
            " AND context_json IS NOT NULL AND json_valid(context_json) AND json_extract(context_json, '$.session_id') = ?{}",
            params_vec.len()
        ));
    }

    if let Some(ef) = entity {
        params_vec.push(Box::new(ef.name.trim().to_lowercase()));
        let p_name = params_vec.len();
        if let Some(ref v) = ef.val {
            params_vec.push(Box::new(v.trim().to_lowercase()));
            let p_val = params_vec.len();
            query.push_str(&format!(
                " AND EXISTS(SELECT 1 FROM memory_entities e WHERE e.memory_id = memories.id AND e.entity_name = ?{} AND LOWER(e.entity_val) = ?{})",
                p_name, p_val
            ));
        } else {
            query.push_str(&format!(
                " AND EXISTS(SELECT 1 FROM memory_entities e WHERE e.memory_id = memories.id AND e.entity_name = ?{})",
                p_name
            ));
        }
    }
}

fn resolve_id(conn: &Connection, id: &str) -> Result<Option<String>> {
    anyhow::ensure!(!id.trim().is_empty(), "Memory ID cannot be empty");
    if let Some(exact) = conn
        .query_row("SELECT id FROM memories WHERE id=?1", [id], |r| r.get(0))
        .optional()?
    {
        return Ok(Some(exact));
    }
    let mut stmt = conn.prepare(
        "SELECT id FROM memories WHERE substr(id, 1, length(?1)) = ?1 ORDER BY id LIMIT 2",
    )?;
    let ids = stmt
        .query_map([id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    anyhow::ensure!(
        ids.len() <= 1,
        "Ambiguous memory ID prefix '{}'; use a full ID",
        id
    );
    Ok(ids.into_iter().next())
}

fn resolve_id_or_unique_title(
    conn: &Connection,
    term: &str,
    include_inactive: bool,
) -> Result<Option<String>> {
    let clean = term.trim();
    if let Some(id) = resolve_id(conn, clean)? {
        return Ok(Some(id));
    }
    let sql = if include_inactive {
        "SELECT id FROM memories WHERE LOWER(title) = LOWER(?1) ORDER BY id LIMIT 2"
    } else {
        "SELECT id FROM memories WHERE LOWER(title) = LOWER(?1) AND status = 'active' ORDER BY id LIMIT 2"
    };
    let mut stmt = conn.prepare(sql)?;
    let ids = stmt
        .query_map([clean], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    anyhow::ensure!(
        ids.len() <= 1,
        "Multiple memories match title '{}'; use an exact memory ID",
        clean
    );
    Ok(ids.into_iter().next())
}

fn resolve_id_or_title(conn: &Connection, term: &str) -> Result<Option<String>> {
    let clean = term.trim();
    if clean.is_empty() {
        return Ok(None);
    }
    // 1. Try resolve_id (exact UUID or unique ID prefix); propagate ambiguity errors.
    if let Some(id) = resolve_id(conn, clean)? {
        return Ok(Some(id));
    }
    // 2. Exact title match (case-insensitive)
    let exact_title: Option<String> = conn
        .query_row(
            "SELECT id FROM memories WHERE LOWER(title) = LOWER(?1) AND status = 'active' LIMIT 1",
            [clean],
            |r| r.get(0),
        )
        .optional()?;
    if exact_title.is_some() {
        return Ok(exact_title);
    }
    // 3. Title substring match if term is at least 3 chars
    if clean.len() >= 3 {
        let pattern = format!("%{}%", clean);
        let mut stmt = conn.prepare(
            "SELECT id FROM memories WHERE LOWER(title) LIKE LOWER(?1) AND status = 'active' LIMIT 2",
        )?;
        let ids = stmt
            .query_map([&pattern], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if ids.len() == 1 {
            return Ok(ids.into_iter().next());
        }
    }
    Ok(None)
}

fn check_identity(conn: &Connection, identity: &str) -> Result<()> {
    let state: Option<String> = conn
        .query_row("SELECT identity FROM embedding_state", [], |r| r.get(0))
        .optional()?;
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?;
    anyhow::ensure!(count == 0 || state.as_deref() == Some(identity), "Embedding migration required (stored: {}, requested: {}). Run lmem reindex to review and start migration.", state.as_deref().unwrap_or("legacy / unknown"), identity);
    Ok(())
}

fn bind_identity(conn: &Connection, identity: &str, dims: usize) -> Result<()> {
    let state: Option<(String, i64)> = conn
        .query_row("SELECT identity, dims FROM embedding_state", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    if let Some((stored, size)) = state {
        anyhow::ensure!(
            stored == identity && size == dims as i64,
            "Embedding model or dimensions changed; run lmem reindex"
        );
    } else {
        conn.execute(
            "INSERT INTO embedding_state VALUES (1, ?1, ?2)",
            params![identity, dims as i64],
        )?;
    }
    Ok(())
}

fn write_record<F>(
    tx: &Transaction<'_>,
    memory: &MemoryRecord,
    context: Option<&crate::models::MemoryContext>,
    merge: bool,
    embed: F,
) -> Result<MemoryRecord>
where
    F: FnOnce(&MemoryRecord) -> Result<Option<Vec<f32>>>,
{
    anyhow::ensure!(
        !memory.id.trim().is_empty() && !memory.content.trim().is_empty(),
        "Memory ID and content cannot be blank"
    );
    anyhow::ensure!(
        memory.confidence.is_finite() && (0.0..=1.0).contains(&memory.confidence),
        "Confidence must be between 0 and 1"
    );
    let mut merged = memory.clone();
    if merged.context.is_none() {
        merged.context = context.cloned();
    }
    let dedup_key = duplicate_key_for_record(memory);
    let duplicates: Vec<MemoryRecord> = if merge && memory.status == MemoryStatus::Active {
        let mut stmt = tx.prepare("SELECT id, category, title, content, tags, confidence, status, provenance, created_at, updated_at, expired_at, context_json FROM memories WHERE status='active' AND category=?1 AND dedup_key=?2 ORDER BY created_at ASC, id ASC")?;
        let rows = stmt.query_map(params![memory.category.as_str(), &dedup_key], row_to_memory)?;
        let mut dups: Vec<MemoryRecord> = rows.collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        for d in &mut dups {
            d.attachments = load_attachments_for_id(tx, &d.id)?;
            d.entities = load_entities_for_id(tx, &d.id)?;
        }
        dups
    } else {
        Vec::new()
    };
    let exact: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM memories WHERE id=?1)",
        [&memory.id],
        |r| r.get(0),
    )?;
    if !exact {
        if let Some(first) = duplicates.first() {
            merged.id = first.id.clone();
            merged.provenance = first.provenance.clone();
            merged.context = first.context.clone();
        }
    }
    for existing in &duplicates {
        merged.confidence = merged.confidence.max(existing.confidence);
        merged.created_at = merged.created_at.min(existing.created_at);
        merged.updated_at = merged.updated_at.max(existing.updated_at);
        merged.expired_at = merged.expired_at.or(existing.expired_at);
        let auto = |m: &MemoryRecord| {
            m.title
                == m.content
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(80)
                    .collect::<String>()
                || m.title.ends_with("...")
        };
        if auto(&merged) && !auto(existing) {
            merged.title = existing.title.clone();
        }
        for tag in &existing.tags {
            if !merged.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
                merged.tags.push(tag.clone());
            }
        }
        for att in &existing.attachments {
            if !merged.attachments.iter().any(|a| a.sha256 == att.sha256) {
                merged.attachments.push(att.clone());
            }
        }
        for ent in &existing.entities {
            if !merged
                .entities
                .iter()
                .any(|e| e.name == ent.name && e.val == ent.val)
            {
                merged.entities.push(ent.clone());
            }
        }
    }
    let final_dedup_key = duplicate_key_for_record(&merged);
    let vector = embed(&merged)?;
    tx.execute("INSERT INTO memories (id, category, title, content, tags, confidence, status, provenance, created_at, updated_at, expired_at, dedup_key, context_json)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)
        ON CONFLICT(id) DO UPDATE SET category=excluded.category, title=excluded.title, content=excluded.content, tags=excluded.tags, confidence=excluded.confidence, status=excluded.status, provenance=excluded.provenance, created_at=excluded.created_at, updated_at=excluded.updated_at, expired_at=excluded.expired_at, dedup_key=excluded.dedup_key, context_json=excluded.context_json",
        params![merged.id, merged.category.as_str(), merged.title, merged.content, serde_json::to_string(&merged.tags)?, merged.confidence, merged.status.as_str(), merged.provenance, merged.created_at.to_rfc3339(), merged.updated_at.to_rfc3339(), merged.expired_at.map(|t| t.to_rfc3339()), final_dedup_key, merged.context.as_ref().map(serde_json::to_string).transpose()?])?;
    tx.execute("DELETE FROM memory_vectors WHERE id=?1", [&merged.id])?;
    if let Some(vector) = vector {
        validate_vector(&vector)?;
        tx.execute(
            "INSERT INTO memory_vectors VALUES (?1,?2,?3)",
            params![merged.id, serialize_f32_slice(&vector), vector.len() as i64],
        )?;
    }
    tx.execute(
        "DELETE FROM memory_entities WHERE memory_id=?1",
        [&merged.id],
    )?;
    for ent in &merged.entities {
        tx.execute(
            "INSERT INTO memory_entities (memory_id, entity_name, entity_val, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![merged.id, ent.name.to_lowercase(), ent.val, Utc::now().to_rfc3339()],
        )?;
    }
    for duplicate in duplicates {
        if duplicate.id != merged.id {
            // Copy any unique attachment blobs, graph links, and entities from duplicate to merged before deleting duplicate
            tx.execute(
                "INSERT OR IGNORE INTO memory_attachments (id, memory_id, filename, mime_type, media_kind, size_bytes, sha256, dimensions, duration_secs, data, created_at)
                 SELECT lower(hex(randomblob(16))), ?1, filename, mime_type, media_kind, size_bytes, sha256, dimensions, duration_secs, data, created_at
                 FROM memory_attachments
                 WHERE memory_id = ?2",
                params![merged.id, duplicate.id],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO memory_entities (memory_id, entity_name, entity_val, created_at)
                 SELECT ?1, entity_name, entity_val, created_at
                 FROM memory_entities
                 WHERE memory_id = ?2",
                params![merged.id, duplicate.id],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO memory_links (source_id, target_id, relation, weight, created_at)
                 SELECT ?1, target_id, relation, weight, created_at
                 FROM memory_links
                 WHERE source_id = ?2 AND target_id != ?1",
                params![merged.id, duplicate.id],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO memory_links (source_id, target_id, relation, weight, created_at)
                 SELECT source_id, ?1, relation, weight, created_at
                 FROM memory_links
                 WHERE target_id = ?2 AND source_id != ?1",
                params![merged.id, duplicate.id],
            )?;
            tx.execute("DELETE FROM memories WHERE id=?1", [duplicate.id])?;
        }
    }
    Ok(merged)
}

fn write_attachment(tx: &Transaction<'_>, memory_id: &str, att: &AttachmentInput) -> Result<()> {
    let m = &att.metadata;
    let id = if m.id.trim().is_empty() {
        uuid::Uuid::new_v4().to_string()
    } else {
        m.id.clone()
    };
    tx.execute(
        "INSERT OR IGNORE INTO memory_attachments (id, memory_id, filename, mime_type, media_kind, size_bytes, sha256, dimensions, duration_secs, data, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            id,
            memory_id,
            m.filename,
            m.mime_type,
            m.media_kind,
            m.size_bytes as i64,
            m.sha256,
            m.dimensions,
            m.duration_secs.map(|d| d as f64),
            att.data,
            m.created_at.to_rfc3339(),
        ],
    )?;
    Ok(())
}

fn load_attachments_for_id(conn: &Connection, memory_id: &str) -> Result<Vec<AttachmentMetadata>> {
    let mut stmt = conn.prepare(
        "SELECT id, memory_id, filename, mime_type, media_kind, size_bytes, sha256, dimensions, duration_secs, created_at
         FROM memory_attachments
         WHERE memory_id = ?1
         ORDER BY created_at ASC, id ASC",
    )?;
    let rows = stmt.query_map([memory_id], row_to_attachment_metadata)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn load_primary_multimodal_payload(
    conn: &Connection,
    memory_id: &str,
) -> Result<Option<(Option<String>, Option<String>)>> {
    let mut stmt = conn.prepare(
        "SELECT data, media_kind, duration_secs FROM memory_attachments \
         WHERE memory_id = ?1 \
         ORDER BY (media_kind='image') DESC, (media_kind='video') DESC, (media_kind='audio') DESC \
         LIMIT 1",
    )?;
    let mut rows = stmt.query([memory_id])?;
    if let Some(row) = rows.next()? {
        let blob: Vec<u8> = row.get(0)?;
        let kind: String = row.get(1)?;
        let dur: Option<f64> = row.get(2)?;
        if kind == "image" {
            return Ok(Some((Some(encode_base64(&blob)), None)));
        } else if kind == "video" {
            if let Some(frame) =
                crate::services::observer::ObserverService::extract_video_keyframe_jpeg(&blob)
            {
                return Ok(Some((Some(encode_base64(&frame)), None)));
            }
        } else if kind == "audio" && dur.unwrap_or(0.0) >= 0.5 {
            return Ok(Some((None, Some(encode_base64(&blob)))));
        }
    }
    Ok(None)
}

fn load_entities_for_id(conn: &Connection, memory_id: &str) -> Result<Vec<EntityRecord>> {
    let mut stmt = conn.prepare(
        "SELECT entity_name, entity_val
         FROM memory_entities
         WHERE memory_id = ?1
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map([memory_id], |r| {
        Ok(EntityRecord {
            name: r.get(0)?,
            val: r.get(1)?,
        })
    })?;
    let mut entities = Vec::new();
    for row in rows {
        entities.push(row?);
    }
    Ok(entities)
}

fn row_to_attachment_metadata(row: &rusqlite::Row) -> rusqlite::Result<AttachmentMetadata> {
    let id: String = row.get(0)?;
    let memory_id: String = row.get(1)?;
    let filename: String = row.get(2)?;
    let mime_type: String = row.get(3)?;
    let media_kind: String = row.get(4)?;
    let size_bytes: i64 = row.get(5)?;
    let sha256: String = row.get(6)?;
    let dimensions: Option<String> = row.get(7)?;
    let duration_secs: Option<f64> = row.get(8)?;
    let created_at_str: String = row.get(9)?;
    let created_at = DateTime::parse_from_rfc3339(&created_at_str)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());

    Ok(AttachmentMetadata {
        id,
        memory_id,
        filename,
        mime_type,
        media_kind,
        size_bytes: size_bytes.max(0) as u64,
        sha256,
        dimensions,
        duration_secs: duration_secs.map(|d| d as f32),
        created_at,
        data_base64: None,
    })
}

#[cfg(test)]
mod fts_tests {
    use super::*;

    #[test]
    fn test_sanitize_fts5_query_splits_dotted_tokens_and_ips() {
        assert_eq!(
            sanitize_fts5_query("198.51.100.214"),
            "\"198\"* \"51\"* \"100\"* \"214\"*"
        );
        assert_eq!(sanitize_fts5_query("16.4.2-r9"), "\"16\"* \"4\"* \"2-r9\"*");
    }

    #[test]
    fn test_sanitize_fts5_query_filters_question_stopwords() {
        assert_eq!(
            sanitize_fts5_query("What port does Redis use?"),
            "\"port\"* \"Redis\"*"
        );
        // All-stopword query retains original tokens instead of returning empty
        assert_eq!(
            sanitize_fts5_query("what is the"),
            "\"what\"* \"is\"* \"the\"*"
        );
    }

    #[test]
    fn test_search_bm25_matches_dotted_versions_ips_and_natural_questions() {
        let storage = Storage::open_in_memory().unwrap();

        let mem_redis = MemoryRecord::new(
            MemoryType::Fact,
            "Redis port".to_string(),
            "Redis runs on port 6379 on Linux.".to_string(),
            vec!["redis".to_string()],
            0.9,
            None,
        );
        let mem_pg = MemoryRecord::new(
            MemoryType::Fact,
            "Postgres version".to_string(),
            "Production database is pinned to PostgreSQL 16.4.2-r9 on staging.".to_string(),
            vec!["postgres".to_string()],
            0.9,
            None,
        );
        let mem_ip = MemoryRecord::new(
            MemoryType::Fact,
            "Bastion host".to_string(),
            "Primary bastion host IP is 198.51.100.214:2222.".to_string(),
            vec!["network".to_string()],
            0.9,
            None,
        );

        storage.insert_memory(&mem_redis, None).unwrap();
        storage.insert_memory(&mem_pg, None).unwrap();
        storage.insert_memory(&mem_ip, None).unwrap();

        // Dotted version query
        let pg_hits = storage
            .search_bm25("16.4.2-r9", None, Some(MemoryStatus::Active), None, 10)
            .unwrap();
        assert_eq!(pg_hits.len(), 1);
        assert_eq!(pg_hits[0].0, mem_pg.id);

        // Dotted IP query
        let ip_hits = storage
            .search_bm25("198.51.100.214", None, Some(MemoryStatus::Active), None, 10)
            .unwrap();
        assert_eq!(ip_hits.len(), 1);
        assert_eq!(ip_hits[0].0, mem_ip.id);

        // Natural question with stopwords
        let q1_hits = storage
            .search_bm25(
                "What port does Redis use?",
                None,
                Some(MemoryStatus::Active),
                None,
                10,
            )
            .unwrap();
        assert!(!q1_hits.is_empty());
        assert_eq!(q1_hits[0].0, mem_redis.id);

        // Natural question requiring OR fallback ("service" is not in the memory)
        let q2_hits = storage
            .search_bm25(
                "What service runs on port 6379?",
                None,
                Some(MemoryStatus::Active),
                None,
                10,
            )
            .unwrap();
        assert!(!q2_hits.is_empty());
        assert_eq!(q2_hits[0].0, mem_redis.id);
    }

    #[test]
    fn test_search_bm25_hybrid_handles_typos_long_queries_and_entities() {
        let storage = Storage::open_in_memory().unwrap();

        let mut mem_pilgrim = MemoryRecord::new(
            MemoryType::Fact,
            "TTD Pilgrim Consolidation".to_string(),
            "Family pilgrims with Aadhaar details.".to_string(),
            vec!["ttd".to_string(), "family".to_string()],
            1.0,
            None,
        );
        mem_pilgrim.entities = vec![EntityRecord {
            name: "mavayya_aadhaar".to_string(),
            val: "589385988894".to_string(),
        }];
        let mem_rel = MemoryRecord::new(
            MemoryType::Fact,
            "Family Relative - Prasad".to_string(),
            "Aadhaar 587069688890 DOB 1959-11-01".to_string(),
            vec!["ttd".to_string(), "relatives".to_string()],
            1.0,
            None,
        );
        let mem_noise = MemoryRecord::new(
            MemoryType::Fact,
            "Shopping Note".to_string(),
            "Generic checklist item".to_string(),
            vec![],
            0.9,
            None,
        );

        storage.insert_memory(&mem_pilgrim, None).unwrap();
        storage.insert_memory(&mem_rel, None).unwrap();
        storage.insert_memory(&mem_noise, None).unwrap();

        // 1. Typo "piligrims" auto-corrects to "pilgrims"
        let typo_res = storage
            .search_bm25_hybrid(
                "all piligrims for ttd",
                None,
                Some(MemoryStatus::Active),
                None,
                10,
            )
            .unwrap();
        assert_eq!(
            typo_res.corrected_query.as_deref(),
            Some("all pilgrims for ttd")
        );
        assert!(typo_res
            .ranked_ids
            .iter()
            .any(|(id, _)| id == &mem_pilgrim.id));
        assert!(typo_res.ranked_ids.iter().any(|(id, _)| id == &mem_rel.id));

        // 2. Long >6-token query still finds partial multi-token + entity matches
        let long_res = storage
            .search_bm25_hybrid(
                "list all pilgrims for ttd with name dob age gender aadhaar mavayya",
                None,
                Some(MemoryStatus::Active),
                None,
                10,
            )
            .unwrap();
        assert!(long_res
            .ranked_ids
            .iter()
            .any(|(id, _)| id == &mem_pilgrim.id));
        assert!(long_res.ranked_ids.iter().any(|(id, _)| id == &mem_rel.id));
        assert!(!long_res
            .ranked_ids
            .iter()
            .any(|(id, _)| id == &mem_noise.id));
    }

    #[test]
    fn test_legacy_comma_tags_with_user_version_2_repairs_and_lists_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("memories.db");
        {
            let storage = Storage::open(&db_path).unwrap();
            let m = MemoryRecord::new(
                MemoryType::Fact,
                "HP Profile".to_string(),
                "Developer profile on kk-Linux".to_string(),
                vec!["json-tag".to_string()],
                0.9,
                None,
            );
            storage.insert_memory(&m, None).unwrap();
        }
        // Simulate ssh hp state: user_version is already 2, but a row has legacy comma-separated tags
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute(
                "UPDATE memories SET tags = 'profile,bio,career,developer,agent:hp-docker-ollama-moorcheh'",
                [],
            )
            .unwrap();
        }
        let reopened = Storage::open(&db_path).unwrap();
        let listed = reopened
            .list_memories(None, Some(MemoryStatus::Active), None, 10)
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].tags,
            vec![
                "profile",
                "bio",
                "career",
                "developer",
                "agent:hp-docker-ollama-moorcheh"
            ]
        );
    }

    #[test]
    fn test_memory_linking_and_multihop() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test_links.db");
        let storage = Storage::open(&db_path).unwrap();

        // 1. Create memories: A -> B -> C
        let mem_a = MemoryRecord::new(
            MemoryType::Decision,
            "Service Gateway".to_string(),
            "API Gateway routes to [[PostgreSQL DB]]".to_string(),
            vec!["infra".to_string()],
            0.9,
            None,
        );
        let mem_b = MemoryRecord::new(
            MemoryType::Artifact,
            "PostgreSQL DB".to_string(),
            "Postgres primary runs on port 5432 and stores data on [[NVMe Volume]]".to_string(),
            vec!["db".to_string()],
            0.95,
            None,
        );
        let mem_c = MemoryRecord::new(
            MemoryType::Fact,
            "NVMe Volume".to_string(),
            "NVMe mount located at /mnt/fast-storage".to_string(),
            vec!["storage".to_string()],
            0.85,
            None,
        );

        storage.insert_memory(&mem_a, None).unwrap();
        storage.insert_memory(&mem_b, None).unwrap();
        storage.insert_memory(&mem_c, None).unwrap();

        // Test auto_link_memory via wikilinks
        let linked_a = storage.auto_link_memory(&mem_a.id, &mem_a.content).unwrap();
        assert_eq!(linked_a, 1);
        let linked_b = storage.auto_link_memory(&mem_b.id, &mem_b.content).unwrap();
        assert_eq!(linked_b, 1);

        // Verify direct links for mem_a
        let links_a = storage.get_links_for_memory(&mem_a.id).unwrap();
        assert_eq!(links_a.len(), 1);
        assert_eq!(links_a[0].source_id, mem_a.id);
        assert_eq!(links_a[0].target_id, mem_b.id);
        assert_eq!(links_a[0].relation, "references");

        // Verify multi-hop traversal from A with 2 hops
        let related_2hops = storage.traverse_multi_hop(&mem_a.id, 2).unwrap();
        assert_eq!(related_2hops.len(), 2);
        // First hop is B (PostgreSQL DB), second hop is C (NVMe Volume)
        assert_eq!(related_2hops[0].memory.id, mem_b.id);
        assert_eq!(related_2hops[0].distance, 1);
        assert_eq!(related_2hops[1].memory.id, mem_c.id);
        assert_eq!(related_2hops[1].distance, 2);

        // 1 hop only finds B
        let related_1hop = storage.traverse_multi_hop(&mem_a.id, 1).unwrap();
        assert_eq!(related_1hop.len(), 1);
        assert_eq!(related_1hop[0].memory.id, mem_b.id);

        // Test graph snapshot
        let snapshot = storage.get_graph_snapshot(None, None).unwrap();
        assert_eq!(snapshot.nodes.len(), 3);
        assert_eq!(snapshot.edges.len(), 2);

        // Test manual link and unlink
        storage
            .add_link(&mem_a.id, &mem_c.id, Some("depends_on"), Some(2.0))
            .unwrap();
        let links_after_manual = storage.get_links_for_memory(&mem_a.id).unwrap();
        assert_eq!(links_after_manual.len(), 2);

        storage
            .remove_link(&mem_a.id, &mem_c.id, Some("depends_on"))
            .unwrap();
        let links_after_remove = storage.get_links_for_memory(&mem_a.id).unwrap();
        assert_eq!(links_after_remove.len(), 1);

        // Test foreign key cascading on hard delete
        storage.forget_memory(&mem_b.id, true).unwrap();
        let links_after_cascade = storage.get_links_for_memory(&mem_a.id).unwrap();
        assert_eq!(links_after_cascade.len(), 0);
    }

    #[test]
    fn test_autolink_vault() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("autolink_test.db");
        let storage = Storage::open(&db_path).unwrap();

        // 1. Memory A mentions Memory B's title in plain text
        let mem_b = MemoryRecord::new(
            MemoryType::Fact,
            "Redis Cache".to_string(),
            "Redis in-memory caching cluster running on port 6379".to_string(),
            vec!["redis".to_string(), "cache".to_string()],
            0.9,
            None,
        );
        let vec_b = vec![0.5f32, 0.5, 0.5, 0.5];
        storage.insert_memory(&mem_b, Some(&vec_b)).unwrap();

        let mem_a = MemoryRecord::new(
            MemoryType::Instruction,
            "Auth Service Setup".to_string(),
            "Connect user sessions to Redis Cache before accepting API traffic".to_string(),
            vec!["auth".to_string()],
            0.9,
            None,
        );
        let vec_a = vec![0.1f32, 0.9, 0.0, 0.0];
        storage.insert_memory(&mem_a, Some(&vec_a)).unwrap();

        // 2. Memory C and Memory D share 2 non-generic tags ("database", "cluster")
        let mem_c = MemoryRecord::new(
            MemoryType::Decision,
            "Database Replication".to_string(),
            "Postgres primary replicates WAL to two standby read replicas".to_string(),
            vec![
                "database".to_string(),
                "cluster".to_string(),
                "postgres".to_string(),
            ],
            0.9,
            None,
        );
        let vec_c = vec![0.8f32, 0.2, 0.1, 0.0];
        storage.insert_memory(&mem_c, Some(&vec_c)).unwrap();

        let mem_d = MemoryRecord::new(
            MemoryType::Fact,
            "Failover Mechanism".to_string(),
            "Patroni triggers leader election if primary heartbeat misses 3 pings".to_string(),
            vec![
                "database".to_string(),
                "cluster".to_string(),
                "patroni".to_string(),
            ],
            0.9,
            None,
        );
        // Very similar vector to mem_c (cosine sim > 0.95)
        let vec_d = vec![0.82f32, 0.19, 0.08, 0.0];
        storage.insert_memory(&mem_d, Some(&vec_d)).unwrap();

        // Run autolink
        let new_links = storage.autolink_vault(0.75).unwrap();
        assert!(
            new_links >= 3,
            "Expected at least 3 links created, got {}",
            new_links
        );

        // Verify mem_a mentions mem_b
        let links_a = storage.get_links_for_memory(&mem_a.id).unwrap();
        assert!(links_a
            .iter()
            .any(|l| l.target_id == mem_b.id && l.relation == "mentions"));

        // Verify mem_c and mem_d are linked via shared_topic and relates_to
        let links_c = storage.get_links_for_memory(&mem_c.id).unwrap();
        assert!(links_c.iter().any(|l| l.target_id == mem_d.id
            && (l.relation == "shared_topic" || l.relation == "relates_to")));

        // Idempotency: second run should add 0 new links
        let second_run = storage.autolink_vault(0.75).unwrap();
        assert_eq!(second_run, 0);
    }

    #[test]
    fn test_schema_v7_downgrade_to_v6_preserves_memories_and_links() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("v7_vault.db");

        let storage = Storage::open(&db_path).unwrap();
        let mem_a = MemoryRecord::new(
            MemoryType::Fact,
            "Gateway".to_string(),
            "API gateway runs on port 8080".to_string(),
            vec!["infra".to_string()],
            0.95,
            None,
        );
        let mem_b = MemoryRecord::new(
            MemoryType::Fact,
            "Postgres".to_string(),
            "Primary DB runs on port 5432".to_string(),
            vec!["db".to_string()],
            0.95,
            None,
        );
        storage.insert_memory(&mem_a, Some(&[1.0, 0.0])).unwrap();
        storage.insert_memory(&mem_b, Some(&[0.0, 1.0])).unwrap();
        storage
            .add_link(&mem_a.id, &mem_b.id, Some("depends_on"), Some(1.0))
            .unwrap();
        drop(storage);

        // Upgrade test DB to v0.7.2 Schema v7 layout
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS memory_tombstones (
                    id TEXT PRIMARY KEY,
                    deleted_at TEXT NOT NULL
                );
                CREATE TRIGGER IF NOT EXISTS revision_tombstones_ai AFTER INSERT ON memory_tombstones BEGIN UPDATE storage_revision SET revision=revision+1; END;
                CREATE TRIGGER IF NOT EXISTS revision_links_ai AFTER INSERT ON memory_links BEGIN UPDATE storage_revision SET revision=revision+1; END;
                CREATE TRIGGER IF NOT EXISTS revision_entities_ad AFTER DELETE ON memory_entities BEGIN UPDATE storage_revision SET revision=revision+1; END;
                "#,
            )
            .unwrap();
            conn.pragma_update(None, "user_version", 7).unwrap();
        }

        // Re-opening must cleanly restore Schema v6 without losing data or failing writes
        let reopened = Storage::open(&db_path).unwrap();
        assert_eq!(
            reopened.get_memory(&mem_a.id).unwrap().unwrap().content,
            mem_a.content
        );
        assert_eq!(reopened.get_links_for_memory(&mem_a.id).unwrap().len(), 1);
        let mem_c = MemoryRecord::new(
            MemoryType::Fact,
            "Cache".to_string(),
            "Redis runs on port 6379".to_string(),
            vec![],
            0.9,
            None,
        );
        reopened.insert_memory(&mem_c, Some(&[0.5, 0.5])).unwrap();
        drop(reopened);

        let conn = Connection::open(&db_path).unwrap();
        let ver: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(ver, 6);
        let has_tombstones: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='memory_tombstones')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!has_tombstones);
    }

    #[test]
    fn test_forget_soft_and_hard_prunes_links_without_error() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("forget_links.db");
        let storage = Storage::open(&db_path).unwrap();

        let mem_a = MemoryRecord::new(
            MemoryType::Decision,
            "Auth Service".to_string(),
            "Uses [[Session Store]] for tokens".to_string(),
            vec!["auth".to_string()],
            0.9,
            None,
        );
        let mem_b = MemoryRecord::new(
            MemoryType::Fact,
            "Session Store".to_string(),
            "Backed by [[Redis Cluster]]".to_string(),
            vec!["session".to_string()],
            0.9,
            None,
        );
        let mem_c = MemoryRecord::new(
            MemoryType::Fact,
            "Redis Cluster".to_string(),
            "Runs on port 6379".to_string(),
            vec!["redis".to_string()],
            0.9,
            None,
        );

        storage.insert_memory(&mem_a, Some(&[1.0, 0.0])).unwrap();
        storage.insert_memory(&mem_b, Some(&[0.5, 0.5])).unwrap();
        storage.insert_memory(&mem_c, Some(&[0.0, 1.0])).unwrap();
        storage.auto_link_memory(&mem_a.id, &mem_a.content).unwrap();
        storage.auto_link_memory(&mem_b.id, &mem_b.content).unwrap();

        assert_eq!(storage.get_links_for_memory(&mem_a.id).unwrap().len(), 1);
        assert_eq!(storage.traverse_multi_hop(&mem_a.id, 3).unwrap().len(), 2);
        assert_eq!(storage.all_links().unwrap().len(), 2);

        // 1. Soft forget mem_b: live link views prune expired node and do not bridge A -> B -> C
        assert!(storage.forget_memory(&mem_b.id, false).unwrap());
        assert_eq!(storage.get_links_for_memory(&mem_a.id).unwrap().len(), 0);
        assert_eq!(storage.get_links_for_memory(&mem_c.id).unwrap().len(), 0);
        // Inspecting expired mem_b directly still preserves its historical links without error
        assert_eq!(storage.get_links_for_memory(&mem_b.id).unwrap().len(), 2);

        assert!(storage.traverse_multi_hop(&mem_a.id, 3).unwrap().is_empty());
        assert!(storage.traverse_multi_hop(&mem_b.id, 3).unwrap().is_empty());

        let snap_all = storage.get_graph_snapshot(None, None).unwrap();
        assert_eq!(snap_all.nodes.len(), 2);
        assert!(snap_all.edges.is_empty());

        let snap_focus_a = storage
            .get_graph_snapshot(Some(&mem_a.id), Some(3))
            .unwrap();
        assert_eq!(snap_focus_a.nodes.len(), 1);
        assert_eq!(snap_focus_a.nodes[0].id, mem_a.id);
        assert!(snap_focus_a.edges.is_empty());

        let snap_focus_b = storage
            .get_graph_snapshot(Some(&mem_b.id), Some(2))
            .unwrap();
        assert!(snap_focus_b.nodes.is_empty());
        assert!(snap_focus_b.edges.is_empty());

        // Lossless backup still holds historical edge until hard deletion
        assert_eq!(storage.all_links().unwrap().len(), 2);

        // 2. Hard forget mem_b: ON DELETE CASCADE removes all memory_links rows cleanly
        assert!(storage.forget_memory(&mem_b.id, true).unwrap());
        assert!(storage.all_links().unwrap().is_empty());

        // Subsequent queries on active or deleted IDs succeed cleanly without errors
        assert!(!storage.forget_memory(&mem_b.id, true).unwrap());
        assert!(storage.get_links_for_memory(&mem_a.id).unwrap().is_empty());
        assert!(storage.get_links_for_memory(&mem_c.id).unwrap().is_empty());
        assert!(storage.traverse_multi_hop(&mem_a.id, 3).unwrap().is_empty());
        assert!(storage.traverse_multi_hop(&mem_b.id, 3).unwrap().is_empty());

        let snap_after_hard = storage.get_graph_snapshot(None, None).unwrap();
        assert_eq!(snap_after_hard.nodes.len(), 2);
        assert!(snap_after_hard.edges.is_empty());
        let snap_missing = storage
            .get_graph_snapshot(Some(&mem_b.id), Some(2))
            .unwrap();
        assert!(snap_missing.nodes.is_empty());
        assert!(snap_missing.edges.is_empty());

        // Autolink vault skips deleted/expired memories without errors
        let _ = storage.autolink_vault(0.75).unwrap();
    }

    #[test]
    fn test_update_memory_and_get_all_tags() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("update_test.db");
        let storage = Storage::open(&db_path).unwrap();

        let mem = MemoryRecord {
            id: "mem-update-1".to_string(),
            category: MemoryType::Fact,
            title: "Original Title".to_string(),
            content: "Original Content with [[Target]]".to_string(),
            tags: vec!["alpha".to_string(), "beta".to_string()],
            confidence: 0.8,
            status: MemoryStatus::Active,
            provenance: "test".to_string(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            expired_at: None,
            attachments: Vec::new(),
            entities: Vec::new(),
            context: None,
        };
        storage.insert_memory(&mem, None).unwrap();

        let tags = storage.get_all_tags().unwrap();
        assert_eq!(tags.len(), 2);
        assert_eq!(tags[0].1, 1);

        let updated = storage
            .update_memory(
                "mem-update-1",
                Some("Updated Content text"),
                Some("Updated Title"),
                Some(MemoryType::Decision),
                Some(&["gamma".to_string(), "beta".to_string()]),
                Some(0.95),
                None,
                None,
            )
            .unwrap();

        assert_eq!(updated.content, "Updated Content text");
        assert_eq!(updated.title, "Updated Title");
        assert_eq!(updated.category, MemoryType::Decision);
        assert_eq!(updated.confidence, 0.95);
        assert_eq!(updated.tags, vec!["gamma", "beta"]);

        let tags_after = storage.get_all_tags().unwrap();
        let tag_names: Vec<&str> = tags_after.iter().map(|(t, _)| t.as_str()).collect();
        assert!(tag_names.contains(&"gamma"));
        assert!(tag_names.contains(&"beta"));
        assert!(!tag_names.contains(&"alpha"));
    }
}
