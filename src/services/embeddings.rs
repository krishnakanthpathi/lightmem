use anyhow::{Context, Result};
use fastembed::{
    EmbeddingModel, InitOptionsUserDefined, TextEmbedding, TextInitOptions, TokenizerFiles,
    UserDefinedEmbeddingModel,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokenizers::Tokenizer;

/// Registers the pure-Rust `ort-tract` backend on 32-bit ARM targets where
/// prebuilt ONNX Runtime binaries are unavailable.
pub(crate) fn ensure_ort_backend() {
    #[cfg(target_arch = "arm")]
    {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            // `ort` api-22+ invokes SetSymbolicDimensions unconditionally during session init,
            // while `ort-tract` 0.4.x leaves it unimplemented in the stub table.
            unsafe extern "system" fn noop_set_symbolic_dimensions(
                _info: *mut ort_sys::OrtTensorTypeAndShapeInfo,
                _dim_params: *mut *const std::ffi::c_char,
                _dim_params_length: usize,
            ) -> ort_sys::OrtStatusPtr {
                ort_sys::OrtStatusPtr::default()
            }
            let mut api = ort_tract::api();
            api.SetSymbolicDimensions = noop_set_symbolic_dimensions;
            ort::set_api(api);
        });
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultimodalInput<'a> {
    pub text: &'a str,
    pub image_b64: Option<&'a str>,
    pub audio_b64: Option<&'a str>,
}

impl<'a> MultimodalInput<'a> {
    pub fn text_only(text: &'a str) -> Self {
        Self {
            text,
            image_b64: None,
            audio_b64: None,
        }
    }

    pub fn with_image(text: &'a str, image_b64: &'a str) -> Self {
        Self {
            text,
            image_b64: Some(image_b64),
            audio_b64: None,
        }
    }

    pub fn with_audio(text: &'a str, audio_b64: &'a str) -> Self {
        Self {
            text,
            image_b64: None,
            audio_b64: Some(audio_b64),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddingChunkSpec {
    pub max_input_tokens: usize,
    pub chunk_tokens: usize,
    pub overlap_tokens: usize,
}

impl EmbeddingChunkSpec {
    /// Compute safe retrieval chunk and overlap sizes from a model's max input token limit.
    pub fn from_max_input_tokens(max_input_tokens: usize) -> Self {
        let clamped_max = max_input_tokens.max(64);
        let headroom = (clamped_max / 10).clamp(16, 48);
        let usable = clamped_max.saturating_sub(headroom).max(48);
        let raw_target = if clamped_max <= 512 {
            (clamped_max * 65) / 100
        } else {
            (clamped_max / 4).clamp(384, 768)
        };
        let chunk_tokens = raw_target.clamp(48, usable);
        let overlap_tokens = (chunk_tokens / 5)
            .clamp(12, 128)
            .min(chunk_tokens.saturating_sub(1));
        Self {
            max_input_tokens: clamped_max,
            chunk_tokens,
            overlap_tokens,
        }
    }
}

pub fn estimate_token_count(text: &str) -> usize {
    let words = text.split_whitespace().count();
    let chars = text.chars().count();
    let by_chars = chars.div_ceil(4);
    let by_words = (words * 4).div_ceil(3);
    by_chars
        .max(by_words)
        .max(usize::from(!text.trim().is_empty()))
}

pub fn split_text_heuristic(
    text: &str,
    max_tokens: usize,
    overlap_tokens: usize,
) -> Vec<(String, usize)> {
    let max_tokens = max_tokens.max(16);
    let overlap_tokens = overlap_tokens.min(max_tokens.saturating_sub(1));
    if text.trim().is_empty() {
        return Vec::new();
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    // Convert token budget conservatively to word budget (~0.75 words/token, also bound chars <= max_tokens * 3)
    let words_per_chunk = ((max_tokens * 3) / 4).max(12);
    let overlap_words = ((overlap_tokens * 3) / 4).min(words_per_chunk.saturating_sub(1));
    let step = (words_per_chunk - overlap_words).max(1);
    let mut chunks = Vec::new();
    let mut start = 0usize;
    while start < words.len() {
        let mut end = (start + words_per_chunk).min(words.len());
        let mut slice = words[start..end].join(" ");
        while estimate_token_count(&slice) > max_tokens && end > start + 4 {
            end = start + ((end - start) * 3) / 4;
            slice = words[start..end].join(" ");
        }
        let est = estimate_token_count(&slice);
        chunks.push((slice, est));
        if end >= words.len() {
            break;
        }
        let next = start + step;
        start = if next >= end { end } else { next };
    }
    chunks
}

pub trait EmbeddingProvider: Send + Sync {
    fn name(&self) -> &str;
    fn embed(&self, text: &str) -> Result<Vec<f32>>;
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        texts.iter().map(|text| self.embed(text)).collect()
    }
    /// Dynamic input token limit and recommended chunk/overlap budget for this embedding model.
    fn chunk_spec(&self) -> EmbeddingChunkSpec {
        EmbeddingChunkSpec::from_max_input_tokens(512)
    }
    /// Count tokens using the model's tokenizer when available, or a conservative estimator.
    fn count_tokens(&self, text: &str) -> usize {
        estimate_token_count(text)
    }
    /// Split text into chunks fitting within `max_tokens` with `overlap_tokens` overlap.
    fn split_text_chunks(
        &self,
        text: &str,
        max_tokens: usize,
        overlap_tokens: usize,
    ) -> Vec<(String, usize)> {
        split_text_heuristic(text, max_tokens, overlap_tokens)
    }
    /// Whether this provider natively supports multimodal embeddings (images/audio)
    fn supports_multimodal(&self) -> bool {
        false
    }
    /// Multimodal embedding for joint text + image/audio inputs (falls back to embed(input.text) by default)
    fn embed_multimodal(&self, input: &MultimodalInput<'_>) -> Result<Vec<f32>> {
        self.embed(input.text)
    }
    /// Batch multimodal embedding
    fn embed_multimodal_batch(&self, inputs: &[MultimodalInput<'_>]) -> Result<Vec<Vec<f32>>> {
        inputs
            .iter()
            .map(|inp| self.embed_multimodal(inp))
            .collect()
    }
}

fn parse_valid_token_limit(val: Option<&serde_json::Value>) -> Option<usize> {
    let raw = val?.as_u64()?;
    if (32..=131_072).contains(&raw) {
        Some(raw as usize)
    } else {
        None
    }
}

fn detect_max_input_tokens_from_bytes(
    tokenizer_json: &[u8],
    config_json: &[u8],
    tokenizer_config_json: &[u8],
    fallback_max_tokens: usize,
) -> usize {
    let mut candidates = Vec::new();
    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(tokenizer_config_json) {
        if let Some(n) = parse_valid_token_limit(v.get("model_max_length")) {
            candidates.push(n);
        }
    }
    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(config_json) {
        for key in ["max_position_embeddings", "n_positions", "max_seq_len"] {
            if let Some(n) = parse_valid_token_limit(v.get(key)) {
                candidates.push(n);
            }
        }
    }
    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(tokenizer_json) {
        if let Some(trunc) = v.get("truncation") {
            if let Some(n) = parse_valid_token_limit(trunc.get("max_length")) {
                candidates.push(n);
            }
        }
    }
    candidates.into_iter().min().unwrap_or(fallback_max_tokens)
}

fn resolve_hf_snapshot_dir(cache_dir: &Path, model_code: &str) -> Option<PathBuf> {
    let root = std::env::var_os("HF_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| cache_dir.to_path_buf())
        .join(format!("models--{}", model_code.replace('/', "--")));
    if let Ok(rev) = std::fs::read_to_string(root.join("refs/main")) {
        let p = root.join("snapshots").join(rev.trim());
        if p.is_dir() {
            return Some(p);
        }
    }
    let snaps = root.join("snapshots");
    std::fs::read_dir(&snaps)
        .ok()?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .find(|p| p.is_dir())
}

fn split_with_tokenizer(
    tokenizer: &Tokenizer,
    text: &str,
    max_tokens: usize,
    overlap_tokens: usize,
) -> Vec<(String, usize)> {
    let max_tokens = max_tokens.max(16);
    let overlap_tokens = overlap_tokens.min(max_tokens.saturating_sub(1));
    if text.trim().is_empty() {
        return Vec::new();
    }
    let Ok(encoding) = tokenizer.encode(text, false) else {
        return split_text_heuristic(text, max_tokens, overlap_tokens);
    };
    let offsets = encoding.get_offsets();
    if offsets.is_empty() {
        return Vec::new();
    }
    let step = (max_tokens - overlap_tokens).max(1);
    let mut chunks = Vec::new();
    let mut start_tok = 0usize;
    while start_tok < offsets.len() {
        let end_tok = (start_tok + max_tokens).min(offsets.len());
        let window = &offsets[start_tok..end_tok];
        let mut byte_start = window
            .iter()
            .filter(|&&(a, b)| b > a)
            .map(|&(a, _)| a)
            .min()
            .unwrap_or(0);
        let mut byte_end = window
            .iter()
            .filter(|&&(a, b)| b > a)
            .map(|&(_, b)| b)
            .max()
            .unwrap_or(0);
        byte_start = byte_start.min(text.len());
        byte_end = byte_end.min(text.len());
        while byte_start > 0 && !text.is_char_boundary(byte_start) {
            byte_start -= 1;
        }
        while byte_end < text.len() && !text.is_char_boundary(byte_end) {
            byte_end += 1;
        }
        if byte_end > byte_start {
            let slice = text[byte_start..byte_end].trim();
            if !slice.is_empty() {
                chunks.push((slice.to_string(), end_tok - start_tok));
            }
        }
        if end_tok >= offsets.len() {
            break;
        }
        start_tok += step;
    }
    if chunks.is_empty() {
        split_text_heuristic(text, max_tokens, overlap_tokens)
    } else {
        chunks
    }
}

pub struct OnnxEmbeddingProvider {
    model: Mutex<TextEmbedding>,
    name: String,
    tokenizer: Option<Arc<Tokenizer>>,
    chunk_spec: EmbeddingChunkSpec,
}

impl OnnxEmbeddingProvider {
    /// Initialize with a known model name ("bge-small", "minilm", "nomic")
    pub fn new(model_name: Option<&str>) -> Result<Self> {
        let (selected_model, display_name, fallback_max_tokens) = match model_name {
            Some("minilm") | Some("all-minilm-l6-v2") | Some("Xenova/all-MiniLM-L6-v2") => (
                EmbeddingModel::AllMiniLML6V2,
                "Xenova/all-MiniLM-L6-v2",
                256,
            ),
            Some("nomic") | Some("nomic-embed-text") | Some("nomic-ai/nomic-embed-text-v1.5") => (
                EmbeddingModel::NomicEmbedTextV15,
                "nomic-ai/nomic-embed-text-v1.5",
                8192,
            ),
            None | Some("bge-small" | "bge-small-en-v1.5" | "Xenova/bge-small-en-v1.5") => (
                EmbeddingModel::BGESmallENV15,
                "Xenova/bge-small-en-v1.5",
                512,
            ),
            Some(other) => anyhow::bail!("Unknown ONNX model: {}", other),
        };

        let cache_dir = crate::config::LightMemConfig::config_dir().join("models");
        let model_code = {
            let model_info = TextEmbedding::get_model_info(&selected_model)
                .map_err(|e| anyhow::anyhow!("Unknown model: {}", e))?;
            if crate::config::LightMemConfig::offline_requested() {
                let root = std::env::var_os("HF_HOME")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| cache_dir.clone())
                    .join(format!(
                        "models--{}",
                        model_info.model_code.replace('/', "--")
                    ));
                let revision = std::fs::read_to_string(root.join("refs/main")).context("Offline model cache is missing. Download this model before enabling LIGHTMEM_OFFLINE.")?;
                let snapshot = root.join("snapshots").join(revision.trim());
                for file in std::iter::once(model_info.model_file.as_str())
                    .chain(model_info.additional_files.iter().map(String::as_str))
                    .chain([
                        "tokenizer.json",
                        "config.json",
                        "special_tokens_map.json",
                        "tokenizer_config.json",
                    ])
                {
                    anyhow::ensure!(
                        snapshot.join(file).is_file(),
                        "Offline model asset missing: {}. Download the model first.",
                        file
                    );
                }
            }
            model_info.model_code.clone()
        };
        let _ = std::fs::create_dir_all(&cache_dir);
        ensure_ort_backend();
        let options = TextInitOptions::new(selected_model)
            .with_cache_dir(cache_dir.clone())
            .with_show_download_progress(true);
        let model = TextEmbedding::try_new(options)
            .map_err(|e| anyhow::anyhow!("Failed to initialize ONNX embedding model: {}", e))?;

        let snapshot_dir = resolve_hf_snapshot_dir(&cache_dir, &model_code);
        let (tokenizer, max_input_tokens) = if let Some(ref snap) = snapshot_dir {
            let tok_bytes = std::fs::read(snap.join("tokenizer.json")).unwrap_or_default();
            let cfg_bytes = std::fs::read(snap.join("config.json")).unwrap_or_default();
            let tok_cfg_bytes =
                std::fs::read(snap.join("tokenizer_config.json")).unwrap_or_default();
            let max_toks = detect_max_input_tokens_from_bytes(
                &tok_bytes,
                &cfg_bytes,
                &tok_cfg_bytes,
                fallback_max_tokens,
            );
            let tok = Tokenizer::from_bytes(&tok_bytes).ok().map(|mut t| {
                let _ = t.with_truncation(None);
                Arc::new(t)
            });
            (tok, max_toks)
        } else {
            (None, fallback_max_tokens)
        };

        Ok(Self {
            model: Mutex::new(model),
            name: format!("onnx:{}", display_name),
            tokenizer,
            chunk_spec: EmbeddingChunkSpec::from_max_input_tokens(max_input_tokens),
        })
    }

    /// Load custom ONNX embedding model from local directory containing model.onnx and tokenizer.json
    pub fn new_custom_dir<P: AsRef<Path>>(dir: P) -> Result<Self> {
        let dir = dir.as_ref();
        let onnx_path = if dir.join("model.onnx").exists() {
            dir.join("model.onnx")
        } else if dir.join("model_quantized.onnx").exists() {
            dir.join("model_quantized.onnx")
        } else {
            anyhow::bail!("No model.onnx or model_quantized.onnx found in {:?}", dir);
        };

        let onnx_file = std::fs::read(&onnx_path)
            .with_context(|| format!("Failed to read ONNX model at {:?}", onnx_path))?;

        let tokenizer_file = std::fs::read(dir.join("tokenizer.json"))
            .with_context(|| format!("Failed to read tokenizer.json in {:?}", dir))?;

        let config_file = std::fs::read(dir.join("config.json")).unwrap_or_default();

        let special_tokens_map_file =
            std::fs::read(dir.join("special_tokens_map.json")).unwrap_or_default();

        let tokenizer_config_file =
            std::fs::read(dir.join("tokenizer_config.json")).unwrap_or_default();

        let max_input_tokens = detect_max_input_tokens_from_bytes(
            &tokenizer_file,
            &config_file,
            &tokenizer_config_file,
            512,
        );
        let parsed_tokenizer = Tokenizer::from_bytes(&tokenizer_file).ok().map(|mut t| {
            let _ = t.with_truncation(None);
            Arc::new(t)
        });

        let tokenizer_files = TokenizerFiles {
            tokenizer_file,
            config_file,
            special_tokens_map_file,
            tokenizer_config_file,
        };

        let user_model = UserDefinedEmbeddingModel::new(onnx_file, tokenizer_files);
        ensure_ort_backend();
        let model =
            TextEmbedding::try_new_from_user_defined(user_model, InitOptionsUserDefined::default())
                .map_err(|e| {
                    anyhow::anyhow!("Failed to load custom ONNX model from {:?}: {}", dir, e)
                })?;

        Ok(Self {
            model: Mutex::new(model),
            name: format!("onnx:custom:{}", dir.display()),
            tokenizer: parsed_tokenizer,
            chunk_spec: EmbeddingChunkSpec::from_max_input_tokens(max_input_tokens),
        })
    }
}

impl EmbeddingProvider for OnnxEmbeddingProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn chunk_spec(&self) -> EmbeddingChunkSpec {
        self.chunk_spec
    }

    fn count_tokens(&self, text: &str) -> usize {
        if let Some(ref tok) = self.tokenizer {
            if let Ok(enc) = tok.encode(text, false) {
                return enc.get_ids().len();
            }
        }
        estimate_token_count(text)
    }

    fn split_text_chunks(
        &self,
        text: &str,
        max_tokens: usize,
        overlap_tokens: usize,
    ) -> Vec<(String, usize)> {
        if let Some(ref tok) = self.tokenizer {
            return split_with_tokenizer(tok, text, max_tokens, overlap_tokens);
        }
        split_text_heuristic(text, max_tokens, overlap_tokens)
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let mut guard = self
            .model
            .lock()
            .map_err(|e| anyhow::anyhow!("Mutex lock error: {}", e))?;
        let embs = guard
            .embed(vec![text], None)
            .map_err(|e| anyhow::anyhow!("ONNX inference error: {}", e))?;
        embs.into_iter()
            .next()
            .ok_or_else(|| anyhow::anyhow!("ONNX returned empty embedding"))
    }
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let mut guard = self
            .model
            .lock()
            .map_err(|e| anyhow::anyhow!("Mutex lock error: {}", e))?;
        guard
            .embed(texts, Some(32))
            .map_err(|e| anyhow::anyhow!("ONNX batch inference error: {}", e))
    }
}

#[derive(Clone)]
pub struct OllamaEmbeddingProvider {
    pub url: String,
    pub model: String,
    pub api_key: Option<String>,
    agent: ureq::Agent,
    cached_spec: Arc<Mutex<Option<EmbeddingChunkSpec>>>,
}

impl OllamaEmbeddingProvider {
    pub fn new(url: String, model: String) -> Self {
        Self::with_api_key(url, model, None)
    }

    pub fn with_api_key(url: String, model: String, api_key: Option<String>) -> Self {
        let clean_url = url.trim_end_matches('/').to_string();
        let clean_key = api_key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty() && !k.eq_ignore_ascii_case("none"));
        let agent = crate::services::http::http_agent().clone();
        Self {
            url: clean_url,
            model,
            api_key: clean_key,
            agent,
            cached_spec: Arc::new(Mutex::new(None)),
        }
    }

    fn infer_context_length_from_name(model: &str) -> usize {
        let m = model.to_lowercase();
        if m.contains("minilm") {
            256
        } else if m.contains("bge-small") || m.contains("bge-base") || m.contains("mxbai") {
            512
        } else if m.contains("embeddinggemma") || m.contains("embedding-gemma") {
            2048
        } else if m.contains("nomic") || m.contains("bge-m3") || m.contains("qwen") {
            8192
        } else {
            512
        }
    }

    fn query_ollama_context_length(&self) -> Option<usize> {
        if crate::config::LightMemConfig::offline_requested() {
            return None;
        }
        let endpoint = format!("{}/api/show", self.url);
        let mut req = self
            .agent
            .post(&endpoint)
            .timeout(std::time::Duration::from_secs(2));
        if let Some(ref key) = self.api_key {
            req = req.set(
                "Authorization",
                &crate::models::config::format_auth_header(key),
            );
        }
        let resp = req
            .send_json(serde_json::json!({ "name": &self.model }))
            .ok()?;
        let v: serde_json::Value = resp.into_json().ok()?;
        if let Some(obj) = v.get("model_info").and_then(|m| m.as_object()) {
            for (k, val) in obj {
                if k.ends_with(".context_length") {
                    if let Some(n) = parse_valid_token_limit(Some(val)) {
                        return Some(n);
                    }
                }
            }
        }
        if let Some(params) = v.get("parameters").and_then(|p| p.as_str()) {
            for line in params.lines() {
                let mut parts = line.split_whitespace();
                if parts.next() == Some("num_ctx") {
                    if let Some(raw) = parts.next().and_then(|s| s.parse::<u64>().ok()) {
                        if (32..=131_072).contains(&raw) {
                            return Some(raw as usize);
                        }
                    }
                }
            }
        }
        None
    }

    pub fn is_multimodal_model(&self) -> bool {
        let m = self.model.to_lowercase();
        m.contains("embeddinggemma-2")
            || m.contains("embedding-gemma-2")
            || m.contains("clip")
            || m.contains("multimodal")
    }

    fn post(&self, url: &str) -> ureq::Request {
        let mut req = self
            .agent
            .post(url)
            .timeout(std::time::Duration::from_secs(60));
        if let Some(ref key) = self.api_key {
            req = req.set(
                "Authorization",
                &crate::models::config::format_auth_header(key),
            );
        }
        req
    }
}

#[derive(Serialize)]
struct OllamaEmbedRequest<'a> {
    model: &'a str,
    prompt: &'a str,
}

#[derive(Deserialize)]
struct OllamaEmbedResponse {
    embedding: Option<Vec<f32>>,
    embeddings: Option<Vec<Vec<f32>>>,
}

impl EmbeddingProvider for OllamaEmbeddingProvider {
    fn name(&self) -> &str {
        "ollama"
    }

    fn chunk_spec(&self) -> EmbeddingChunkSpec {
        if let Ok(guard) = self.cached_spec.lock() {
            if let Some(spec) = *guard {
                return spec;
            }
        }
        let max_ctx = self
            .query_ollama_context_length()
            .unwrap_or_else(|| Self::infer_context_length_from_name(&self.model));
        let spec = EmbeddingChunkSpec::from_max_input_tokens(max_ctx);
        if let Ok(mut guard) = self.cached_spec.lock() {
            *guard = Some(spec);
        }
        spec
    }

    fn supports_multimodal(&self) -> bool {
        self.is_multimodal_model()
    }

    fn embed_multimodal(&self, input: &MultimodalInput<'_>) -> Result<Vec<f32>> {
        if (input.image_b64.is_none() && input.audio_b64.is_none()) || !self.is_multimodal_model() {
            return self.embed(input.text);
        }

        let endpoint = format!("{}/api/embed", self.url);
        let mut input_obj = serde_json::Map::new();
        input_obj.insert(
            "text".to_string(),
            serde_json::Value::String(input.text.to_string()),
        );
        if let Some(img) = input.image_b64 {
            input_obj.insert(
                "image".to_string(),
                serde_json::Value::String(img.to_string()),
            );
        } else if let Some(aud) = input.audio_b64 {
            input_obj.insert(
                "audio".to_string(),
                serde_json::Value::String(aud.to_string()),
            );
        }

        let body = serde_json::json!({
            "model": &self.model,
            "input": serde_json::Value::Object(input_obj),
        });

        let req = self.post(&endpoint);

        match req.send_json(&body) {
            Ok(resp) => {
                let parsed: OllamaEmbedResponse = resp.into_json().with_context(|| {
                    format!(
                        "Failed to parse Ollama multimodal response from {}",
                        endpoint
                    )
                })?;
                if let Some(emb) = parsed.embedding {
                    return Ok(emb);
                }
                if let Some(mut embs) = parsed.embeddings {
                    if !embs.is_empty() {
                        return Ok(embs.remove(0));
                    }
                }
                anyhow::bail!("Ollama returned 200 OK but embedding array was empty");
            }
            Err(e) => Err(e)
                .with_context(|| format!("Multimodal embedding request failed at {}", endpoint)),
        }
    }

    fn embed_multimodal_batch(&self, inputs: &[MultimodalInput<'_>]) -> Result<Vec<Vec<f32>>> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        if !self.is_multimodal_model() {
            let texts: Vec<String> = inputs.iter().map(|i| i.text.to_string()).collect();
            return self.embed_batch(&texts);
        }

        let endpoint = format!("{}/api/embed", self.url);
        let input_array: Vec<serde_json::Value> = inputs
            .iter()
            .map(|inp| {
                if inp.image_b64.is_none() && inp.audio_b64.is_none() {
                    serde_json::json!(inp.text)
                } else {
                    let mut obj = serde_json::Map::new();
                    obj.insert(
                        "text".to_string(),
                        serde_json::Value::String(inp.text.to_string()),
                    );
                    if let Some(img) = inp.image_b64 {
                        obj.insert(
                            "image".to_string(),
                            serde_json::Value::String(img.to_string()),
                        );
                    } else if let Some(aud) = inp.audio_b64 {
                        obj.insert(
                            "audio".to_string(),
                            serde_json::Value::String(aud.to_string()),
                        );
                    }
                    serde_json::Value::Object(obj)
                }
            })
            .collect();

        let body = serde_json::json!({
            "model": &self.model,
            "input": input_array,
        });

        let req = self.post(&endpoint);

        match req.send_json(&body) {
            Ok(resp) => {
                let parsed: OllamaEmbedResponse = resp.into_json().with_context(|| {
                    format!(
                        "Failed to parse Ollama batch multimodal response from {}",
                        endpoint
                    )
                })?;
                if let Some(embs) = parsed.embeddings {
                    if embs.len() == inputs.len() {
                        return Ok(embs);
                    }
                }
                inputs
                    .iter()
                    .map(|inp| self.embed_multimodal(inp))
                    .collect()
            }
            Err(e) => Err(e).with_context(|| {
                format!(
                    "Failed to call batch multimodal embedding endpoint at {}",
                    endpoint
                )
            }),
        }
    }

    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        if texts.len() == 1 {
            return Ok(vec![self.embed(&texts[0])?]);
        }
        let endpoint = format!("{}/api/embed", self.url);
        let body = serde_json::json!({
            "model": &self.model,
            "input": texts,
        });
        let req = self.post(&endpoint);
        if let Ok(resp) = req.send_json(&body) {
            if let Ok(parsed) = resp.into_json::<OllamaEmbedResponse>() {
                if let Some(embs) = parsed.embeddings {
                    if embs.len() == texts.len() {
                        return Ok(embs);
                    }
                }
            }
        }
        // Fallback to sequential calls using pooled agent if batch endpoint not present
        texts.iter().map(|t| self.embed(t)).collect()
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        // Try /api/embeddings first
        let endpoint = format!("{}/api/embeddings", self.url);
        let body = OllamaEmbedRequest {
            model: &self.model,
            prompt: text,
        };

        let req = self.post(&endpoint);
        let resp_result = req.send_json(&body);

        match resp_result {
            Ok(resp) => {
                let parsed: OllamaEmbedResponse = resp.into_json().with_context(|| {
                    format!("Failed to parse Ollama response from {}", endpoint)
                })?;

                if let Some(emb) = parsed.embedding {
                    return Ok(emb);
                }
                if let Some(mut embs) = parsed.embeddings {
                    if !embs.is_empty() {
                        return Ok(embs.remove(0));
                    }
                }
                anyhow::bail!("Ollama returned 200 OK but embedding array was empty");
            }
            Err(ureq::Error::Status(404, resp)) => {
                let err_body = resp.into_string().unwrap_or_default();
                let lower_err = err_body.to_lowercase();
                if lower_err.contains("model")
                    && (lower_err.contains("not found") || lower_err.contains("try pulling"))
                {
                    anyhow::bail!(
                        "Ollama model '{}' not found at {}. Have you pulled it with `ollama pull {}`? Details: {}",
                        self.model,
                        self.url,
                        self.model,
                        err_body.trim()
                    );
                }

                // If /api/embeddings failed with 404 because endpoint is missing, try /api/embed (newer Ollama format)
                let alt_endpoint = format!("{}/api/embed", self.url);
                #[derive(Serialize)]
                struct AltRequest<'a> {
                    model: &'a str,
                    input: &'a str,
                }

                let alt_req = self.post(&alt_endpoint);
                let alt_resp_result = alt_req.send_json(&AltRequest {
                    model: &self.model,
                    input: text,
                });

                let alt_resp = match alt_resp_result {
                    Ok(r) => r,
                    Err(ureq::Error::Status(404, alt_err_resp)) => {
                        let alt_err_body = alt_err_resp.into_string().unwrap_or_default();
                        let alt_lower = alt_err_body.to_lowercase();
                        if alt_lower.contains("model")
                            && (alt_lower.contains("not found")
                                || alt_lower.contains("try pulling"))
                        {
                            anyhow::bail!(
                                "Ollama model '{}' not found at {}. Have you pulled it with `ollama pull {}`? Details: {}",
                                self.model,
                                self.url,
                                self.model,
                                alt_err_body.trim()
                            );
                        }
                        anyhow::bail!(
                            "Failed to call Ollama at {} and {}: endpoint not found (404). Details: {}",
                            endpoint,
                            alt_endpoint,
                            if !alt_err_body.trim().is_empty() {
                                alt_err_body.trim()
                            } else {
                                err_body.trim()
                            }
                        );
                    }
                    Err(e) => {
                        return Err(e).with_context(|| {
                            format!(
                                "Failed to call Ollama at {} (and {})",
                                endpoint, alt_endpoint
                            )
                        });
                    }
                };

                let parsed: OllamaEmbedResponse = alt_resp.into_json()?;
                if let Some(mut embs) = parsed.embeddings {
                    if !embs.is_empty() {
                        return Ok(embs.remove(0));
                    }
                }
                anyhow::bail!("Ollama returned invalid response format");
            }
            Err(e) => Err(e).with_context(|| format!("Failed to call Ollama at {}", endpoint)),
        }
    }
}

/// Fallback deterministic 384-dimensional bag-of-words / character n-gram embedding
/// Used when offline, testing, or before an external provider is configured.
#[derive(Clone, Default)]
pub struct HashEmbeddingProvider;

impl EmbeddingProvider for HashEmbeddingProvider {
    fn name(&self) -> &str {
        "hash-fallback"
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        anyhow::ensure!(
            !text.trim().is_empty(),
            "Cannot generate embedding for empty or whitespace-only input"
        );
        const DIMS: usize = 384;
        let mut vec = vec![0.0f32; DIMS];

        // Token n-gram hashing
        for word in text.split_whitespace() {
            let lower = word.to_lowercase();
            let hash = simple_hash(&lower);
            let idx = (hash as usize) % DIMS;
            let sign = if (hash >> 16) & 1 == 1 { 1.0 } else { -1.0 };
            vec[idx] += sign;

            // Bigram character chunks
            let chars: Vec<char> = lower.chars().collect();
            for chunk in chars.windows(2) {
                let s: String = chunk.iter().collect();
                let ch_hash = simple_hash(&s);
                let c_idx = (ch_hash as usize) % DIMS;
                vec[c_idx] += 0.5;
            }
        }

        // L2 normalize
        let norm: f32 = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            for val in vec.iter_mut() {
                *val /= norm;
            }
        }

        Ok(vec)
    }
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut norm_a = 0.0f32;
    let mut norm_b = 0.0f32;

    for i in 0..a.len() {
        dot += a[i] * b[i];
        norm_a += a[i] * a[i];
        norm_b += b[i] * b[i];
    }

    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom == 0.0 {
        0.0
    } else {
        let sim = dot / denom;
        if sim.is_finite() {
            sim.clamp(-1.0, 1.0)
        } else {
            0.0
        }
    }
}

fn simple_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn validate_vector(vector: &[f32]) -> Result<()> {
    anyhow::ensure!(
        !vector.is_empty() && vector.iter().all(|v| v.is_finite()),
        "Embedding must be nonempty and contain only finite values"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cosine_similarity_clamping_and_nan() {
        // Normal vectors
        let a = vec![1.0, 0.0];
        let b = vec![1.0, 0.0];
        assert_eq!(cosine_similarity(&a, &b), 1.0);

        // Opposite vectors
        let c = vec![-1.0, 0.0];
        assert_eq!(cosine_similarity(&a, &c), -1.0);

        // Vector containing NaN should result in 0.0
        let nan_vec = vec![f32::NAN, 1.0];
        assert_eq!(cosine_similarity(&a, &nan_vec), 0.0);

        // Zero vectors
        let zero = vec![0.0, 0.0];
        assert_eq!(cosine_similarity(&a, &zero), 0.0);

        // Mismatched lengths
        let short = vec![1.0];
        assert_eq!(cosine_similarity(&a, &short), 0.0);
    }

    #[test]
    fn test_hash_embedding_provider_rejects_empty_and_whitespace() {
        let provider = HashEmbeddingProvider;
        assert!(provider.embed("").is_err());
        assert!(provider.embed("   \t\n  ").is_err());
        assert!(provider.embed("valid content").is_ok());
    }

    #[test]
    fn test_dynamic_chunk_spec_from_model_metadata() {
        let minilm = detect_max_input_tokens_from_bytes(
            br#"{}"#,
            br#"{"max_position_embeddings": 512}"#,
            br#"{"model_max_length": 256}"#,
            512,
        );
        assert_eq!(minilm, 256);
        let spec_minilm = EmbeddingChunkSpec::from_max_input_tokens(minilm);
        assert!(spec_minilm.chunk_tokens < 256 && spec_minilm.chunk_tokens >= 120);

        let gemma = detect_max_input_tokens_from_bytes(
            br#"{"truncation": {"max_length": 2048}}"#,
            br#"{"max_position_embeddings": 2048}"#,
            br#"{"model_max_length": 1000000000000000019884624838656}"#,
            512,
        );
        assert_eq!(gemma, 2048);
        let spec_gemma = EmbeddingChunkSpec::from_max_input_tokens(gemma);
        assert_eq!(spec_gemma.chunk_tokens, 512);
        assert!(spec_gemma.chunk_tokens > spec_minilm.chunk_tokens);

        let nomic = EmbeddingChunkSpec::from_max_input_tokens(8192);
        assert_eq!(nomic.chunk_tokens, 768);
        assert!(nomic.overlap_tokens < nomic.chunk_tokens);
    }
}
