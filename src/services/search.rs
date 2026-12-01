use crate::embeddings::{cosine_similarity, EmbeddingProvider};
use crate::models::{MemoryRecord, MemoryStatus, MemoryType, ScoredMemory};
use crate::storage::Storage;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};

pub struct HybridSearchEngine;

impl HybridSearchEngine {
    /// Extract non-stopword tokens from query for acronym/initials/metadata matching.
    pub fn extract_query_tokens(query: &str) -> Vec<String> {
        const STOPWORDS: &[&str] = &[
            "who", "what", "where", "when", "why", "how", "is", "are", "was", "were", "the", "a",
            "an", "in", "on", "at", "to", "for", "of", "with", "by", "from", "as", "and", "or",
            "my", "me", "our", "your", "do", "does", "did", "user", "name", "which", "please",
            "tell", "all", "any", "every", "show", "give", "get", "find", "about", "them", "these",
            "those", "their", "there", "here", "have", "has", "had", "can", "could", "would",
            "should", "will", "shall", "may", "might", "without", "into", "onto", "than", "then",
            "also", "just", "only",
        ];
        query
            .split(|c: char| !c.is_alphanumeric())
            .map(|w| w.trim().to_lowercase())
            .filter(|w| w.len() >= 2 && !STOPWORDS.contains(&w.as_str()))
            .collect()
    }

    const NON_INITIAL_WORDS: &[&str] = &[
        "os", "db", "vm", "ci", "cd", "ip", "io", "ui", "ux", "id", "qa", "pr", "ai", "ml", "go",
        "js", "ts", "py", "rs", "sh", "up", "no", "ok", "api", "url", "uri", "sql", "tls", "ssl",
        "ssh", "tcp", "udp", "dns", "cpu", "gpu", "ram", "ssd", "env", "cli", "sdk", "jwt", "ttl",
        "wal", "fts", "rrf", "app", "log", "key", "tag", "net", "web", "dev", "ops", "sec", "port",
        "host", "node", "code", "data", "file", "path", "name", "time", "date", "role", "team",
        "mode", "type", "list", "page", "test", "prod", "main", "core", "base", "auth", "sync",
        "pool", "lock", "user", "work", "task", "goal", "fact", "rule", "plan", "item", "info",
        "text", "body", "view", "repo", "rust", "json", "yaml", "toml", "http", "grpc", "rest",
        "raid", "cidr", "vlan", "wasm", "onnx",
    ];

    /// Compute an acronym / initials / exact-token boost for a memory against query tokens.
    /// Example: query token `"kk"` matches consecutive capitalized words `"Krishna Kanth"` (`K` + `K` = `kk`).
    pub fn compute_acronym_and_lexical_boost(query_tokens: &[String], mem: &MemoryRecord) -> f32 {
        if query_tokens.is_empty() {
            return 0.0;
        }

        let att_text = if mem.attachments.is_empty() {
            String::new()
        } else {
            mem.attachments
                .iter()
                .map(|a| {
                    format!(
                        "{} {} {} {} {}",
                        a.filename,
                        a.media_kind,
                        a.mime_type,
                        a.dimensions.as_deref().unwrap_or(""),
                        a.sha256
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        let combined_orig = format!("{} {} {}", mem.title, mem.content, att_text);
        let orig_words: Vec<&str> = combined_orig
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();

        let lower_words: Vec<String> = orig_words.iter().map(|w| w.to_lowercase()).collect();
        let tags_lower: Vec<String> = mem.tags.iter().map(|t| t.to_lowercase()).collect();

        let mut total_boost = 0.0f32;

        for q_tok in query_tokens {
            let q_chars: Vec<char> = q_tok.chars().collect();
            let n = q_chars.len();

            let is_exact_word_or_tag = lower_words.iter().any(|w| w == q_tok)
                || tags_lower
                    .iter()
                    .any(|t| t == q_tok || t.starts_with(&format!("{}-", q_tok)));
            let is_non_initial = Self::NON_INITIAL_WORDS.contains(&q_tok.as_str());

            let mut matched_proper_initials = false;
            let mut matched_any_initials = false;

            // Check if any N consecutive words in title/content have initials matching `q_tok`
            if !is_exact_word_or_tag
                && !is_non_initial
                && (2..=5).contains(&n)
                && orig_words.len() >= n
            {
                for window_idx in 0..=(orig_words.len() - n) {
                    let mut all_match = true;
                    let mut all_capitalized = true;
                    for k in 0..n {
                        let w_orig = orig_words[window_idx + k];
                        let first_orig = w_orig.chars().next().unwrap_or(' ');
                        if first_orig.to_ascii_lowercase() != q_chars[k] {
                            all_match = false;
                            break;
                        }
                        if !first_orig.is_ascii_uppercase() {
                            all_capitalized = false;
                        }
                    }
                    if all_match {
                        if all_capitalized {
                            matched_proper_initials = true;
                            break;
                        } else {
                            matched_any_initials = true;
                        }
                    }
                }
            }

            if matched_proper_initials {
                // Strong boost when query acronym matches Proper Noun initials (e.g. "kk" -> "Krishna Kanth")
                total_boost += 0.26;
            } else if matched_any_initials {
                total_boost += 0.12;
            } else if lower_words.iter().any(|w| w == q_tok)
                || tags_lower
                    .iter()
                    .any(|t| t == q_tok || t.starts_with(&format!("{}-", q_tok)))
            {
                if q_tok.chars().any(|c| c.is_ascii_digit()) {
                    // Digit-bearing ordinal/identifier tokens (e.g. "10th", "5432", "2026") are high-signal discriminators
                    total_boost += 0.14;
                } else {
                    // Exact token or tag prefix match (e.g. "kk" in "kk-linux")
                    total_boost += 0.06;
                }
            }
        }

        if total_boost.is_finite() {
            total_boost.clamp(0.0, 0.35)
        } else {
            0.0
        }
    }

    fn word_matches_token(word: &str, tok: &str) -> bool {
        if word == tok {
            return true;
        }
        if tok.len() >= 5 && tok.strip_suffix('s').is_some_and(|s| word == s) {
            return true;
        }
        if word.len() >= 5 && word.strip_suffix('s').is_some_and(|s| s == tok) {
            return true;
        }
        false
    }

    /// Compute structured metadata boost for explicit tags, title tokens, and entity slots.
    pub fn compute_metadata_boost(query_tokens: &[String], mem: &MemoryRecord) -> f32 {
        if query_tokens.is_empty() {
            return 0.0;
        }

        let tags_lower: Vec<String> = mem.tags.iter().map(|t| t.to_lowercase()).collect();
        let title_words: Vec<String> = mem
            .title
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(|w| w.to_lowercase())
            .collect();
        let entity_words: Vec<String> = mem
            .entities
            .iter()
            .flat_map(|e| {
                e.name
                    .split(|c: char| !c.is_alphanumeric())
                    .chain(e.val.split(|c: char| !c.is_alphanumeric()))
            })
            .filter(|w| !w.is_empty())
            .map(|w| w.to_lowercase())
            .collect();

        let mut tag_boost = 0.0f32;
        let mut title_boost = 0.0f32;
        let mut entity_boost = 0.0f32;
        let mut seen = HashSet::new();

        for q_tok in query_tokens {
            if !seen.insert(q_tok.as_str()) {
                continue;
            }
            if tags_lower
                .iter()
                .any(|t| Self::word_matches_token(t, q_tok) || t.starts_with(&format!("{q_tok}-")))
            {
                tag_boost += 0.14;
            }
            if title_words
                .iter()
                .any(|w| Self::word_matches_token(w, q_tok))
            {
                title_boost += 0.10;
            }
            if entity_words
                .iter()
                .any(|w| Self::word_matches_token(w, q_tok))
            {
                entity_boost += 0.08;
            }
        }

        let total = tag_boost.min(0.24) + title_boost.min(0.18) + entity_boost.min(0.14);
        if total.is_finite() {
            total.clamp(0.0, 0.30)
        } else {
            0.0
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn search(
        storage: &Storage,
        embedder: &dyn EmbeddingProvider,
        query: &str,
        category: Option<MemoryType>,
        status: Option<MemoryStatus>,
        as_of: Option<DateTime<Utc>>,
        limit: usize,
        min_similarity: Option<f32>,
    ) -> Result<Vec<ScoredMemory>> {
        Self::search_with_identity(
            storage,
            embedder,
            query,
            category,
            status,
            as_of,
            limit,
            min_similarity,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn search_with_identity(
        storage: &Storage,
        embedder: &dyn EmbeddingProvider,
        query: &str,
        category: Option<MemoryType>,
        status: Option<MemoryStatus>,
        as_of: Option<DateTime<Utc>>,
        limit: usize,
        min_similarity: Option<f32>,
        identity: Option<&str>,
    ) -> Result<Vec<ScoredMemory>> {
        let input = crate::services::embeddings::MultimodalInput::text_only(query);
        Self::search_multimodal_with_identity(
            storage,
            embedder,
            &input,
            category,
            status,
            as_of,
            limit,
            min_similarity,
            identity,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn search_multimodal_with_identity(
        storage: &Storage,
        embedder: &dyn EmbeddingProvider,
        input: &crate::services::embeddings::MultimodalInput<'_>,
        category: Option<MemoryType>,
        status: Option<MemoryStatus>,
        as_of: Option<DateTime<Utc>>,
        limit: usize,
        min_similarity: Option<f32>,
        identity: Option<&str>,
    ) -> Result<Vec<ScoredMemory>> {
        let has_text = !input.text.trim().is_empty();
        let has_media = input.image_b64.is_some() || input.audio_b64.is_some();
        anyhow::ensure!(
            has_text || has_media,
            "Search query or image cannot be blank"
        );
        anyhow::ensure!(
            has_text || !has_media || embedder.supports_multimodal(),
            "Image-only recall (--image without a text query) requires a multimodal embedding backend (e.g. Ollama 'embeddinggemma-2'). Provide a text query alongside --image or configure a multimodal model."
        );
        if let Some(min) = min_similarity {
            anyhow::ensure!(
                min.is_finite() && (0.0..=1.0).contains(&min),
                "Minimum similarity must be between 0 and 1"
            );
        }
        if limit == 0 {
            return Ok(Vec::new());
        }
        let query_tokens = Self::extract_query_tokens(input.text);
        let is_bare_acronym_query = query_tokens.len() == 1
            && (2..=5).contains(&query_tokens[0].len())
            && !Self::NON_INITIAL_WORDS.contains(&query_tokens[0].as_str());
        let fetch_limit = if is_bare_acronym_query {
            limit.saturating_mul(6).max(1000)
        } else {
            limit.saturating_mul(6).max(80)
        };

        // 1. Hybrid BM25 + Fuzzy/Entity Search via FTS5
        let mut bm25_ranks: HashMap<String, usize> = HashMap::new();
        let mut corrected_text: Option<String> = None;
        let mut fallback_tokens: Vec<String> = Vec::new();
        if has_text {
            let hybrid =
                storage.search_bm25_hybrid(input.text, category, status, as_of, fetch_limit)?;
            for (rank_idx, (id, _)) in hybrid.ranked_ids.iter().enumerate() {
                bm25_ranks.insert(id.clone(), rank_idx + 1);
            }
            corrected_text = hybrid.corrected_query;
            fallback_tokens = hybrid.resolved_tokens;
        }
        let effective_text = corrected_text.as_deref().unwrap_or(input.text);
        let effective_input = crate::services::embeddings::MultimodalInput {
            text: effective_text,
            image_b64: input.image_b64,
            audio_b64: input.audio_b64,
        };
        let extracted_effective = Self::extract_query_tokens(effective_text);
        let effective_tokens = if extracted_effective.is_empty() {
            fallback_tokens
        } else {
            extracted_effective
        };

        // 2. Vector Cosine Search
        let mut vector_ranks: HashMap<String, usize> = HashMap::new();
        let mut vector_scores: HashMap<String, f32> = HashMap::new();

        {
            let query_vector = embedder
                .embed_multimodal(&effective_input)
                .context("Query embedding failed")?;
            crate::embeddings::validate_vector(&query_vector)?;
            let candidates =
                storage.get_candidate_vectors_checked(category, status, as_of, identity)?;
            let query_len = query_vector.len();
            let mut scored_vectors: Vec<(String, f32)> = candidates
                .into_iter()
                .filter_map(|(id, vec)| {
                    if vec.len() != query_len || !vec.iter().all(|v| v.is_finite()) {
                        return None;
                    }
                    let sim = cosine_similarity(&query_vector, &vec);
                    if sim.is_finite() {
                        Some((id, sim.clamp(-1.0, 1.0)))
                    } else {
                        None
                    }
                })
                .collect();

            // Select a bounded top-k pool without sorting the full vault.
            if let Some(min_sim) = min_similarity {
                scored_vectors.retain(|(_, score)| *score >= min_sim);
            } else if !is_bare_acronym_query {
                scored_vectors.retain(|(_, score)| *score > 0.0);
            }
            let compare = |a: &(String, f32), b: &(String, f32)| {
                b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0))
            };
            if scored_vectors.len() > fetch_limit {
                scored_vectors.select_nth_unstable_by(fetch_limit, compare);
                scored_vectors.truncate(fetch_limit);
            }
            scored_vectors.sort_by(compare);

            for (rank_idx, (id, score)) in scored_vectors.into_iter().enumerate() {
                vector_ranks.insert(id.clone(), rank_idx + 1);
                vector_scores.insert(id, score);
            }
        }

        // 3. Reciprocal Rank Fusion (RRF)
        const K: f32 = 60.0;
        let mut rrf_scores: HashMap<String, f32> = HashMap::new();

        for (id, rank) in &bm25_ranks {
            if let Some(min) = min_similarity {
                if let Some(v_score) = vector_scores.get(id) {
                    if *v_score < min {
                        continue;
                    }
                } else {
                    continue;
                }
            }
            let rrf = 1.0 / (K + *rank as f32);
            *rrf_scores.entry(id.clone()).or_insert(0.0) += rrf;
        }

        for (id, rank) in &vector_ranks {
            let rrf = 1.0 / (K + *rank as f32);
            *rrf_scores.entry(id.clone()).or_insert(0.0) += rrf;
        }

        // Sort candidate IDs by RRF score descending and inspect a wide pool for deduplication & acronym boosting
        let mut ranked_candidates: Vec<(String, f32)> = rrf_scores
            .iter()
            .map(|(id, score)| (id.clone(), *score))
            .collect();
        ranked_candidates.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let inspect_ids: Vec<String> = ranked_candidates
            .into_iter()
            .take(fetch_limit)
            .map(|(id, _)| id)
            .collect();

        // 4. Hydrate, deduplicate identical content, and apply Acronym/Initials boost
        let mut seen_contents: HashSet<(MemoryType, String)> = HashSet::new();
        let mut scored_results: Vec<(f32, ScoredMemory)> = Vec::new();

        let mut memories = storage.get_memories_exact(&inspect_ids)?;
        for id in inspect_ids {
            if let Some(mem) = memories.remove(&id) {
                let key = (mem.category, crate::storage::duplicate_key_for_record(&mem));
                if !seen_contents.insert(key) {
                    continue;
                }
                if let Some(min) = min_similarity {
                    let v_score = vector_scores.get(&id).copied().unwrap_or(-1.0);
                    if !v_score.is_finite() || v_score < min {
                        continue;
                    }
                }
                let bm25_rank = bm25_ranks.get(&id).copied();
                let vector_rank = vector_ranks.get(&id).copied();
                let boost = Self::compute_acronym_and_lexical_boost(&effective_tokens, &mem);
                let meta_boost = Self::compute_metadata_boost(&effective_tokens, &mem);
                let mut rrf_val = rrf_scores.get(&id).copied().unwrap_or(0.0);
                if !bm25_ranks.is_empty()
                    && bm25_rank.is_none()
                    && vector_rank.unwrap_or(999) <= 5
                    && (boost >= 0.06 - 1e-5 || meta_boost >= 0.06 - 1e-5)
                {
                    rrf_val += 1.0 / (K + 10.0 + vector_rank.unwrap_or(5) as f32);
                }
                if meta_boost >= 0.08 - 1e-5 {
                    rrf_val += (meta_boost / 0.30) * (0.85 / (K + 1.0));
                }
                let mut base_score = rrf_val * (K + 1.0) / 2.0;
                if is_bare_acronym_query && bm25_rank.is_none() && boost >= 0.12 - 1e-5 {
                    base_score += 0.5;
                }
                let effective_boost =
                    if boost >= 0.12 - 1e-5 || bm25_rank.is_some() || vector_rank == Some(1) {
                        boost
                    } else {
                        boost * 0.2
                    };
                let raw_score = 0.75 * base_score
                    + 0.12 * (effective_boost / 0.35)
                    + 0.13 * (meta_boost / 0.30);
                let rank_key = if raw_score.is_finite() {
                    raw_score
                } else {
                    0.0
                };
                let score = rank_key.clamp(0.0, 1.0);

                scored_results.push((
                    rank_key,
                    ScoredMemory {
                        memory: mem,
                        score,
                        bm25_rank,
                        vector_rank,
                    },
                ));
            }
        }

        // Keep fused ranking via unclamped rank_key so clamped 1.0 hits stay ordered by true rank.
        scored_results.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| a.1.memory.id.cmp(&b.1.memory.id))
        });
        let mut results: Vec<ScoredMemory> = scored_results.into_iter().map(|(_, m)| m).collect();
        results.truncate(limit);

        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ScriptedEmbedder {
        query_vec: Vec<f32>,
    }

    impl EmbeddingProvider for ScriptedEmbedder {
        fn name(&self) -> &str {
            "scripted"
        }

        fn embed(&self, _text: &str) -> Result<Vec<f32>> {
            Ok(self.query_vec.clone())
        }
    }

    #[test]
    fn ordinary_query_words_do_not_trigger_proper_initials_boost() {
        let tokens = HybridSearchEngine::extract_query_tokens("What is the OS of Helios?");
        assert_eq!(tokens, vec!["os".to_string(), "helios".to_string()]);

        // "Orion Service" has initials O + S = "os", but "os" is a common technical word in NON_INITIAL_WORDS
        let distractor = MemoryRecord::new(
            MemoryType::Fact,
            "Orion Service Config".to_string(),
            "Orion Service runs on port 4567 on Linux".to_string(),
            vec![],
            0.9,
            None,
        );
        let distractor_boost =
            HybridSearchEngine::compute_acronym_and_lexical_boost(&tokens, &distractor);
        assert_eq!(
            distractor_boost, 0.0,
            "Common token 'os' must not get +0.26 proper-initials boost on 'Orion Service'"
        );

        // Literal "OS" and "Helios" should still receive the normal 0.06 + 0.06 = 0.12 lexical boost
        let target = MemoryRecord::new(
            MemoryType::Fact,
            "Helios Server".to_string(),
            "Helios runs Ubuntu 24.04 LTS as its OS".to_string(),
            vec![],
            0.9,
            None,
        );
        let target_boost = HybridSearchEngine::compute_acronym_and_lexical_boost(&tokens, &target);
        assert!(
            (target_boost - 0.12).abs() < 1e-5,
            "Expected 0.12 exact-word boost for literal 'os' + 'helios', got {}",
            target_boost
        );
    }

    #[test]
    fn single_generic_token_lexical_boost_does_not_overtake_vector_rank_1_on_paraphrase() {
        let storage = Storage::open_in_memory().unwrap();
        let embedder = ScriptedEmbedder {
            query_vec: vec![1.0, 0.0],
        };

        // Paraphrase target at vector_rank = 1 (shares no exact tokens with query)
        let target = MemoryRecord::new(
            MemoryType::Fact,
            "Kubernetes Node Pool".to_string(),
            "Worker nodes autoscale from 3 to 12 instances".to_string(),
            vec![],
            0.9,
            None,
        );
        // Distractor at vector_rank = 2
        let dist2 = MemoryRecord::new(
            MemoryType::Fact,
            "Telemetry Pipeline".to_string(),
            "Metrics are exported every 15 seconds".to_string(),
            vec![],
            0.9,
            None,
        );
        // Distractor at vector_rank = 3 that happens to share one generic word "cluster" (boost = 0.06)
        let dist3 = MemoryRecord::new(
            MemoryType::Fact,
            "Redis Cache".to_string(),
            "Redis cluster uses 6 shards".to_string(),
            vec![],
            0.9,
            None,
        );

        storage.insert_memory(&target, Some(&[1.0, 0.0])).unwrap();
        storage
            .insert_memory(&dist2, Some(&[0.9, 0.43589]))
            .unwrap();
        storage.insert_memory(&dist3, Some(&[0.8, 0.6])).unwrap();

        let results = HybridSearchEngine::search(
            &storage,
            &embedder,
            "How is the cluster scaled?",
            None,
            None,
            None,
            3,
            None,
        )
        .unwrap();

        assert_eq!(
            results[0].memory.id, target.id,
            "Vector rank 1 paraphrase match must stay at Rank 1 ahead of vector rank 3 single-token distractor"
        );
    }

    #[test]
    fn bare_acronym_query_rescued_when_vault_exceeds_default_fetch_limit() {
        let storage = Storage::open_in_memory().unwrap();
        let embedder = ScriptedEmbedder {
            query_vec: vec![1.0, 0.0],
        };

        // Insert 120 unrelated distractors with higher cosine similarity (vector_rank 1..=120)
        for i in 0..120 {
            let m = MemoryRecord::new(
                MemoryType::Fact,
                format!("System Service {}", i),
                format!("Background worker node {} processes queue jobs", i),
                vec![],
                0.9,
                None,
            );
            let x = 0.99 - (i as f32) * 0.005;
            let y = (1.0 - x * x).max(0.0).sqrt();
            storage.insert_memory(&m, Some(&[x, y])).unwrap();
        }

        // Target memory for bare acronym "kk" is at vector_rank = 121 (outside old fetch_limit = 80)
        let target = MemoryRecord::new(
            MemoryType::Fact,
            "Architect Profile".to_string(),
            "Krishna Kanth is the Lead Systems Architect".to_string(),
            vec![],
            0.9,
            None,
        );
        storage
            .insert_memory(&target, Some(&[0.2, 0.979796]))
            .unwrap();

        let results =
            HybridSearchEngine::search(&storage, &embedder, "kk", None, None, None, 5, None)
                .unwrap();

        assert!(
            !results.is_empty(),
            "Expected bare acronym search to return results"
        );
        assert_eq!(
            results[0].memory.id, target.id,
            "Bare acronym 'kk' should rescue 'Krishna Kanth' from beyond default fetch_limit to Rank 1"
        );
    }

    #[test]
    fn nan_and_clamped_vector_similarity_enforces_min_similarity() {
        let storage = Storage::open_in_memory().unwrap();
        let embedder = ScriptedEmbedder {
            query_vec: vec![1.0, 0.0],
        };

        let mem1 = MemoryRecord::new(
            MemoryType::Fact,
            "Target Memory".to_string(),
            "Exact match content".to_string(),
            vec![],
            0.9,
            None,
        );
        storage.insert_memory(&mem1, Some(&[1.0, 0.0])).unwrap();

        let mem_low = MemoryRecord::new(
            MemoryType::Fact,
            "Low similarity memory".to_string(),
            "Completely different topic".to_string(),
            vec![],
            0.9,
            None,
        );
        storage.insert_memory(&mem_low, Some(&[0.1, 0.99])).unwrap();

        // Search with min_similarity = 0.5; low similarity record must not pass
        let results = HybridSearchEngine::search(
            &storage,
            &embedder,
            "Exact match",
            None,
            None,
            None,
            10,
            Some(0.5),
        )
        .unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].memory.id, mem1.id);
        assert!(results[0].score.is_finite());
        assert!(results[0].score >= 0.0 && results[0].score <= 1.0);
    }

    #[test]
    fn digit_bearing_query_token_boosts_matching_record_over_unrelated_ties() {
        let storage = Storage::open_in_memory().unwrap();
        let embedder = ScriptedEmbedder {
            query_vec: vec![1.0, 0.0],
        };

        // 8 unrelated distractors ranked higher by vector similarity than the target record
        for i in 0..8 {
            let m = MemoryRecord::new(
                MemoryType::Fact,
                format!("Unrelated item {}", i),
                format!("Shopping checklist entry {}", i),
                vec![],
                0.9,
                None,
            );
            let x = 0.99 - (i as f32) * 0.01;
            let y = (1.0 - x * x).max(0.0).sqrt();
            storage.insert_memory(&m, Some(&[x, y])).unwrap();
        }

        let target = MemoryRecord::new(
            MemoryType::Fact,
            "10th SSC Marks".to_string(),
            "10th SSC Roll No. 2008102776".to_string(),
            vec![],
            0.9,
            None,
        );
        storage
            .insert_memory(&target, Some(&[0.5, 0.8660254]))
            .unwrap();

        // Compound/misspelled 2-token query where AND BM25 returns empty, so "10th" digit boost rescues target
        let results = HybridSearchEngine::search(
            &storage,
            &embedder,
            "what is my 10th hallticket",
            None,
            None,
            None,
            5,
            None,
        )
        .unwrap();

        assert!(
            results.iter().any(|r| r.memory.id == target.id),
            "Digit-bearing ordinal token '10th' should rescue matching record into top 5"
        );
    }

    #[test]
    fn typo_and_filler_query_rescues_tagged_memories_ahead_of_body_mentions() {
        let storage = Storage::open_in_memory().unwrap();
        let embedder = ScriptedEmbedder {
            query_vec: vec![1.0, 0.0],
        };

        // Incidental wikilink mention in body with higher vector similarity and NO target tag
        let incidental = MemoryRecord::new(
            MemoryType::Fact,
            "Degree Certificate".to_string(),
            "Issued for [[TTD pilgrim: User]] at university".to_string(),
            vec!["education".to_string()],
            0.9,
            None,
        );
        // Explicitly tagged record at lower vector similarity
        let mut tagged = MemoryRecord::new(
            MemoryType::Fact,
            "Family Relative - Prasad".to_string(),
            "Aadhaar 587069688890 for S Prasad Rao".to_string(),
            vec!["family".to_string(), "ttd".to_string()],
            0.9,
            None,
        );
        tagged.entities = vec![crate::models::EntityRecord {
            name: "relative_role".to_string(),
            val: "pilgrim".to_string(),
        }];

        storage
            .insert_memory(&incidental, Some(&[0.99, 0.141067]))
            .unwrap();
        storage
            .insert_memory(&tagged, Some(&[0.4, 0.916515]))
            .unwrap();

        // Typo "piligrims" + filler "all" should correct to "pilgrim" and prioritize tagged + entity hit
        let results = HybridSearchEngine::search(
            &storage,
            &embedder,
            "all piligrims for ttd",
            None,
            None,
            None,
            5,
            None,
        )
        .unwrap();

        assert_eq!(results.len(), 2);
        assert_eq!(
            results[0].memory.id, tagged.id,
            "Explicit tag + entity match should outrank incidental body mention even under typo/filler query"
        );
    }
}
