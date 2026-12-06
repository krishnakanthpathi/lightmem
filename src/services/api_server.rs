use crate::controllers::LightMem;
use crate::models::{
    compute_sha256_hex, decode_base64, detect_mime_and_kind, parse_ttl_duration, AttachmentInput,
    AttachmentMetadata, EntityFilter, ListSort, MemoryStatus, MemoryType,
};
use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachmentPayload {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    pub data_base64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RememberRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<MemoryType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
    #[serde(default)]
    pub supersede: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_entities: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<AttachmentPayload>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallRequest {
    #[serde(default)]
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<MemoryType>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_of: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<NaiveDate>,
    #[serde(default = "default_recall_limit")]
    pub limit: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_similarity: Option<f32>,
    #[serde(default)]
    pub precision: bool,
    #[serde(default)]
    pub multi_hop: bool,
}

impl Default for RecallRequest {
    fn default() -> Self {
        Self {
            query: String::new(),
            category: None,
            tags: Vec::new(),
            session: None,
            entity: None,
            media: None,
            as_of: None,
            date: None,
            limit: default_recall_limit(),
            min_similarity: None,
            precision: false,
            multi_hop: false,
        }
    }
}

fn default_recall_limit() -> usize {
    10
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerRequest {
    pub question: String,
    #[serde(default)]
    pub precision: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reranker: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<MemoryType>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_of: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<NaiveDate>,
    #[serde(default = "default_recall_limit")]
    pub limit: usize,
}

impl Default for AnswerRequest {
    fn default() -> Self {
        Self {
            question: String::new(),
            precision: false,
            reranker: None,
            category: None,
            tags: Vec::new(),
            session: None,
            entity: None,
            as_of: None,
            date: None,
            limit: default_recall_limit(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UpdateRequest {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<MemoryType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
    #[serde(default)]
    pub clear_ttl: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<AttachmentPayload>>,
    #[serde(default)]
    pub refresh_entities: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AutolinkRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_similarity: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConflictsRequest {
    #[serde(default)]
    pub yes: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_similarity: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reranker: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ObserveRequest {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<MemoryType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reranker: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ForgetPayload {
    pub id: Option<String>,
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    pub hard: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkRequest {
    pub source: String,
    pub target: String,
    #[serde(default = "default_relation")]
    pub relation: String,
    #[serde(default = "default_weight")]
    pub weight: f32,
}

fn default_relation() -> String {
    "relates_to".to_string()
}

fn default_weight() -> f32 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlinkRequest {
    pub source: String,
    pub target: String,
    pub relation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ClearPayload {
    pub soft: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillSearchRequest {
    pub query: String,
    #[serde(default = "default_skill_search_limit")]
    pub limit: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_similarity: Option<f32>,
    #[serde(default)]
    pub include_body: bool,
}

fn default_skill_search_limit() -> usize {
    3
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillAddRequest {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub symlink: bool,
    #[serde(default)]
    pub skip_files: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SkillSyncRequest {
    #[serde(default)]
    pub skip_files: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillRemoveRequest {
    pub name: String,
    #[serde(default)]
    pub purge_files: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SkillReindexRequest {
    #[serde(default)]
    pub skip_files: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillListResponse {
    pub meta: crate::models::SkillIndexMeta,
    pub skills: Vec<crate::models::SkillRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillGetResponse {
    pub skill: crate::models::SkillRecord,
    pub file: String,
    pub content: String,
    pub extra_files: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ServerOptions {
    pub host: String,
    pub port: u16,
    pub api_key: Option<String>,
    pub no_auth: bool,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 8080,
            api_key: None,
            no_auth: false,
        }
    }
}

fn decode_attachment_payloads(
    payloads: Option<Vec<AttachmentPayload>>,
) -> std::result::Result<Vec<AttachmentInput>, String> {
    let mut attachments = Vec::new();
    if let Some(atts) = payloads {
        for att in atts {
            let bytes = decode_base64(&att.data_base64)
                .map_err(|e| format!("Invalid base64 attachment: {}", e))?;
            let (inferred_mime, inferred_kind) = detect_mime_and_kind(&att.name, &bytes);
            let mime_type = att.mime.unwrap_or(inferred_mime);
            let sha256 = compute_sha256_hex(&bytes);
            let meta = AttachmentMetadata {
                id: uuid::Uuid::new_v4().to_string(),
                memory_id: String::new(),
                filename: att.name,
                mime_type,
                media_kind: inferred_kind,
                size_bytes: bytes.len() as u64,
                sha256,
                dimensions: None,
                duration_secs: None,
                created_at: Utc::now(),
                data_base64: None,
            };
            attachments.push(AttachmentInput {
                metadata: meta,
                data: bytes,
            });
        }
    }
    Ok(attachments)
}

fn parse_query_tags(query: &HashMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["tag", "tags"] {
        if let Some(raw) = query.get(key) {
            for part in raw.split(',') {
                let t = part.trim();
                if !t.is_empty()
                    && !out
                        .iter()
                        .any(|existing: &String| existing.eq_ignore_ascii_case(t))
                {
                    out.push(t.to_string());
                }
            }
        }
    }
    out
}

fn url_decode(s: &str) -> Result<String> {
    let mut result = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let h1 = bytes.next().context("Incomplete percent escape")?;
            let h2 = bytes.next().context("Incomplete percent escape")?;
            let hex = [h1, h2];
            result.push(
                u8::from_str_radix(std::str::from_utf8(&hex)?, 16)
                    .context("Invalid percent escape")?,
            );
        } else if b == b'+' {
            result.push(b' ');
        } else {
            result.push(b);
        }
    }
    String::from_utf8(result).context("Query parameter is not valid UTF-8")
}

fn parse_query_params(query: &str) -> Result<HashMap<String, String>> {
    let mut params = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let key = url_decode(k)?;
        anyhow::ensure!(
            !params.contains_key(&key),
            "Duplicate query parameter: {}",
            key
        );
        params.insert(key, url_decode(v)?);
    }
    Ok(params)
}

fn query_value<T: std::str::FromStr>(
    query: &HashMap<String, String>,
    key: &str,
) -> Result<Option<T>> {
    query
        .get(key)
        .map(|value| {
            value
                .parse()
                .map_err(|_| anyhow::anyhow!("Invalid '{}' filter", key))
        })
        .transpose()
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let a_bytes = a.as_bytes();
    let b_bytes = b.as_bytes();
    if a_bytes.len() != b_bytes.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a_bytes.iter().zip(b_bytes) {
        diff |= x ^ y;
    }
    diff == 0
}

fn authorized(headers: &HashMap<String, String>, expected_key: Option<&str>) -> bool {
    let Some(expected) = expected_key else {
        return true;
    };
    headers
        .get("authorization")
        .map(|h| {
            let token = h.trim();
            let token = if token.to_ascii_lowercase().starts_with("bearer ") {
                token[7..].trim()
            } else {
                token
            };
            constant_time_eq(token, expected)
        })
        .or_else(|| {
            headers
                .get("x-api-key")
                .map(|k| constant_time_eq(k.trim(), expected))
        })
        .unwrap_or(false)
}

struct HttpRequest {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream, key: Option<&str>) -> Result<Option<HttpRequest>> {
    let mut reader = BufReader::new(stream);
    let mut req_line = String::new();
    if reader.by_ref().take(8193).read_line(&mut req_line)? == 0 {
        return Ok(None);
    }
    anyhow::ensure!(
        req_line.len() <= 8192 && req_line.ends_with('\n'),
        "Request line too large"
    );
    let req_line = req_line.trim_end();
    if req_line.is_empty() {
        return Ok(None);
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let full_path = parts.next().unwrap_or("/").to_string();

    let (path_str, query_str) = match full_path.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (full_path.as_str(), None),
    };
    let path = path_str.to_string();
    let query = query_str
        .map(parse_query_params)
        .transpose()?
        .unwrap_or_default();

    let mut headers = HashMap::new();
    let mut content_length: usize = 0;
    let mut header_bytes = 0usize;
    loop {
        let mut line = String::new();
        let n = reader.by_ref().take(8193).read_line(&mut line)?;
        header_bytes += n;
        anyhow::ensure!(
            line.len() <= 8192 && header_bytes <= 65536,
            "Request headers too large"
        );
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_lowercase();
            let val = v.trim().to_string();
            anyhow::ensure!(!headers.contains_key(&key), "Duplicate request header");
            anyhow::ensure!(
                key != "transfer-encoding",
                "Transfer-Encoding is not supported"
            );
            if key == "content-length" {
                content_length = val.parse().context("Invalid Content-Length")?;
            }
            headers.insert(key, val);
        }
    }

    if content_length > 64 * 1024 * 1024 {
        anyhow::bail!("Payload Too Large: content length exceeds 64MB");
    }

    // Authenticate before allocating or reading potentially large request bodies.
    let should_read = authorized(&headers, key);
    let mut body = vec![0u8; if should_read { content_length } else { 0 }];
    if !body.is_empty() {
        reader.read_exact(&mut body)?;
    }

    Ok(Some(HttpRequest {
        method,
        path,
        query,
        headers,
        body,
    }))
}

fn send_response(
    mut stream: TcpStream,
    status_code: u16,
    status_text: &str,
    content_type: &str,
    body: &[u8],
) {
    let header = format!(
        "HTTP/1.1 {} {}\r\n\
         Content-Type: {}\r\n\
         Content-Length: {}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Cache-Control: no-store\r\n\
         Content-Security-Policy: default-src 'none'; frame-ancestors 'none'; base-uri 'none'\r\n\
         Referrer-Policy: no-referrer\r\n\
         Connection: close\r\n\r\n",
        status_code,
        status_text,
        content_type,
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

fn send_json<T: Serialize>(stream: TcpStream, status_code: u16, status_text: &str, data: &T) {
    match serde_json::to_vec(data) {
        Ok(bytes) => send_response(
            stream,
            status_code,
            status_text,
            "application/json; charset=utf-8",
            &bytes,
        ),
        Err(e) => {
            let err = serde_json::json!({ "error": format!("Serialization error: {}", e) });
            let bytes = serde_json::to_vec(&err).unwrap_or_default();
            send_response(
                stream,
                500,
                "Internal Server Error",
                "application/json; charset=utf-8",
                &bytes,
            );
        }
    }
}

fn send_error(stream: TcpStream, status_code: u16, status_text: &str, message: &str) {
    let err = serde_json::json!({ "error": message });
    send_json(stream, status_code, status_text, &err);
}

fn handle_connection(
    mut stream: TcpStream,
    controller: &Arc<LightMem>,
    effective_api_key: Option<&str>,
) {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(30)));

    let req = match read_request(&mut stream, effective_api_key) {
        Ok(Some(req)) => req,
        Ok(None) => return,
        Err(e) => {
            send_error(stream, 400, "Bad Request", &e.to_string());
            return;
        }
    };

    if let Some(origin) = req.headers.get("origin") {
        let host = req.headers.get("host");
        let allowed_http = host.map(|h| format!("http://{}", h));
        let allowed_https = host.map(|h| format!("https://{}", h));
        let is_allowed = allowed_http.as_deref() == Some(origin.as_str())
            || allowed_https.as_deref() == Some(origin.as_str());
        if !is_allowed {
            send_error(
                stream,
                403,
                "Forbidden",
                "Cross-origin requests are not allowed",
            );
            return;
        }
    }
    if let Ok(address) = stream.local_addr() {
        if address.ip().is_loopback() {
            let allowed = [
                format!("127.0.0.1:{}", address.port()),
                format!("localhost:{}", address.port()),
                format!("[::1]:{}", address.port()),
            ];
            if req
                .headers
                .get("host")
                .is_some_and(|host| !allowed.contains(host))
            {
                send_error(stream, 403, "Forbidden", "Invalid Host for loopback server");
                return;
            }
        }
    }

    if req.method == "OPTIONS" {
        send_response(stream, 204, "No Content", "text/plain", b"");
        return;
    }

    // Health check endpoint is accessible without authentication
    let is_health = req.method == "GET" && (req.path == "/v1/health" || req.path == "/health");

    if !authorized(&req.headers, effective_api_key) && !is_health {
        send_error(
            stream,
            401,
            "Unauthorized",
            "Unauthorized: invalid or missing API key",
        );
        return;
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/v1/health") | ("GET", "/health") => {
            let res = serde_json::json!({
                "status": "ok",
                "version": env!("CARGO_PKG_VERSION"),
            });
            send_json(stream, 200, "OK", &res);
        }

        ("GET", "/v1/context") | ("GET", "/context") => {
            let res = serde_json::json!({
                "db_path": controller.db_path(),
                "context": controller.storage().source_context(),
            });
            send_json(stream, 200, "OK", &res);
        }

        ("GET", "/v1/stats") | ("GET", "/stats") => match controller.stats() {
            Ok(stats) => send_json(stream, 200, "OK", &stats),
            Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
        },

        ("GET", "/v1/links") => {
            let result = req
                .query
                .get("id")
                .context("Missing memory id")
                .and_then(|id| controller.get(id)?.context("Memory not found"))
                .and_then(|m| controller.get_links(&m.id));
            match result {
                Ok(links) => send_json(stream, 200, "OK", &links),
                Err(e) => send_error(stream, 400, "Bad Request", &e.to_string()),
            }
        }

        ("GET", "/v1/attachment") => {
            let result = (|| -> Result<_> {
                let memory = req.query.get("memory").context("Missing memory id")?;
                let id = req.query.get("id").context("Missing attachment id")?;
                controller
                    .get_attachments_data(memory)?
                    .into_iter()
                    .find(|(m, _)| &m.id == id)
                    .context("Attachment not found")
            })();
            match result {
                Ok((_, data)) => {
                    send_response(stream, 200, "OK", "application/octet-stream", &data)
                }
                Err(e) => send_error(stream, 404, "Not Found", &e.to_string()),
            }
        }

        ("POST", "/v1/remember") | ("POST", "/remember") => {
            let payload: RememberRequest = match serde_json::from_slice(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    send_error(stream, 400, "Bad Request", &format!("Invalid JSON: {}", e));
                    return;
                }
            };

            let attachments = match decode_attachment_payloads(payload.attachments) {
                Ok(atts) => atts,
                Err(msg) => {
                    send_error(stream, 400, "Bad Request", &msg);
                    return;
                }
            };

            let duration = match payload.ttl.as_deref().map(parse_ttl_duration).transpose() {
                Ok(d) => d,
                Err(e) => {
                    send_error(stream, 400, "Bad Request", &format!("Invalid TTL: {}", e));
                    return;
                }
            };

            let extract_entities = !payload.no_entities.unwrap_or(false);

            match controller.remember_with_attachment_inputs(
                payload.content.as_deref(),
                attachments,
                false,
                extract_entities,
                None,
                payload.category,
                payload.title,
                payload.tags.unwrap_or_default(),
                payload.confidence,
                duration,
                payload.supersede,
                payload.source,
            ) {
                Ok((memory, conflicts, warning)) => {
                    let mut value = serde_json::to_value(memory).unwrap_or_default();
                    value["conflicts"] = serde_json::json!(conflicts);
                    value["superseded"] = serde_json::json!(payload.supersede);
                    if let Some(warning) = warning {
                        value["warning"] = serde_json::json!(warning);
                        value["warnings"] = serde_json::json!([warning]);
                    }
                    send_json(stream, 200, "OK", &value);
                }
                Err(e) => send_error(stream, 400, "Bad Request", &e.to_string()),
            }
        }

        ("POST", "/v1/update")
        | ("PUT", "/v1/update")
        | ("PATCH", "/v1/update")
        | ("POST", "/update") => {
            let payload: UpdateRequest = match serde_json::from_slice(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    send_error(stream, 400, "Bad Request", &format!("Invalid JSON: {}", e));
                    return;
                }
            };
            let new_expired_at = if payload.clear_ttl {
                Some(None)
            } else {
                match payload.ttl.as_deref().map(parse_ttl_duration).transpose() {
                    Ok(Some(dur)) => Some(Some(Utc::now() + dur)),
                    Ok(None) => None,
                    Err(e) => {
                        send_error(stream, 400, "Bad Request", &format!("Invalid TTL: {}", e));
                        return;
                    }
                }
            };
            let attachments = match decode_attachment_payloads(payload.attachments) {
                Ok(atts) => atts,
                Err(msg) => {
                    send_error(stream, 400, "Bad Request", &msg);
                    return;
                }
            };
            match controller.update_memory_full(
                &payload.id,
                payload.content.as_deref(),
                payload.title.as_deref(),
                payload.category,
                payload.tags,
                payload.add_tags,
                payload.remove_tags,
                payload.confidence,
                payload.provenance.as_deref(),
                new_expired_at,
                attachments,
                payload.refresh_entities,
            ) {
                Ok(updated) => send_json(stream, 200, "OK", &updated),
                Err(e) => send_error(stream, 400, "Bad Request", &e.to_string()),
            }
        }

        ("POST", "/v1/recall") | ("POST", "/recall") => {
            let payload: RecallRequest = match serde_json::from_slice(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    send_error(stream, 400, "Bad Request", &format!("Invalid JSON: {}", e));
                    return;
                }
            };

            let req_limit = if payload.limit == 0 {
                10
            } else {
                payload.limit
            };
            if payload.precision || req_limit > 1000 {
                send_error(stream, 400, "Bad Request", "Recall returns ranked memories. Use /v1/answer for precision answers; limit must not exceed 1000.");
                return;
            }
            let entity_filter = match payload
                .entity
                .as_deref()
                .map(EntityFilter::parse)
                .transpose()
            {
                Ok(ef) => ef,
                Err(e) => {
                    send_error(stream, 400, "Bad Request", &e);
                    return;
                }
            };
            let fetch_limit = if payload.media.is_some() {
                req_limit.max(100)
            } else {
                req_limit
            };

            match controller.recall_filtered(
                &payload.query,
                payload.category,
                payload.as_of,
                payload.date,
                &payload.tags,
                payload.session.as_deref(),
                entity_filter.as_ref(),
                fetch_limit,
                payload.min_similarity,
                payload.multi_hop,
            ) {
                Ok(mut results) => {
                    if let Some(ref media) = payload.media {
                        let k = media.trim().to_lowercase();
                        results.retain(|r| {
                            !r.memory.attachments.is_empty()
                                && (k == "any"
                                    || k == "all"
                                    || r.memory.attachments.iter().any(|a| {
                                        a.media_kind.eq_ignore_ascii_case(&k)
                                            || a.mime_type.eq_ignore_ascii_case(&k)
                                    }))
                        });
                    }
                    results.truncate(req_limit);
                    send_json(stream, 200, "OK", &results);
                }
                Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
            }
        }

        ("POST", "/v1/answer") | ("POST", "/answer") => {
            let payload: AnswerRequest = match serde_json::from_slice(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    send_error(stream, 400, "Bad Request", &format!("Invalid JSON: {}", e));
                    return;
                }
            };
            let entity_filter = match payload
                .entity
                .as_deref()
                .map(EntityFilter::parse)
                .transpose()
            {
                Ok(ef) => ef,
                Err(e) => {
                    send_error(stream, 400, "Bad Request", &e);
                    return;
                }
            };

            let reranker = if payload.precision {
                payload.reranker.as_deref().or(Some("onnx"))
            } else {
                payload.reranker.as_deref()
            };

            match controller.answer_with_filters(
                &payload.question,
                payload.category,
                payload.as_of,
                payload.date,
                &payload.tags,
                payload.session.as_deref(),
                entity_filter.as_ref(),
                payload.limit,
                reranker,
            ) {
                Ok(result) => send_json(stream, 200, "OK", &result),
                Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
            }
        }

        ("GET", "/v1/list") | ("GET", "/list") => {
            let result = (|| -> Result<_> {
                let limit = query_value::<usize>(&req.query, "limit")?.unwrap_or(20);
                let mut offset = query_value::<usize>(&req.query, "offset")?.unwrap_or(0);
                anyhow::ensure!(
                    (1..=1000).contains(&limit),
                    "Limit must be between 1 and 1000"
                );
                if let Some(page) = query_value::<usize>(&req.query, "page")? {
                    anyhow::ensure!(page > 0, "Page must be positive");
                    offset = (page - 1)
                        .checked_mul(limit)
                        .context("Pagination overflow")?;
                }
                anyhow::ensure!(offset <= i64::MAX as usize, "Pagination offset too large");
                let category =
                    query_value(&req.query, "category")?.or(query_value(&req.query, "type")?);
                let status = if req.query.get("status").is_some_and(|s| s == "all") {
                    None
                } else {
                    Some(query_value(&req.query, "status")?.unwrap_or(MemoryStatus::Active))
                };
                let date = query_value::<NaiveDate>(&req.query, "date")?;
                let as_of = query_value::<DateTime<Utc>>(&req.query, "as_of")?;
                anyhow::ensure!(
                    date.is_none() || as_of.is_none(),
                    "Choose date or as_of, not both"
                );
                let tags = parse_query_tags(&req.query);
                let session = req.query.get("session").map(String::as_str);
                let entity = req
                    .query
                    .get("entity")
                    .map(|e| EntityFilter::parse(e).map_err(|msg| anyhow::anyhow!(msg)))
                    .transpose()?;
                let sort = query_value::<ListSort>(&req.query, "sort")?.unwrap_or(ListSort::Newest);
                controller.list_filtered_full(
                    category,
                    status,
                    as_of,
                    date,
                    req.query.get("media").map(String::as_str),
                    &tags,
                    session,
                    entity.as_ref(),
                    sort,
                    limit,
                    offset,
                )
            })();
            match result {
                Ok(page) => send_json(stream, 200, "OK", &page),
                Err(e) => send_error(stream, 400, "Bad Request", &e.to_string()),
            }
        }

        ("GET", "/v1/get") | ("GET", "/get") | ("GET", "/v1/inspect") | ("GET", "/inspect") => {
            let term = req
                .query
                .get("id")
                .or_else(|| req.query.get("term"))
                .map(String::as_str);
            let Some(term) = term else {
                send_error(
                    stream,
                    400,
                    "Bad Request",
                    "Missing 'id' or 'term' query parameter",
                );
                return;
            };

            match controller.get(term) {
                Ok(Some(mem)) => send_json(stream, 200, "OK", &mem),
                Ok(None) => send_error(stream, 404, "Not Found", "Memory record not found"),
                Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
            }
        }

        ("DELETE", "/v1/forget")
        | ("POST", "/v1/forget")
        | ("DELETE", "/forget")
        | ("POST", "/forget") => {
            let payload: ForgetPayload = if !req.body.is_empty() {
                match serde_json::from_slice(&req.body) {
                    Ok(payload) => payload,
                    Err(_) => {
                        send_error(stream, 400, "Bad Request", "Invalid forget request");
                        return;
                    }
                }
            } else {
                ForgetPayload {
                    id: req.query.get("id").cloned(),
                    all: req
                        .query
                        .get("all")
                        .map(|v| v == "true" || v == "1")
                        .unwrap_or(false),
                    hard: req
                        .query
                        .get("hard")
                        .map(|v| v == "true" || v == "1")
                        .unwrap_or(false),
                }
            };

            if payload.all {
                match controller.clear_all(payload.hard) {
                    Ok(count) => {
                        let res = serde_json::json!({ "success": true, "deleted": count });
                        send_json(stream, 200, "OK", &res);
                    }
                    Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
                }
            } else if let Some(ref id) = payload.id {
                match controller.forget(id, payload.hard) {
                    Ok(ok) => {
                        let res =
                            serde_json::json!({ "success": ok, "deleted": if ok { 1 } else { 0 } });
                        send_json(stream, 200, "OK", &res);
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        if msg.contains("Ambiguous memory ID") || msg.contains("Multiple memories")
                        {
                            send_error(stream, 409, "Conflict", &msg);
                        } else if msg.contains("cannot be empty") {
                            send_error(stream, 400, "Bad Request", &msg);
                        } else {
                            send_error(stream, 500, "Internal Server Error", &msg);
                        }
                    }
                }
            } else {
                send_error(
                    stream,
                    400,
                    "Bad Request",
                    "Missing 'id' or 'all' in forget request",
                );
            }
        }

        ("POST", "/v1/link") | ("POST", "/link") => {
            let payload: LinkRequest = match serde_json::from_slice(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    send_error(stream, 400, "Bad Request", &format!("Invalid JSON: {}", e));
                    return;
                }
            };

            match controller.link(
                &payload.source,
                &payload.target,
                Some(&payload.relation),
                Some(payload.weight),
            ) {
                Ok((src_id, dst_id)) => {
                    let res = serde_json::json!({
                        "source_id": src_id,
                        "target_id": dst_id,
                        "relation": payload.relation,
                        "weight": payload.weight,
                    });
                    send_json(stream, 200, "OK", &res);
                }
                Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
            }
        }

        ("POST", "/v1/unlink") | ("POST", "/unlink") => {
            let payload: UnlinkRequest = match serde_json::from_slice(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    send_error(stream, 400, "Bad Request", &format!("Invalid JSON: {}", e));
                    return;
                }
            };

            match controller.unlink(
                &payload.source,
                &payload.target,
                payload.relation.as_deref(),
            ) {
                Ok(unlinked) => {
                    let res = serde_json::json!({ "unlinked": unlinked });
                    send_json(stream, 200, "OK", &res);
                }
                Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
            }
        }

        ("GET", "/v1/related") | ("GET", "/related") => {
            let id = req.query.get("id").map(String::as_str);
            let hops = req
                .query
                .get("hops")
                .and_then(|v| v.parse().ok())
                .unwrap_or(2);
            let Some(id) = id else {
                send_error(stream, 400, "Bad Request", "Missing 'id' query parameter");
                return;
            };

            match controller.related(id, hops) {
                Ok(related) => send_json(stream, 200, "OK", &related),
                Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
            }
        }

        ("GET", "/v1/graph") | ("GET", "/graph") => {
            let focus = req.query.get("focus").map(String::as_str);
            let hops = req.query.get("hops").and_then(|v| v.parse().ok());

            match controller.graph(focus, hops) {
                Ok(graph) => send_json(stream, 200, "OK", &graph),
                Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
            }
        }

        ("POST", "/v1/clear") | ("POST", "/clear") => {
            if !req
                .body
                .iter()
                .find(|b| !b.is_ascii_whitespace())
                .is_some_and(|b| *b == b'{')
            {
                send_error(
                    stream,
                    400,
                    "Bad Request",
                    "Clear requires an explicit JSON object",
                );
                return;
            }
            let payload: ClearPayload = match serde_json::from_slice(&req.body) {
                Ok(payload) => payload,
                Err(_) => {
                    send_error(stream, 400, "Bad Request", "Supply an explicit {\"soft\":true} to archive or {\"soft\":false} to permanently clear this vault");
                    return;
                }
            };

            match controller.clear_all(!payload.soft) {
                Ok(cleared) => {
                    let res = serde_json::json!({ "cleared": cleared });
                    send_json(stream, 200, "OK", &res);
                }
                Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
            }
        }

        ("GET", "/v1/tags") | ("GET", "/tags") => {
            let query_str = req.query.get("q").map(|s| s.trim().to_lowercase());
            match controller.get_all_tags() {
                Ok(mut tags) => {
                    if let Some(ref q) = query_str {
                        if !q.is_empty() {
                            tags.retain(|(t, _)| t.contains(q));
                        }
                    }
                    let items: Vec<serde_json::Value> = tags
                        .into_iter()
                        .map(|(tag, count)| serde_json::json!({ "tag": tag, "count": count }))
                        .collect();
                    send_json(stream, 200, "OK", &items);
                }
                Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
            }
        }

        ("GET", "/v1/entities") | ("GET", "/entities") => {
            let name = req.query.get("name").map(String::as_str);
            let val = req.query.get("val").map(String::as_str);
            let want_memories = req
                .query
                .get("memories")
                .is_some_and(|v| v == "true" || v == "1");
            if val.is_some() || want_memories {
                let Some(entity_name) = name.filter(|s| !s.trim().is_empty()) else {
                    send_error(
                        stream,
                        400,
                        "Bad Request",
                        "Entity 'name' query parameter is required when requesting memories",
                    );
                    return;
                };
                match controller.find_by_entity(entity_name, val) {
                    Ok(records) => send_json(stream, 200, "OK", &records),
                    Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
                }
            } else {
                match controller.list_entities(name) {
                    Ok(list) => send_json(stream, 200, "OK", &list),
                    Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
                }
            }
        }

        ("POST", "/v1/deduplicate") | ("POST", "/deduplicate") => match controller.deduplicate() {
            Ok(merged) => {
                let res = serde_json::json!({ "merged": merged });
                send_json(stream, 200, "OK", &res);
            }
            Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
        },

        ("POST", "/v1/autolink") | ("POST", "/autolink") => {
            let payload: AutolinkRequest = if req.body.is_empty() {
                AutolinkRequest::default()
            } else {
                match serde_json::from_slice(&req.body) {
                    Ok(p) => p,
                    Err(e) => {
                        send_error(stream, 400, "Bad Request", &format!("Invalid JSON: {}", e));
                        return;
                    }
                }
            };
            match controller
                .autolink(payload.min_similarity)
                .and_then(|new_links| Ok((new_links, controller.graph(None, None)?)))
            {
                Ok((new_links, snap)) => {
                    let res = serde_json::json!({
                        "new_links": new_links,
                        "nodes": snap.nodes.len(),
                        "edges": snap.edges.len(),
                    });
                    send_json(stream, 200, "OK", &res);
                }
                Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
            }
        }

        ("POST", "/v1/conflicts") | ("POST", "/conflicts") => {
            let payload: ConflictsRequest = if req.body.is_empty() {
                ConflictsRequest::default()
            } else {
                match serde_json::from_slice(&req.body) {
                    Ok(p) => p,
                    Err(e) => {
                        send_error(stream, 400, "Bad Request", &format!("Invalid JSON: {}", e));
                        return;
                    }
                }
            };
            let min_sim = payload
                .min_similarity
                .unwrap_or(crate::models::DEFAULT_CONFLICT_SIMILARITY);
            match controller.find_conflicts_with_options(
                payload.yes,
                min_sim,
                payload.reranker.as_deref(),
            ) {
                Ok(conflicts) => send_json(stream, 200, "OK", &conflicts),
                Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
            }
        }

        ("POST", "/v1/observe") | ("POST", "/observe") => {
            let payload: ObserveRequest = match serde_json::from_slice(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    send_error(stream, 400, "Bad Request", &format!("Invalid JSON: {}", e));
                    return;
                }
            };
            match controller.observe_and_extract(
                &payload.text,
                payload.category,
                payload.tags.as_deref(),
                payload.confidence,
                payload.reranker.as_deref(),
            ) {
                Ok(candidates) => {
                    if payload.dry_run || candidates.is_empty() {
                        let res = serde_json::json!({
                            "dry_run": payload.dry_run,
                            "candidates": candidates,
                            "saved": Vec::<serde_json::Value>::new(),
                        });
                        send_json(stream, 200, "OK", &res);
                    } else {
                        match controller.save_observed_candidates(&candidates) {
                            Ok(saved) => {
                                let res = serde_json::json!({
                                    "dry_run": false,
                                    "candidates": candidates,
                                    "saved": saved,
                                });
                                send_json(stream, 200, "OK", &res);
                            }
                            Err(e) => {
                                send_error(stream, 500, "Internal Server Error", &e.to_string())
                            }
                        }
                    }
                }
                Err(e) => send_error(stream, 400, "Bad Request", &e.to_string()),
            }
        }

        ("POST", "/v1/skills/search") | ("POST", "/skills/search") => {
            let payload: SkillSearchRequest = match serde_json::from_slice(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    send_error(stream, 400, "Bad Request", &format!("Invalid JSON: {}", e));
                    return;
                }
            };
            match controller.open_skills().and_then(|sc| {
                sc.search(
                    &payload.query,
                    payload.limit,
                    payload.min_similarity,
                    payload.include_body,
                )
            }) {
                Ok(hits) => send_json(stream, 200, "OK", &hits),
                Err(e) => send_error(stream, 400, "Bad Request", &e.to_string()),
            }
        }

        ("GET", "/v1/skills/list") | ("GET", "/skills/list") => {
            match controller.open_skills().and_then(|sc| sc.list()) {
                Ok((skills, meta)) => {
                    send_json(stream, 200, "OK", &SkillListResponse { meta, skills })
                }
                Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
            }
        }

        ("GET", "/v1/skills/get") | ("GET", "/skills/get") => {
            let Some(name) = req.query.get("name").map(String::as_str) else {
                send_error(stream, 400, "Bad Request", "Missing 'name' query parameter");
                return;
            };
            let rel_file = req.query.get("file").map(String::as_str);
            match controller
                .open_skills()
                .and_then(|sc| sc.get(name, rel_file))
            {
                Ok((skill, content, extra_files)) => send_json(
                    stream,
                    200,
                    "OK",
                    &SkillGetResponse {
                        skill,
                        file: rel_file.unwrap_or("SKILL.md").to_string(),
                        content,
                        extra_files,
                    },
                ),
                Err(e) => send_error(stream, 404, "Not Found", &e.to_string()),
            }
        }

        ("POST", "/v1/skills/add") | ("POST", "/skills/add") => {
            let payload: SkillAddRequest = match serde_json::from_slice(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    send_error(stream, 400, "Bad Request", &format!("Invalid JSON: {}", e));
                    return;
                }
            };
            let opts = crate::models::SkillAddOptions {
                name: payload.name,
                symlink: payload.symlink,
                skip_files: payload.skip_files,
                ..crate::models::SkillAddOptions::default()
            };
            match controller.open_skills().and_then(|sc| {
                let rec = sc.add_folder(std::path::Path::new(&payload.path), opts)?;
                let extractor = sc.keyword_extractor_label();
                Ok((rec, extractor, sc.db_path().to_path_buf()))
            }) {
                Ok((skill, keyword_extractor, db_path)) => send_json(
                    stream,
                    200,
                    "OK",
                    &serde_json::json!({
                        "skill": skill,
                        "keyword_extractor": keyword_extractor,
                        "skills_db": db_path,
                    }),
                ),
                Err(e) => send_error(stream, 400, "Bad Request", &e.to_string()),
            }
        }

        ("POST", "/v1/skills/sync") | ("POST", "/skills/sync") => {
            let payload: SkillSyncRequest = if req.body.is_empty() {
                SkillSyncRequest::default()
            } else {
                match serde_json::from_slice(&req.body) {
                    Ok(p) => p,
                    Err(e) => {
                        send_error(stream, 400, "Bad Request", &format!("Invalid JSON: {}", e));
                        return;
                    }
                }
            };
            let opts = crate::models::SkillAddOptions {
                skip_files: payload.skip_files,
                ..crate::models::SkillAddOptions::default()
            };
            match controller.open_skills().and_then(|sc| sc.sync(opts)) {
                Ok(report) => send_json(stream, 200, "OK", &report),
                Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
            }
        }

        ("POST", "/v1/skills/remove") | ("POST", "/skills/remove") => {
            let payload: SkillRemoveRequest = match serde_json::from_slice(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    send_error(stream, 400, "Bad Request", &format!("Invalid JSON: {}", e));
                    return;
                }
            };
            match controller
                .open_skills()
                .and_then(|sc| sc.remove(&payload.name, payload.purge_files))
            {
                Ok(removed) => send_json(
                    stream,
                    200,
                    "OK",
                    &serde_json::json!({
                        "name": payload.name,
                        "removed": removed,
                        "purged_files": payload.purge_files,
                    }),
                ),
                Err(e) => send_error(stream, 400, "Bad Request", &e.to_string()),
            }
        }

        ("POST", "/v1/skills/reindex") | ("POST", "/skills/reindex") => {
            let payload: SkillReindexRequest = if req.body.is_empty() {
                SkillReindexRequest::default()
            } else {
                match serde_json::from_slice(&req.body) {
                    Ok(p) => p,
                    Err(e) => {
                        send_error(stream, 400, "Bad Request", &format!("Invalid JSON: {}", e));
                        return;
                    }
                }
            };
            match controller.open_skills().and_then(|sc| {
                let count = sc.reindex(payload.skip_files)?;
                let extractor = sc.keyword_extractor_label();
                Ok((count, extractor))
            }) {
                Ok((reindexed, keyword_extractor)) => send_json(
                    stream,
                    200,
                    "OK",
                    &serde_json::json!({
                        "reindexed": reindexed,
                        "keyword_extractor": keyword_extractor,
                    }),
                ),
                Err(e) => send_error(stream, 500, "Internal Server Error", &e.to_string()),
            }
        }

        _ => {
            send_error(
                stream,
                404,
                "Not Found",
                &format!("Endpoint not found: {} {}", req.method, req.path),
            );
        }
    }
}

#[derive(Debug, Clone)]
pub struct NetworkEndpoint {
    pub label: &'static str,
    pub ip: std::net::Ipv4Addr,
    pub if_name: String,
}

#[cfg(unix)]
pub fn discover_host_endpoints() -> Vec<NetworkEndpoint> {
    let mut endpoints = Vec::new();
    let mut seen_ips = std::collections::HashSet::new();

    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 || ifap.is_null() {
            return endpoints;
        }
        let mut curr = ifap;
        while !curr.is_null() {
            let ifa = *curr;
            if !ifa.ifa_addr.is_null() && (*ifa.ifa_addr).sa_family as i32 == libc::AF_INET {
                let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                let ip_u32 = u32::from_be(sin.sin_addr.s_addr);
                let ip = std::net::Ipv4Addr::from(ip_u32);
                let name = if !ifa.ifa_name.is_null() {
                    std::ffi::CStr::from_ptr(ifa.ifa_name)
                        .to_string_lossy()
                        .into_owned()
                } else {
                    String::new()
                };

                let lower_name = name.to_lowercase();
                if !lower_name.starts_with("docker")
                    && !lower_name.starts_with("br-")
                    && !lower_name.starts_with("veth")
                    && seen_ips.insert(ip)
                {
                    let octets = ip.octets();
                    let is_tailscale = (octets[0] == 100 && (64..=127).contains(&octets[1]))
                        || lower_name.contains("tailscale");

                    let label = if ip.is_loopback() {
                        "Localhost"
                    } else if is_tailscale {
                        "Tailscale"
                    } else if ip.is_private() {
                        "Local LAN"
                    } else {
                        "Public / WAN"
                    };

                    endpoints.push(NetworkEndpoint {
                        label,
                        ip,
                        if_name: name,
                    });
                }
            }
            curr = ifa.ifa_next;
        }
        libc::freeifaddrs(ifap);
    }

    endpoints.sort_by_key(|e| match e.label {
        "Localhost" => 0,
        "Tailscale" => 1,
        "Local LAN" => 2,
        _ => 3,
    });

    endpoints
}

#[cfg(not(unix))]
pub fn discover_host_endpoints() -> Vec<NetworkEndpoint> {
    vec![NetworkEndpoint {
        label: "Localhost",
        ip: std::net::Ipv4Addr::new(127, 0, 0, 1),
        if_name: "lo".to_string(),
    }]
}

pub fn serve_api(controller: Arc<LightMem>, options: ServerOptions) -> Result<()> {
    let bind_addr = format!("{}:{}", options.host, options.port);
    let listener = TcpListener::bind(&bind_addr)
        .with_context(|| format!("Failed to bind LightMem backend server to {}", bind_addr))?;

    let effective_key = if options.no_auth {
        None
    } else if let Some(k) = options.api_key {
        let trimmed = k.trim().to_string();
        anyhow::ensure!(
            !trimmed.is_empty(),
            "API key cannot be blank. Omit it to generate one, or explicitly use --no-auth."
        );
        Some(trimmed)
    } else {
        Some(format!("lmem_{}", uuid::Uuid::new_v4().simple()))
    };

    let use_color = colored::control::SHOULD_COLORIZE.should_colorize();
    let paint = |seq: &str, txt: &str| -> String {
        if use_color {
            format!("\x1b[{seq}m{txt}\x1b[0m")
        } else {
            txt.to_string()
        }
    };

    println!();
    println!(
        "  {}  {}  {}",
        paint("1;38;2;220;38;38", "❖"),
        paint("1;38;2;248;250;252", "L I G H T M E M"),
        paint("38;2;113;113;122", "Persistent Backend Server")
    );
    println!(
        "  {}",
        paint(
            "38;2;220;38;38",
            "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━"
        )
    );
    if options.host == "0.0.0.0" {
        println!(
            "  {}         {} {}",
            paint("1;38;2;16;185;129", "▸ Listening:"),
            paint("38;2;96;165;250", &format!("0.0.0.0:{}", options.port)),
            paint("38;2;113;113;122", "(all network interfaces)")
        );
        println!("  {}", paint("1;38;2;16;185;129", "▸ Network Endpoints:"));
        let endpoints = discover_host_endpoints();
        for ep in &endpoints {
            println!(
                "    {} {} {} {}",
                paint("38;2;113;113;122", "•"),
                paint("1", &format!("{:<12}", ep.label)),
                paint(
                    "38;2;96;165;250",
                    &format!("http://{}:{}", ep.ip, options.port)
                ),
                paint("38;2;113;113;122", &format!("({})", ep.if_name))
            );
        }
    } else {
        println!(
            "  {}         {}",
            paint("1;38;2;16;185;129", "▸ Listening:"),
            paint(
                "38;2;96;165;250",
                &format!("http://{}:{}", options.host, options.port)
            )
        );
    }
    println!(
        "  {}          {}",
        paint("1;38;2;16;185;129", "▸ Vault DB:"),
        paint(
            "38;2;148;163;184",
            &controller.db_path().display().to_string()
        )
    );
    if let Some(ref key) = effective_key {
        println!(
            "  {}           {}  {}",
            paint("1;38;2;16;185;129", "▸ API Key:"),
            paint("1;38;2;234;179;8", key),
            paint("38;2;113;113;122", "(Keep this secret!)")
        );
        println!(
            "  {}",
            paint("1;38;2;16;185;129", "▸ Client Setup (Examples):")
        );
        if options.host == "0.0.0.0" {
            let endpoints = discover_host_endpoints();
            for ep in &endpoints {
                println!(
                    "    {} {:<12} {}",
                    paint("38;2;113;113;122", "•"),
                    ep.label,
                    paint(
                        "38;2;248;250;252",
                        &format!(
                            "lmem remote http://{}:{} --api-key \"{}\"",
                            ep.ip, options.port, key
                        )
                    )
                );
            }
        } else {
            println!(
                "    {} {:<12} {}",
                paint("38;2;113;113;122", "•"),
                "Remote",
                paint(
                    "38;2;248;250;252",
                    &format!(
                        "lmem remote http://{}:{} --api-key \"{}\"",
                        options.host, options.port, key
                    )
                )
            );
        }
    } else {
        println!(
            "  {}              {}",
            paint("1;38;2;239;68;68", "▸ Auth:"),
            paint(
                "38;2;239;68;68",
                "Disabled (--no-auth). Open to any network client."
            )
        );
    }
    let probe_host = if options.host == "0.0.0.0" {
        "127.0.0.1"
    } else {
        &options.host
    };
    println!(
        "  {}      {}",
        paint("1;38;2;16;185;129", "▸ Health Probe:"),
        paint(
            "38;2;96;165;250",
            &format!("http://{}:{}/v1/health", probe_host, options.port)
        )
    );
    println!(
        "  {}\n",
        paint(
            "38;2;148;163;184",
            "Serving across devices. Press Ctrl+C to stop."
        )
    );

    serve_loop(listener, controller, effective_key)
}

pub fn serve_loop(
    listener: TcpListener,
    controller: Arc<LightMem>,
    effective_key: Option<String>,
) -> Result<()> {
    let key_arc = effective_key.map(Arc::new);
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    struct RequestGuard(Arc<std::sync::atomic::AtomicUsize>);
    impl Drop for RequestGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(15)));
                let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(30)));
                if active
                    .try_update(
                        std::sync::atomic::Ordering::SeqCst,
                        std::sync::atomic::Ordering::SeqCst,
                        |n| (n < 32).then_some(n + 1),
                    )
                    .is_err()
                {
                    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(1)));
                    send_error(
                        stream,
                        503,
                        "Service Unavailable",
                        "Server is busy; retry shortly",
                    );
                    continue;
                }
                let guard = RequestGuard(Arc::clone(&active));
                let ctrl = Arc::clone(&controller);
                let key = key_arc.clone();
                std::thread::spawn(move || {
                    let _guard = guard;
                    handle_connection(stream, &ctrl, key.as_deref().map(|s| s.as_str()));
                });
            }
            Err(e) => {
                eprintln!("Warning: failed to accept TCP connection: {}", e);
            }
        }
    }
    Ok(())
}
