use crate::models::{
    GraphSnapshot, LightMemConfig, MemoryConflict, MemoryLink, MemoryRecord, PaginatedMemories,
    RelatedMemory, ScoredMemory, StorageStats,
};
use crate::services::{AnswerResult, ObservedCandidate};

use anyhow::Result;
use colored::*;
use std::path::Path;

/// 22x38 pixel matrix of the LightMem Crimson Cloud emblem (`W` = White outline/swirl, `R` = Crimson fill, ` ` = Transparent).
/// Rendered via Unicode half-blocks (`▀`, `▄`, `█`) into 11 terminal rows.
const CLOUD_LOGO_MATRIX: [&str; 22] = [
    "                     WWWWWW           ",
    "                   WWWRRRRWWW         ",
    "                  WRRRRRRRRRWW        ",
    "              WWWWRRRRRRRRRRRWWW      ",
    "             WWRRWRRRRRWWRRRRWWWWWW   ",
    "            WRRRWWRRRRRRWRRRRRRRRRWW  ",
    "           WWRRRWWRRRRRRWRRRRRRRRRRWW ",
    "           WRRRRRWRRRRRRWRRRRRRRRRRRW ",
    "           WRRRRRRWWWRWWWRRRRRRRRRRRWW",
    "        WWWWRRRRRRRRWWWRRRRRRRRRRRRRRW",
    "W      WWRRRRRRRRRRRRRRRRRRRRRRRRRRRRW",
    "WWW  WWRRRRRRRRRRRRRRRRRRRRWWWWRRRRRRW",
    "WWWWWWRRRRRRRRRRRRRRRRRRRRWWRRRRRRRRWW",
    " WRRRRRRRRRRRRRRRRRRRRRRRRWRRRRRRRRRW ",
    " WWRRRRRRRRWWWWWRRRRRRRRRRWRRRRRRRRWW ",
    "  WRRRRRRRWRRRRWWRRRRRRRRRWWRRRRRRWW  ",
    "   WRRRRRWRRRRRRWRRRRRRRRRRWWRRRRWW   ",
    "    WRRRRWRRRRRRRRRRRRRRRRRRWWWWWW    ",
    "     WWWWWWRRRRRRRRRRRRRRRRRRW        ",
    "          WRRRRRRRRWRRRRRRRRW         ",
    "          WWRRRRRWWWWWRRRWWW          ",
    "            WWWWWW   WWWWW            ",
];

pub struct CliView;

impl CliView {
    // Theme palette (24-bit TrueColor)
    pub fn crimson(s: &str) -> ColoredString {
        s.truecolor(220, 38, 38)
    }

    pub fn crimson_bold(s: &str) -> ColoredString {
        s.truecolor(220, 38, 38).bold()
    }

    pub fn rose(s: &str) -> ColoredString {
        s.truecolor(248, 113, 113)
    }

    pub fn violet_bold(s: &str) -> ColoredString {
        s.truecolor(167, 139, 250).bold()
    }

    pub fn gold(s: &str) -> ColoredString {
        s.truecolor(251, 191, 36)
    }

    pub fn gold_bold(s: &str) -> ColoredString {
        s.truecolor(251, 191, 36).bold()
    }

    pub fn white_bold(s: &str) -> ColoredString {
        s.truecolor(248, 250, 252).bold()
    }

    pub fn slate(s: &str) -> ColoredString {
        s.truecolor(113, 113, 122)
    }

    pub fn emerald_bold(s: &str) -> ColoredString {
        s.truecolor(52, 211, 153).bold()
    }

    pub fn emerald(s: &str) -> ColoredString {
        s.truecolor(52, 211, 153)
    }

    pub fn violet(s: &str) -> ColoredString {
        s.truecolor(167, 139, 250)
    }

    pub fn model_provider_name(cfg: &LightMemConfig) -> &'static str {
        let (prov, _, _) = cfg.active_provider();
        match prov {
            "openai" => "OpenAI",
            "openrouter" => "OpenRouter",
            "gemini" => "Gemini",
            "groq" => "Groq",
            "deepseek" => "DeepSeek",
            "mistral" => "Mistral",
            "custom" => "Custom",
            "top1" => "Top-1",
            "onnx" => "Local ONNX",
            "ollama" => "Ollama",
            _ => "Local ONNX",
        }
    }

    fn use_color() -> bool {
        colored::control::SHOULD_COLORIZE.should_colorize()
    }

    fn terminal_columns() -> Option<usize> {
        if let Ok(cols) = std::env::var("COLUMNS") {
            if let Ok(n) = cols.trim().parse::<usize>() {
                if n > 0 {
                    return Some(n);
                }
            }
        }
        #[cfg(unix)]
        {
            if std::io::IsTerminal::is_terminal(&std::io::stdout()) {
                // SAFETY: TIOCGWINSZ populates winsize for STDOUT_FILENO.
                unsafe {
                    let mut ws: libc::winsize = std::mem::zeroed();
                    if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0
                        && ws.ws_col > 0
                    {
                        return Some(ws.ws_col as usize);
                    }
                }
            }
        }
        None
    }

    pub fn pad_styled(plain: &str, styled: ColoredString, width: usize) -> String {
        let vis = plain.chars().count();
        if vis >= width {
            styled.to_string()
        } else {
            format!("{}{}", styled, " ".repeat(width - vis))
        }
    }

    pub fn pad_right_styled(plain: &str, styled: ColoredString, width: usize) -> String {
        let vis = plain.chars().count();
        if vis >= width {
            styled.to_string()
        } else {
            format!("{}{}", " ".repeat(width - vis), styled)
        }
    }

    fn middle_truncate(s: &str, max_chars: usize) -> String {
        let total = s.chars().count();
        if total <= max_chars || max_chars < 8 {
            return s.to_string();
        }
        let head_len = (max_chars / 4).clamp(4, 12);
        let tail_len = max_chars.saturating_sub(head_len + 3);
        let head: String = s.chars().take(head_len).collect();
        let tail: String = s.chars().skip(total.saturating_sub(tail_len)).collect();
        format!("{head}...{tail}")
    }

    fn vault_mode_label(active_db: &Path) -> &'static str {
        if active_db == LightMemConfig::global_db_path() {
            return "global vault";
        }
        if let Ok(cwd) = std::env::current_dir() {
            if active_db.starts_with(cwd.join(".lightmem")) {
                return "project vault";
            }
        }
        "selected vault"
    }

    fn model_endpoint_display(cfg: &LightMemConfig, provider: &str) -> ColoredString {
        let eff_url = cfg.effective_ollama_url();
        let is_local = matches!(provider, "Local ONNX" | "Local" | "Top-1");
        if eff_url.is_empty()
            || (is_local && LightMemConfig::is_known_provider_default_url(&eff_url))
        {
            Self::slate("local (offline, built-in)")
        } else {
            Self::emerald(&eff_url)
        }
    }

    fn model_api_key_display(cfg: &LightMemConfig, provider: &str) -> ColoredString {
        if provider == "Local ONNX" || provider == "Top-1" {
            return Self::slate("none (local, offline)");
        }
        let has_stored = cfg
            .ollama_api_key
            .as_deref()
            .map(str::trim)
            .is_some_and(|k| !k.is_empty() && !k.eq_ignore_ascii_case("none"));
        if has_stored {
            return Self::gold("configured (secret)");
        }
        if let (_, _, Some(env_name)) = cfg.active_provider() {
            if std::env::var(env_name)
                .ok()
                .is_some_and(|v| !v.trim().is_empty())
            {
                return Self::gold(&format!("from {env_name}"));
            }
        }
        if provider == "Gemini"
            && std::env::var("GOOGLE_API_KEY")
                .ok()
                .is_some_and(|v| !v.trim().is_empty())
        {
            return Self::gold("from GOOGLE_API_KEY");
        }
        if std::env::var("LIGHTMEM_LLM_API_KEY")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
        {
            return Self::gold("from LIGHTMEM_LLM_API_KEY");
        }
        Self::slate("empty (none)")
    }

    fn embedding_api_key_display(cfg: &LightMemConfig) -> ColoredString {
        let has_stored = cfg
            .embedding_api_key
            .as_deref()
            .map(str::trim)
            .is_some_and(|k| !k.is_empty() && !k.eq_ignore_ascii_case("none"));
        if has_stored {
            return Self::gold("configured (secret)");
        }
        if std::env::var("LIGHTMEM_EMBEDDING_API_KEY")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
        {
            return Self::gold("from LIGHTMEM_EMBEDDING_API_KEY");
        }
        Self::slate("none")
    }

    /// Render a single pair of vertical pixel rows from `CLOUD_LOGO_MATRIX` using Unicode half-blocks.
    fn render_logo_row(pair_idx: usize) -> String {
        let top_row = CLOUD_LOGO_MATRIX[pair_idx * 2].as_bytes();
        let bot_row = CLOUD_LOGO_MATRIX[pair_idx * 2 + 1].as_bytes();
        let width = top_row.len().min(bot_row.len());
        let use_color = Self::use_color();

        let mut out = String::from("  ");
        for x in 0..width {
            let t = top_row[x] as char;
            let b = bot_row[x] as char;

            let color_rgb = |c: char| -> Option<(u8, u8, u8)> {
                match c {
                    'W' => Some((248, 250, 252)),
                    'R' => Some((204, 36, 36)),
                    _ => None,
                }
            };

            match (color_rgb(t), color_rgb(b)) {
                (None, None) => out.push(' '),
                (Some((r, g, bl)), None) => {
                    if use_color {
                        out.push_str(&format!("\x1b[38;2;{};{};{}m▀\x1b[0m", r, g, bl));
                    } else {
                        out.push('▀');
                    }
                }
                (None, Some((r, g, bl))) => {
                    if use_color {
                        out.push_str(&format!("\x1b[38;2;{};{};{}m▄\x1b[0m", r, g, bl));
                    } else {
                        out.push('▄');
                    }
                }
                (Some((r1, g1, b1)), Some((r2, g2, b2))) => {
                    if !use_color {
                        out.push(if t == b { '█' } else { '▀' });
                    } else if (r1, g1, b1) == (r2, g2, b2) {
                        out.push_str(&format!("\x1b[38;2;{};{};{}m█\x1b[0m", r1, g1, b1));
                    } else {
                        out.push_str(&format!(
                            "\x1b[38;2;{};{};{};48;2;{};{};{}m▀\x1b[0m",
                            r1, g1, b1, r2, g2, b2
                        ));
                    }
                }
            }
        }
        out
    }

    /// Returns the multi-line Crimson Cloud intro banner string (used in `--help` and intro HUD).
    pub fn banner_string(db_path: Option<&Path>, stats: Option<&StorageStats>) -> String {
        let cfg = LightMemConfig::load();
        let db_display = db_path
            .map(Self::format_path)
            .unwrap_or_else(|| Self::format_path(&LightMemConfig::resolve_db_path(false)));

        let mem_summary = if let Some(s) = stats {
            format!(
                "{} active  {}  {} vectors",
                s.active_memories,
                Self::slate("·"),
                s.total_vectors
            )
        } else {
            "hybrid SQLite FTS5 + vector store".to_string()
        };

        let embedder_label = match cfg.backend.as_str() {
            "onnx" => {
                let raw_em = cfg.onnx_model.as_deref().unwrap_or("bge-small");
                let short_em = match raw_em {
                    "Xenova/bge-small-en-v1.5" | "bge-small-en-v1.5" => "bge-small",
                    "Xenova/all-MiniLM-L6-v2" | "all-minilm-l6-v2" => "minilm",
                    "nomic-ai/nomic-embed-text-v1.5" | "nomic-embed-text" => "nomic",
                    other => other,
                };
                format!("onnx ({})", short_em)
            }
            "ollama" => format!("ollama ({})", cfg.embedding_model),
            other => other.to_string(),
        };
        let norm_reranker = LightMemConfig::normalize_reranker(&cfg.reranker, None);
        let reranker_label = match norm_reranker.as_str() {
            "minilm-squad2" | "tinyroberta-squad2" => format!("onnx ({})", norm_reranker),
            "ollama" | "auto" => "ollama (auto)".to_string(),
            other => match other.split_once(':') {
                Some((prov, model)) => format!("{} ({})", prov, model),
                None => other.to_string(),
            },
        };

        let compact_cols = Self::terminal_columns().filter(|&cols| cols < 92);
        let db_display = if let Some(cols) = compact_cols {
            let budget = cols.saturating_sub(18).max(24);
            Self::middle_truncate(&db_display, budget)
        } else {
            db_display
        };

        let right_lines: [String; 11] = [
            String::new(),
            format!(
                "{}  {}  {}",
                Self::crimson_bold("❖"),
                Self::white_bold("L I G H T M E M"),
                Self::slate(&format!("v{}", env!("CARGO_PKG_VERSION")))
            ),
            format!(
                "{}",
                Self::crimson("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━")
            ),
            format!(
                "{} {}",
                Self::crimson_bold("▸"),
                "Ultra-Fast Local Agent Memory Engine".truecolor(228, 228, 231)
            ),
            format!(
                "  {} {} {}",
                Self::slate("◫"),
                Self::pad_styled("Vault", Self::slate("Vault"), 10),
                Self::white_bold(&db_display)
            ),
            format!(
                "  {} {} {}",
                Self::slate("◈"),
                Self::pad_styled("Status", Self::slate("Status"), 10),
                mem_summary.truecolor(212, 212, 216)
            ),
            format!(
                "  {} {} {} {} {}",
                Self::slate("✦"),
                Self::pad_styled("Engines", Self::slate("Engines"), 10),
                Self::violet_bold(&embedder_label),
                Self::slate("+"),
                Self::crimson_bold(&reranker_label)
            ),
            format!(
                "{}",
                Self::slate("────────────────────────────────────────────────")
            ),
            format!(
                "  {} {:<12} {} {:<12} {} {}",
                Self::crimson_bold("◈"),
                "remember",
                Self::crimson_bold("⌖"),
                "recall",
                Self::crimson_bold("✦"),
                "answer"
            ),
            format!(
                "  {} {:<12} {} {:<12} {} {}",
                Self::crimson_bold("≡"),
                "list",
                Self::crimson_bold("◫"),
                "graph",
                Self::crimson_bold("⇄"),
                "import / export"
            ),
            String::new(),
        ];

        let mut lines = Vec::with_capacity(13);
        lines.push(String::new());
        if compact_cols.is_some() {
            for right_line in right_lines.iter().filter(|l| !l.is_empty()) {
                lines.push(format!("  {}", right_line));
            }
        } else {
            for (i, right_line) in right_lines.iter().enumerate() {
                let logo_part = Self::render_logo_row(i);
                lines.push(format!("{}   {}", logo_part, right_line));
            }
        }
        lines.join("\n")
    }

    /// Render the full interactive intro screen when `lmem` is invoked with no subcommand.
    pub fn render_intro(db_path: &Path, stats: &StorageStats) {
        println!("{}", Self::banner_string(Some(db_path), Some(stats)));
        println!();
        println!(
            "  {} {}",
            Self::crimson_bold("╭─"),
            Self::white_bold("QUICK COMMANDS")
        );
        let cmds = [
            (
                "│",
                "lmem remember \"<fact>\" -t decision",
                "Store a categorized memory (auto-links [[...]])",
            ),
            (
                "│",
                "lmem recall \"<query>\" --limit 5",
                "Hybrid BM25 + vector search",
            ),
            (
                "│",
                "lmem answer \"<question>\"",
                "Extractive QA via ONNX or Ollama",
            ),
            ("│", "lmem remote [url]", "Connect to remote backend server"),
            ("│", "lmem local", "Switch back to local vault (disconnect)"),
            ("│", "lmem graph", "Terminal network tree & connection map"),
            (
                "│",
                "lmem related \"<id>\" --hops 2",
                "Multi-hop knowledge graph traversal",
            ),
            (
                "│",
                "lmem list --page 1 --limit 20",
                "Paginated chronological index",
            ),
            (
                "│",
                "lmem connect <agent>",
                "Deploy skill to Antigravity, Codex, Hermes, etc.",
            ),
            (
                "╰─",
                "lmem help  |  lmem stats",
                "Inspect vault telemetry & all commands",
            ),
        ];
        for (branch, cmd, desc) in cmds {
            println!(
                "  {} {:<36} {}",
                Self::pad_styled(branch, Self::crimson_bold(branch), 2),
                cmd.truecolor(248, 250, 252),
                Self::slate(desc)
            );
        }
        println!();
    }

    pub fn format_path(p: &Path) -> String {
        if let Some(home_path) = dirs::home_dir() {
            if let Ok(rel) = p.strip_prefix(&home_path) {
                return format!("~/{}", rel.display().to_string().replace('\\', "/"));
            }
        }
        p.display().to_string()
    }

    fn confidence_bar(score: f32) -> String {
        let clamped = score.clamp(0.0, 1.0);
        let filled = (clamped * 10.0).round() as usize;
        let empty = 10usize.saturating_sub(filled);
        format!(
            "{}{}",
            "▰".repeat(filled).truecolor(220, 38, 38),
            "▱".repeat(empty).truecolor(82, 82, 91)
        )
    }

    pub fn render_remembered(memory: &MemoryRecord, db_path: &Path, json: bool) -> Result<()> {
        Self::render_remembered_full(memory, &[], false, db_path, json, None)
    }

    pub fn render_remembered_with_conflicts(
        memory: &MemoryRecord,
        conflicts: &[MemoryConflict],
        superseded: bool,
        db_path: &Path,
        json: bool,
    ) -> Result<()> {
        Self::render_remembered_full(memory, conflicts, superseded, db_path, json, None)
    }

    pub fn render_remembered_full(
        memory: &MemoryRecord,
        conflicts: &[MemoryConflict],
        superseded: bool,
        db_path: &Path,
        json: bool,
        warning: Option<&str>,
    ) -> Result<()> {
        if json {
            let mut val = serde_json::to_value(memory)?;
            if let serde_json::Value::Object(ref mut map) = val {
                map.insert("conflicts".to_string(), serde_json::to_value(conflicts)?);
                map.insert(
                    "superseded".to_string(),
                    serde_json::Value::Bool(superseded),
                );
                if let Some(w) = warning {
                    map.insert("warnings".to_string(), serde_json::json!([w]));
                    map.insert(
                        "warning".to_string(),
                        serde_json::Value::String(w.to_string()),
                    );
                }
            }
            println!("{}", serde_json::to_string_pretty(&val)?);
            return Ok(());
        }

        let short_id: String = memory.id.chars().take(8).collect();
        let db_str = Self::format_path(db_path);
        let ttl_suffix = memory
            .expired_at
            .map(|exp| {
                format!(
                    " {} {}",
                    Self::slate("· TTL expires"),
                    Self::gold(&exp.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                )
            })
            .unwrap_or_default();

        println!(
            "{} {} [{}] {} {} {} {}{}",
            Self::crimson_bold("◈"),
            Self::emerald_bold("Stored"),
            Self::violet_bold(memory.category.as_str()),
            Self::white_bold(&memory.title),
            Self::gold(&format!("({})", short_id)),
            Self::slate("in"),
            Self::slate(&db_str),
            ttl_suffix
        );

        if let Some(w) = warning {
            println!("  {} {}", Self::rose("⚠ Notice:"), Self::rose(w));
        }

        if !memory.entities.is_empty() {
            let ent_items: Vec<String> = memory
                .entities
                .iter()
                .map(|e| format!("{}: {}", Self::gold(&e.name), Self::white_bold(&e.val)))
                .collect();
            println!(
                "  {} {}",
                Self::violet_bold("🏷  Entities:"),
                ent_items.join(&format!(" {} ", Self::slate("·")))
            );
        }

        for att in &memory.attachments {
            let mut details = vec![att.media_kind.clone(), att.mime_type.clone()];
            if let Some(ref dims) = att.dimensions {
                details.push(dims.clone());
            }
            if let Some(dur) = att.duration_secs {
                details.push(format!("{:.1}s", dur));
            }
            details.push(format!("{} bytes", att.size_bytes));
            details.push(format!(
                "sha256:{}",
                &att.sha256[..att.sha256.len().min(12)]
            ));
            println!(
                "  {} {} {} {}",
                Self::crimson_bold("📎"),
                Self::white_bold(&att.filename),
                Self::slate("·"),
                Self::slate(&details.join(" · "))
            );
        }

        for c in conflicts {
            let old_short: String = c.older_memory.id.chars().take(8).collect();
            let old_ts = c
                .older_memory
                .created_at
                .format("%Y-%m-%d %H:%M:%S UTC")
                .to_string();
            let sim_pct = (c.similarity * 100.0).round() as u32;
            if superseded {
                println!(
                    "  {} {} {} {} {} {}",
                    Self::crimson_bold("⇄"),
                    Self::emerald_bold("Merged & superseded"),
                    Self::gold(&format!("({})", old_short)),
                    Self::slate(&format!("[OLDER · {}]", old_ts)),
                    Self::slate(&c.older_memory.title),
                    Self::rose(&format!("({}% match)", sim_pct))
                );
            } else {
                println!(
                    "  {} {} {} {} {} {} {}",
                    Self::crimson_bold("⇄"),
                    Self::gold("Overlap/conflict detected with"),
                    Self::gold(&format!("({})", old_short)),
                    Self::slate(&format!("[OLDER · {}]", old_ts)),
                    Self::slate(&c.older_memory.title),
                    Self::rose(&format!("({}% match)", sim_pct)),
                    Self::slate("— pass --supersede or run `lmem conflicts`")
                );
            }
        }
        Ok(())
    }

    pub fn render_conflict_pair(idx: usize, total: usize, c: &MemoryConflict, resolved: bool) {
        let old_short: String = c.older_memory.id.chars().take(8).collect();
        let new_short: String = c.newer_memory.id.chars().take(8).collect();
        let old_ts = c
            .older_memory
            .created_at
            .format("%Y-%m-%d %H:%M:%S UTC")
            .to_string();
        let new_ts = c
            .newer_memory
            .created_at
            .format("%Y-%m-%d %H:%M:%S UTC")
            .to_string();
        let sim_pct = (c.similarity * 100.0).round() as u32;
        let ov_pct = (c.overlap_ratio * 100.0).round() as u32;

        println!(
            "  {} [{}] {} {} {}",
            Self::crimson_bold(&format!("{:02}/{:02}.", idx + 1, total)),
            Self::violet_bold(c.newer_memory.category.as_str()),
            Self::white_bold(&c.newer_memory.title),
            Self::confidence_bar(c.similarity),
            Self::rose(&format!("{}% sim · {}% overlap", sim_pct, ov_pct))
        );
        println!(
            "     {} {} {} {} {}",
            Self::slate("├─"),
            Self::rose(&format!("[OLDER · {}]", old_ts)),
            Self::gold(&format!("({})", old_short)),
            Self::slate(&c.older_memory.content),
            if resolved {
                Self::rose("[merged & soft-deleted]")
            } else {
                Self::gold("[active]")
            }
        );
        println!(
            "     {} {} {} {} {}",
            Self::slate("╰─"),
            Self::emerald_bold(&format!("[NEWER · {}]", new_ts)),
            Self::gold(&format!("({})", new_short)),
            Self::white_bold(&c.newer_memory.content),
            Self::emerald_bold("[active]")
        );
    }

    pub fn render_conflicts(
        conflicts: &[MemoryConflict],
        resolved: bool,
        db_path: &Path,
        json: bool,
    ) -> Result<()> {
        if json {
            let payload = serde_json::json!({
                "resolved": resolved,
                "count": conflicts.len(),
                "conflicts": conflicts,
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
            return Ok(());
        }

        let db_str = Self::format_path(db_path);
        if conflicts.is_empty() {
            println!(
                "{} {} {} {}",
                Self::crimson_bold("⇄"),
                Self::emerald_bold("Zero active conflicts or duplicates found"),
                Self::slate("in"),
                Self::slate(&db_str)
            );
            return Ok(());
        }

        let header = if resolved {
            "Merged & resolved conflicts"
        } else {
            "Active conflicts & overlapping memories detected"
        };
        println!(
            "{} {} ({}) {} {}",
            Self::crimson_bold("⇄"),
            Self::white_bold(header),
            Self::crimson_bold(&conflicts.len().to_string()),
            Self::slate("in"),
            Self::slate(&db_str)
        );
        for (idx, c) in conflicts.iter().enumerate() {
            Self::render_conflict_pair(idx, conflicts.len(), c, resolved);
        }
        Ok(())
    }

    pub fn render_recall(
        query: &str,
        results: &[ScoredMemory],
        db_path: &Path,
        json: bool,
    ) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(results)?);
            return Ok(());
        }

        if results.is_empty() {
            println!(
                "{} {}",
                Self::crimson_bold("⌖"),
                Self::slate("No relevant memories found.")
            );
            return Ok(());
        }

        let db_str = Self::format_path(db_path);
        let count_label = if results.len() == 1 {
            "memory"
        } else {
            "memories"
        };
        println!(
            "{} Found {} {} for {} {} {}",
            Self::crimson_bold("⌖"),
            Self::crimson_bold(&results.len().to_string()),
            count_label,
            Self::white_bold(&format!("\"{}\"", query)),
            Self::slate("in"),
            Self::slate(&db_str)
        );
        println!();

        for (idx, r) in results.iter().enumerate() {
            let m = &r.memory;
            let short_id: String = m.id.chars().take(8).collect();
            println!(
                "  {} [{}] {} {} {}",
                Self::crimson_bold(&format!("{:02}.", idx + 1)),
                Self::violet_bold(m.category.as_str()),
                Self::white_bold(&m.title),
                Self::confidence_bar(r.score),
                Self::rose(&format!("{:.3}", r.score))
            );
            println!(
                "     {} {}",
                Self::slate("│"),
                m.content
                    .replace('\n', &format!("\n     {} ", Self::slate("│")))
            );
            let mut meta = vec![format!("{} {}", Self::slate("ID:"), Self::gold(&short_id))];
            if !m.tags.is_empty() {
                meta.push(format!(
                    "{} {}",
                    Self::slate("Tags:"),
                    m.tags.join(", ").truecolor(167, 139, 250)
                ));
            }
            if !m.attachments.is_empty() {
                let att_summary = m
                    .attachments
                    .iter()
                    .map(|a| format!("{} [{}]", a.filename, a.media_kind))
                    .collect::<Vec<_>>()
                    .join(", ");
                meta.push(format!(
                    "{} {}",
                    Self::slate("Attachments:"),
                    Self::emerald_bold(&att_summary)
                ));
            }
            println!(
                "     {} {}",
                Self::slate("╰─▸"),
                meta.join(&format!(" {} ", Self::slate("·")))
            );
            if idx + 1 < results.len() {
                println!();
            }
        }
        Ok(())
    }

    pub fn render_paginated_list(
        paginated: &PaginatedMemories,
        db_path: &Path,
        json: bool,
    ) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(paginated)?);
            return Ok(());
        }

        if paginated.items.is_empty() {
            if paginated.total > 0 {
                println!(
                    "{} {}",
                    Self::crimson_bold("≡"),
                    Self::slate(&format!(
                        "No memories on this page/offset (total matching: {}, offset: {}).",
                        paginated.total, paginated.offset
                    ))
                );
            } else {
                println!(
                    "{} {}",
                    Self::crimson_bold("≡"),
                    Self::slate("No memories found.")
                );
            }
            return Ok(());
        }

        let db_str = Self::format_path(db_path);
        let start_idx = paginated.offset + 1;
        let end_idx = paginated.offset + paginated.items.len();
        println!(
            "{} Displaying {}–{} of {} memories {} {}",
            Self::crimson_bold("≡"),
            Self::crimson_bold(&start_idx.to_string()),
            Self::crimson_bold(&end_idx.to_string()),
            Self::white_bold(&paginated.total.to_string()),
            Self::slate(&format!(
                "(page {}/{}, offset {})",
                paginated.page, paginated.total_pages, paginated.offset
            )),
            Self::slate(&format!("from {}", db_str))
        );
        println!();

        for m in &paginated.items {
            let short_id: String = m.id.chars().take(8).collect();
            let first_line = m
                .content
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("");
            let snippet = if first_line.is_empty() || first_line == m.title.trim() {
                String::new()
            } else if first_line.chars().count() > 64 {
                let truncated: String = first_line.chars().take(61).collect();
                format!("{}...", truncated)
            } else {
                first_line.to_string()
            };
            let is_expired = m.status == crate::models::MemoryStatus::Expired;
            let bullet = if is_expired {
                Self::slate("○")
            } else {
                Self::crimson_bold("▪")
            };
            let att_badge = if m.attachments.is_empty() {
                String::new()
            } else {
                format!(
                    " {}",
                    Self::emerald_bold(&format!("[📎 {}]", m.attachments.len()))
                )
            };
            let status_badge = if is_expired {
                format!(" {}", Self::rose("[expired]"))
            } else {
                String::new()
            };
            if snippet.is_empty() {
                println!(
                    "  {} [{}] {}{}{} {}",
                    bullet,
                    Self::violet_bold(m.category.as_str()),
                    Self::white_bold(&m.title),
                    att_badge,
                    status_badge,
                    Self::gold(&format!("({})", short_id)),
                );
            } else {
                println!(
                    "  {} [{}] {}{}{} {} {} {}",
                    bullet,
                    Self::violet_bold(m.category.as_str()),
                    Self::white_bold(&m.title),
                    att_badge,
                    status_badge,
                    Self::gold(&format!("({})", short_id)),
                    Self::slate("─"),
                    Self::slate(&snippet)
                );
            }
        }

        if paginated.has_more {
            let next_offset = paginated.offset + paginated.items.len();
            let next_page = paginated.page + 1;
            println!();
            println!(
                "  {} {}",
                Self::crimson_bold("╰─▸"),
                Self::slate(&format!(
                    "More memories available (next: --page {} -l {}  or  --offset {} -l {})",
                    next_page, paginated.limit, next_offset, paginated.limit
                ))
            );
        }
        Ok(())
    }

    pub fn render_forget(id: &str, ok: bool, hard: bool, json: bool) -> Result<()> {
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "id": id,
                    "success": ok,
                    "hard_deleted": hard,
                })
            );
            return Ok(());
        }

        if ok {
            let action = if hard {
                "Permanently deleted"
            } else {
                "Soft-deleted"
            };
            println!(
                "{} {} memory {}",
                Self::crimson_bold("◈"),
                Self::white_bold(action),
                Self::gold(id)
            );
        } else {
            println!(
                "{} Memory '{}' not found",
                Self::crimson_bold("✕"),
                Self::gold(id)
            );
        }
        Ok(())
    }

    pub fn render_inspect(
        memory: &MemoryRecord,
        links: &[crate::models::link::MemoryLink],
        db_path: &Path,
        json: bool,
    ) -> Result<()> {
        if json {
            let obj = serde_json::json!({
                "memory": memory,
                "links": links,
            });
            println!("{}", serde_json::to_string_pretty(&obj)?);
            return Ok(());
        }

        let short_id: String = memory.id.chars().take(8).collect();
        let db_str = Self::format_path(db_path);
        println!(
            "\n{} {} {} [{}] {}",
            Self::crimson_bold("◈"),
            Self::white_bold(&memory.title),
            Self::gold(&format!("({})", short_id)),
            Self::violet_bold(memory.category.as_str()),
            if memory.status == crate::models::MemoryStatus::Active {
                Self::emerald_bold("● active")
            } else {
                Self::slate("○ expired")
            }
        );
        println!("  {} {}", Self::slate("Vault:"), Self::slate(&db_str));
        println!();
        if memory.content.is_empty() {
            println!("  ");
        } else {
            for line in memory.content.lines() {
                println!("  {}", line);
            }
        }

        let tags_str = if memory.tags.is_empty() {
            "none".to_string()
        } else {
            memory
                .tags
                .iter()
                .map(|t| format!("#{}", t))
                .collect::<Vec<_>>()
                .join(" ")
        };

        println!(
            "\n  {} {}",
            Self::slate("├─ Tags:       "),
            Self::gold(&tags_str)
        );
        println!(
            "  {} {}",
            Self::slate("├─ Confidence: "),
            Self::white_bold(&format!("{:.2}", memory.confidence))
        );
        println!(
            "  {} {}",
            Self::slate("├─ Provenance: "),
            Self::slate(&memory.provenance)
        );
        println!(
            "  {} {}",
            Self::slate("├─ Created:    "),
            Self::slate(&memory.created_at.to_rfc3339())
        );
        if let Some(exp) = memory.expired_at {
            println!(
                "  {} {}",
                Self::slate("╰─ Expired:    "),
                Self::gold(&exp.to_rfc3339())
            );
        } else {
            println!(
                "  {} {}",
                Self::slate("╰─ Updated:    "),
                Self::slate(&memory.updated_at.to_rfc3339())
            );
        }

        if !memory.attachments.is_empty() {
            println!(
                "\n  {} Attachments ({}):",
                Self::crimson_bold("📎"),
                memory.attachments.len()
            );
            for (i, att) in memory.attachments.iter().enumerate() {
                let branch = if i + 1 == memory.attachments.len() {
                    "╰─"
                } else {
                    "├─"
                };
                let mut extra = vec![att.media_kind.clone(), att.mime_type.clone()];
                if let Some(ref dims) = att.dimensions {
                    extra.push(dims.clone());
                }
                if let Some(dur) = att.duration_secs {
                    extra.push(format!("{:.1}s", dur));
                }
                extra.push(format!("{} bytes", att.size_bytes));
                println!(
                    "    {} {} {} {}",
                    Self::slate(branch),
                    Self::white_bold(&att.filename),
                    Self::slate(&format!("({})", extra.join(" · "))),
                    Self::gold(&format!(
                        "[sha256:{}]",
                        &att.sha256[..att.sha256.len().min(16)]
                    ))
                );
            }
        }

        if !links.is_empty() {
            println!(
                "\n  {} Knowledge Graph Links ({}):",
                Self::crimson_bold("◫"),
                links.len()
            );
            for (i, link) in links.iter().enumerate() {
                let branch = if i + 1 == links.len() {
                    "╰─"
                } else {
                    "├─"
                };
                if link.source_id == memory.id {
                    let target_short: String = link.target_id.chars().take(8).collect();
                    println!(
                        "    {} ──{}──▶ ({}) {}",
                        Self::slate(branch),
                        Self::violet_bold(&link.relation),
                        Self::gold(&target_short),
                        Self::slate(&format!("[weight: {:.1}]", link.weight))
                    );
                } else {
                    let source_short: String = link.source_id.chars().take(8).collect();
                    println!(
                        "    {} ◀──{}── ({}) {}",
                        Self::slate(branch),
                        Self::violet_bold(&link.relation),
                        Self::gold(&source_short),
                        Self::slate(&format!("[weight: {:.1}]", link.weight))
                    );
                }
            }
        }
        println!();
        Ok(())
    }

    pub fn render_dedup(merged_count: usize, json: bool) -> Result<()> {
        if json {
            let obj = serde_json::json!({
                "merged": merged_count,
            });
            println!("{}", serde_json::to_string_pretty(&obj)?);
            return Ok(());
        }

        if merged_count == 0 {
            println!(
                "  {} No duplicate memories found. Vault is canonical.",
                Self::emerald_bold("✓")
            );
        } else {
            println!(
                "  {} Merged {} duplicate memories into canonical cards.",
                Self::crimson_bold("◈"),
                Self::white_bold(&merged_count.to_string())
            );
        }
        Ok(())
    }

    pub fn render_clear(removed: usize, hard: bool, db_path: &Path, json: bool) -> Result<()> {
        Self::render_clear_with_backup(removed, hard, db_path, None, json)
    }

    pub fn render_clear_with_backup(
        removed: usize,
        hard: bool,
        db_path: &Path,
        backup_path: Option<&Path>,
        json: bool,
    ) -> Result<()> {
        if json {
            let mut obj = serde_json::json!({
                "removed": removed,
                "hard_deleted": hard,
                "database": db_path.display().to_string(),
                "attachments_purged": hard,
            });
            if let Some(bp) = backup_path {
                obj["backup_path"] = serde_json::json!(bp.display().to_string());
            }
            println!("{}", serde_json::to_string_pretty(&obj)?);
            return Ok(());
        }

        if let Some(bp) = backup_path {
            println!(
                "{} Safety backup saved: {}",
                Self::emerald_bold("✓"),
                Self::white_bold(&bp.display().to_string())
            );
        }
        let db_str = Self::format_path(db_path);
        let action = if hard {
            "Permanently wiped"
        } else {
            "Soft-deleted"
        };
        println!(
            "{} {} {} memories {} {}",
            Self::crimson_bold("◈"),
            Self::emerald_bold(action),
            Self::white_bold(&removed.to_string()),
            Self::slate("from"),
            Self::slate(&db_str)
        );
        Ok(())
    }

    pub fn render_export(exported_path: &Path, is_json_backup: bool, json: bool) -> Result<()> {
        if json {
            let obj = serde_json::json!({
                "status": "ok",
                "path": exported_path.display().to_string(),
                "format": if is_json_backup { "json" } else { "okf" },
            });
            println!("{}", serde_json::to_string_pretty(&obj)?);
            return Ok(());
        }

        let format_label = if is_json_backup {
            "lossless JSON backup"
        } else {
            "OKF bundle"
        };
        println!(
            "{} Exported {} {} {}",
            Self::crimson_bold("⇄"),
            Self::violet_bold(format_label),
            Self::slate("▸"),
            Self::white_bold(&exported_path.display().to_string())
        );
        Ok(())
    }

    pub fn render_import(count: usize, file: &Path, json: bool) -> Result<()> {
        if json {
            let obj = serde_json::json!({
                "status": "ok",
                "imported": count,
                "file": file.display().to_string(),
            });
            println!("{}", serde_json::to_string_pretty(&obj)?);
            return Ok(());
        }

        println!(
            "{} Imported {} memories from {}",
            Self::crimson_bold("⇄"),
            Self::crimson_bold(&count.to_string()),
            Self::white_bold(&file.display().to_string())
        );
        Ok(())
    }

    pub fn render_bundle_export(
        bundle_path: &Path,
        manifest: &crate::services::BundleManifest,
        json: bool,
    ) -> Result<()> {
        if json {
            let obj = serde_json::json!({
                "status": "ok",
                "path": bundle_path.display().to_string(),
                "manifest": manifest,
            });
            println!("{}", serde_json::to_string_pretty(&obj)?);
            return Ok(());
        }

        println!(
            "{} Exported DB transfer bundle {} {}",
            Self::crimson_bold("📦"),
            Self::slate("▸"),
            Self::white_bold(&bundle_path.display().to_string())
        );
        println!(
            "  {} Memories: {}  Links: {}  Attachments: {} ({} bytes)",
            Self::slate("•"),
            Self::emerald_bold(&manifest.stats.total_memories.to_string()),
            Self::violet_bold(&manifest.stats.total_links.to_string()),
            Self::crimson_bold(&manifest.stats.total_attachments.to_string()),
            manifest.stats.total_attachment_bytes,
        );
        for (kind, count) in &manifest.stats.media_breakdown {
            println!("    - {}: {}", kind, count);
        }
        Ok(())
    }

    pub fn render_bundle_import(
        res: &crate::services::BundleImportResult,
        json: bool,
    ) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(res)?);
            return Ok(());
        }

        let mode_desc = if res.mode == "restore" {
            "Restored entire vault from"
        } else {
            "Merged vault from"
        };
        println!(
            "{} {} {}",
            Self::emerald_bold("✓"),
            Self::white_bold(mode_desc),
            Self::white_bold(&res.bundle_file.display().to_string())
        );
        println!(
            "  {} Memories: {}  Extracted attachments: {} ({} bytes)",
            Self::slate("•"),
            Self::emerald_bold(&res.memories_imported.to_string()),
            Self::crimson_bold(&res.attachments_extracted.to_string()),
            res.total_attachment_bytes,
        );
        Ok(())
    }

    pub fn render_bundle_info(
        manifest: &crate::services::BundleManifest,
        bundle_path: &Path,
        json: bool,
    ) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(manifest)?);
            return Ok(());
        }

        println!(
            "{} Transfer Bundle: {}",
            Self::crimson_bold("📦"),
            Self::white_bold(&bundle_path.display().to_string())
        );
        println!("  Format:           {}", manifest.format);
        println!("  LightMem Version: {}", manifest.lightmem_version);
        println!("  Created:          {}", manifest.created_at.to_rfc3339());
        println!("  DB SHA-256:       {}", manifest.db_sha256);
        println!("  DB Size:          {} bytes", manifest.db_size_bytes);
        if let Some(ref emb) = manifest.embedding_identity {
            println!("  Embedding Model:  {}", emb);
        }
        println!();
        println!("  {} Contents:", Self::white_bold("Summary"));
        println!("    • Memories:    {}", manifest.stats.total_memories);
        println!("    • Graph Links: {}", manifest.stats.total_links);
        println!(
            "    • Attachments: {} ({} bytes)",
            manifest.stats.total_attachments, manifest.stats.total_attachment_bytes
        );
        for (kind, count) in &manifest.stats.media_breakdown {
            println!("      - {}: {}", kind, count);
        }
        if !manifest.attachments.is_empty() {
            println!();
            println!("  {} Attached Media Files:", Self::white_bold("Indexed"));
            for att in &manifest.attachments {
                let dur = att
                    .duration_secs
                    .map(|d| format!(" ({:.1}s)", d))
                    .unwrap_or_default();
                let dim = att
                    .dimensions
                    .as_deref()
                    .map(|d| format!(" [{}]", d))
                    .unwrap_or_default();
                println!(
                    "    • {} ({} bytes, {}{}{})",
                    att.filename, att.size_bytes, att.media_kind, dim, dur
                );
            }
        }
        Ok(())
    }

    pub fn render_backups_list(
        entries: &[crate::BackupEntry],
        backup_dir: &Path,
        json: bool,
    ) -> Result<()> {
        if json {
            let obj = serde_json::json!({
                "backup_dir": backup_dir.display().to_string(),
                "count": entries.len(),
                "backups": entries,
            });
            println!("{}", serde_json::to_string_pretty(&obj)?);
            return Ok(());
        }

        if entries.is_empty() {
            println!(
                "{} No backups found in {}. Run '{}' to create one.",
                Self::slate("○"),
                Self::slate(&Self::format_path(backup_dir)),
                Self::violet("lmem backup")
            );
            return Ok(());
        }

        println!(
            "{} Backups in {} ({})",
            Self::crimson_bold("📦"),
            Self::white_bold(&Self::format_path(backup_dir)),
            entries.len()
        );
        for (idx, entry) in entries.iter().enumerate() {
            let marker = if idx == 0 {
                Self::emerald_bold("[latest] ")
            } else {
                Self::slate("")
            };
            println!(
                "  {}. {}{} {} {}",
                idx + 1,
                marker,
                Self::white_bold(&entry.filename),
                Self::slate(&format!("({} bytes)", entry.size_bytes)),
                Self::gold(
                    &entry
                        .modified_at
                        .format("%Y-%m-%d %H:%M:%S UTC")
                        .to_string()
                ),
            );
        }
        Ok(())
    }

    pub fn render_version(json: bool) -> Result<()> {
        if json {
            let obj = serde_json::json!({
                "name": "lightmem",
                "version": env!("CARGO_PKG_VERSION"),
                "schema_version": 1,
                "features": {
                    "mcp": cfg!(feature = "mcp"),
                    "onnx": true,
                    "ollama": true,
                }
            });
            println!("{}", serde_json::to_string_pretty(&obj)?);
            return Ok(());
        }

        println!("lmem {}", env!("CARGO_PKG_VERSION"));
        Ok(())
    }

    pub fn render_answer(result: &AnswerResult, json: bool) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(result)?);
            return Ok(());
        }

        let conf_pct = (result.confidence * 100.0).round() as u32;
        println!(
            "{} {} {} {} {}%",
            Self::crimson_bold("✦"),
            Self::white_bold("Answer"),
            Self::slate(&format!("[reranker: {}]", result.reranker_used)),
            Self::confidence_bar(result.confidence),
            Self::rose(&conf_pct.to_string())
        );
        println!();
        if result.answer.contains('\n') {
            let mut printed_first = false;
            for line in result.answer.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(item) = trimmed
                    .strip_prefix("- ")
                    .or_else(|| trimmed.strip_prefix("* "))
                    .or_else(|| trimmed.strip_prefix("• "))
                {
                    println!(
                        "  {} {}",
                        Self::crimson_bold("•"),
                        Self::white_bold(item.trim())
                    );
                } else if let Some((num, rest)) = trimmed
                    .split_once(". ")
                    .filter(|(p, _)| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
                {
                    println!(
                        "  {} {}",
                        Self::crimson_bold(&format!("{num}.")),
                        Self::white_bold(rest.trim())
                    );
                } else if !printed_first {
                    println!(
                        "  {} {}",
                        Self::crimson_bold("▸"),
                        Self::white_bold(trimmed)
                    );
                } else {
                    println!("    {}", Self::white_bold(trimmed));
                }
                printed_first = true;
            }
        } else if let Some(item) = result
            .answer
            .trim()
            .strip_prefix("- ")
            .or_else(|| result.answer.trim().strip_prefix("* "))
            .or_else(|| result.answer.trim().strip_prefix("• "))
        {
            println!(
                "  {} {}",
                Self::crimson_bold("•"),
                Self::white_bold(item.trim())
            );
        } else {
            println!(
                "  {} {}",
                Self::crimson_bold("▸"),
                Self::white_bold(&result.answer)
            );
        }
        println!();

        if let Some(m) = &result.selected_memory {
            let short_id: String = m.id.chars().take(8).collect();
            println!(
                "  {} {} [{}] {} {}",
                Self::slate("╰─▸"),
                Self::slate("Source:"),
                Self::violet_bold(m.category.as_str()),
                Self::white_bold(&m.title),
                Self::gold(&format!("({})", short_id))
            );
        }
        Ok(())
    }

    pub fn render_context(value: &serde_json::Value, json: bool) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(value)?);
            return Ok(());
        }
        println!();
        println!(
            "  {} {}",
            Self::crimson_bold("❖"),
            Self::white_bold("L I G H T M E M  Active Context")
        );
        println!(
            "  {}",
            Self::crimson("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━")
        );
        let mode = if value.get("mode").and_then(serde_json::Value::as_str) == Some("remote") {
            "Remote"
        } else {
            "Local"
        };
        println!(
            "  {} {} {}",
            Self::slate("◫"),
            Self::pad_styled("Active Mode:", Self::white_bold("Active Mode:"), 18),
            if mode == "Remote" {
                mode.cyan().bold()
            } else {
                mode.green().bold()
            }
        );
        if let Some(db) = value.get("db_path").and_then(serde_json::Value::as_str) {
            println!(
                "  {} {} {}",
                Self::slate("◈"),
                Self::pad_styled("Database:", Self::white_bold("Database:"), 18),
                db
            );
        }
        if let Some(r_url) = value.get("remote_url").and_then(serde_json::Value::as_str) {
            println!(
                "  {} {} {}",
                Self::slate("◈"),
                Self::pad_styled("Remote URL:", Self::white_bold("Remote URL:"), 18),
                r_url.cyan()
            );
        }
        println!();
        println!("  ╭─ IDENTITY & ROUTING");
        for (key, label) in [
            ("connection_id", "Connection ID"),
            ("scope", "Memory Scope"),
            ("user_id", "Active User"),
            ("agent_id", "Agent ID"),
            ("harness_id", "Harness / Tool"),
            ("project_id", "Project ID"),
            ("session_id", "Session ID"),
        ] {
            if let Some(text) = value.get(key).and_then(serde_json::Value::as_str) {
                println!(
                    "  │  {} {:<16} {}",
                    Self::slate("▸"),
                    label,
                    text.white().bold()
                );
            }
        }
        if value
            .get("connection_id")
            .is_none_or(serde_json::Value::is_null)
        {
            println!(
                "  │  {} {:<16} {}",
                Self::slate("▸"),
                "Connection:",
                Self::slate("none (default/explicit local vault)")
            );
        }
        println!("  ╰────────────────────────────────────────────────────────────");
        println!();
        Ok(())
    }

    pub fn render_configuration_plan(
        cfg: &LightMemConfig,
        plan: &serde_json::Value,
        json: bool,
    ) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(plan)?);
            return Ok(());
        }
        println!();
        println!(
            "  {} {}",
            Self::crimson_bold("❖"),
            Self::white_bold("L I G H T M E M  Configuration Preview")
        );
        println!(
            "  {}",
            Self::crimson("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━")
        );
        println!(
            "  {} {}",
            "⚠️".yellow(),
            "Preview Mode: No changes were applied to your system."
                .yellow()
                .bold()
        );
        println!();
        println!(
            "  {} {} {}",
            Self::slate("◫"),
            Self::pad_styled("Config File:", Self::white_bold("Config File:"), 20),
            plan["config_file"].as_str().unwrap_or_default()
        );
        println!(
            "  {} {} {}",
            Self::slate("◈"),
            Self::pad_styled("Selected Vault:", Self::white_bold("Selected Vault:"), 20),
            plan["selected_db"].as_str().unwrap_or_default()
        );
        println!(
            "  {} {} shared across vaults in this root",
            Self::slate("✦"),
            Self::pad_styled("Setting Scope:", Self::white_bold("Setting Scope:"), 20)
        );
        println!();

        println!("  ╭─ {}", Self::crimson_bold("ANSWER GENERATION ENGINE"));
        let provider = Self::model_provider_name(cfg);
        println!(
            "  │  {} {:<20} {}",
            Self::slate("▸"),
            "Provider:",
            Self::violet_bold(provider)
        );

        let model_display = if cfg.reranker == "ollama" || cfg.reranker == "auto" {
            "ollama (auto)".to_string()
        } else {
            cfg.reranker.clone()
        };

        println!(
            "  │  {} {:<20} {}",
            Self::slate("▸"),
            "Answer Model:",
            Self::emerald_bold(&model_display)
        );

        println!(
            "  │  {} {:<20} {}",
            Self::slate("▸"),
            "Model Endpoint:",
            Self::model_endpoint_display(cfg, provider)
        );

        println!(
            "  │  {} {:<20} {}",
            Self::slate("▸"),
            "Model API Key:",
            Self::model_api_key_display(cfg, provider)
        );

        let extraction_summary = if !cfg.has_active_llm() {
            Self::slate("skipped (requires LLM)")
        } else if cfg.entity_extraction != "off" && !cfg.entity_extraction.is_empty() {
            Self::gold_bold(&cfg.active_entity_extraction_summary())
        } else {
            Self::slate("off")
        };
        println!(
            "  ╰─ {} {:<20} {}",
            Self::slate("▸"),
            "Entity Extraction:",
            extraction_summary
        );
        println!();

        println!("  ╭─ {}", Self::crimson_bold("VECTOR SEARCH EMBEDDINGS"));
        println!(
            "  │  {} {:<20} {}",
            Self::slate("▸"),
            "Search Embedder:",
            Self::emerald_bold(&cfg.active_embedding_summary())
        );
        let emb_url = cfg.effective_embedding_url();
        let emb_endpoint_disp = if emb_url.is_empty() {
            Self::slate("local (offline, built-in)")
        } else {
            Self::emerald(&emb_url)
        };
        println!(
            "  │  {} {:<20} {}",
            Self::slate("▸"),
            "Embedding Endpoint:",
            emb_endpoint_disp
        );
        if cfg.backend == "ollama" {
            println!(
                "  │  {} {:<20} {}",
                Self::slate("▸"),
                "Embedding API Key:",
                Self::embedding_api_key_display(cfg)
            );
        }
        let migration_req = plan["migration_required"] == true;
        println!(
            "  ╰─ {} {:<20} {}",
            Self::slate("▸"),
            "Vault Index:",
            if migration_req {
                Self::gold_bold("reindex required (embedding changes need approval)")
            } else {
                Self::emerald("no migration required")
            }
        );
        println!();

        println!("  ╭─ {}", Self::crimson_bold("ROUTING & MIGRATION"));
        println!(
            "  │  {} {:<20} {}",
            Self::slate("▸"),
            "Saved Remote:",
            cfg.remote_url
                .as_deref()
                .map(Self::violet_bold)
                .unwrap_or_else(|| Self::slate("none"))
        );
        let changes = plan["changed_fields"]
            .as_array()
            .map(|items| {
                let mut unique = std::collections::BTreeSet::new();
                for item in items.iter().filter_map(|s| s.as_str()) {
                    let display_name = match item {
                        "reranker" | "openai_model" => "answer_model",
                        "ollama_url" | "openai_endpoint" => "endpoint",
                        "ollama_api_key" | "openai_api_key" => "model_api_key",
                        other => other,
                    };
                    unique.insert(display_name);
                }
                unique.into_iter().collect::<Vec<_>>().join(", ")
            })
            .unwrap_or_default();
        println!(
            "  ╰─ {} {:<20} {}",
            Self::slate("▸"),
            "Changed Fields:",
            if changes.is_empty() {
                Self::slate("none")
            } else {
                Self::gold_bold(&changes)
            }
        );
        println!();
        if migration_req {
            println!(
                "  {} To apply changes and reindex: repeat without {} and add {}.",
                Self::gold("💡"),
                Self::violet("--dry-run"),
                Self::violet("--yes")
            );
        } else {
            println!(
                "  {} To apply changes: repeat the same command without {}.",
                Self::gold("💡"),
                Self::violet("--dry-run")
            );
        }
        println!();
        Ok(())
    }

    pub fn render_config(
        cfg: &LightMemConfig,
        updated: bool,
        json: bool,
        effective_db: Option<&Path>,
        global: bool,
    ) -> Result<()> {
        if json {
            let active_db = effective_db
                .map(Path::to_path_buf)
                .unwrap_or_else(|| LightMemConfig::resolve_db_path(global));
            let mut val = cfg.redacted_json()?;
            if let Some(obj) = val.as_object_mut() {
                obj.insert(
                    "config_scope".into(),
                    serde_json::json!("shared across vaults in this configuration root"),
                );
                obj.insert(
                    "offline".into(),
                    serde_json::json!(LightMemConfig::offline_requested()),
                );
                obj.insert(
                    "effective_remote_url".into(),
                    serde_json::json!(cfg.effective_remote_url()),
                );
                obj.insert(
                    "entity_extraction_destination".into(),
                    serde_json::json!(if cfg.has_active_llm()
                        && !cfg.entity_extraction.eq_ignore_ascii_case("off")
                        && !cfg.entity_extraction.is_empty()
                    {
                        Some(cfg.effective_ollama_url())
                    } else {
                        None
                    }),
                );
                obj.insert(
                    "embedding_identity".into(),
                    serde_json::Value::String(cfg.embedding_identity().unwrap_or_default()),
                );
                obj.insert(
                    "active_embedding_summary".into(),
                    serde_json::Value::String(cfg.active_embedding_summary()),
                );
                obj.insert(
                    "active_reranker_summary".into(),
                    serde_json::Value::String(cfg.active_reranker_summary()),
                );
                let provider = Self::model_provider_name(cfg);
                obj.insert(
                    "model_provider".into(),
                    serde_json::Value::String(provider.to_string()),
                );
                obj.insert(
                    "config_file".into(),
                    serde_json::Value::String(
                        LightMemConfig::config_file().to_string_lossy().to_string(),
                    ),
                );
                obj.insert(
                    "active_db".into(),
                    serde_json::Value::String(active_db.to_string_lossy().to_string()),
                );
                obj.insert(
                    "presets".into(),
                    serde_json::json!({
                        "demo": "Deterministic hash search + top memory answer; no downloads; entity extraction off.",
                        "local": "Local ONNX embeddings + QA; entity extraction off. Vault routing is selected separately.",
                        "ollama-cloud": "Local ONNX embeddings + Ollama gemma4:31b-cloud reranker (via localhost:11434)",
                        "ollama-local": "Local ONNX embeddings + Ollama LLM reranker (localhost:11434)"
                    }),
                );
                for key_name in [
                    "ollama_api_key",
                    "openai_api_key",
                    "embedding_api_key",
                    "api_key",
                ] {
                    if let Some(key_val) = obj.get_mut(key_name) {
                        if let Some(key_str) = key_val.as_str() {
                            if !key_str.is_empty() {
                                *key_val = serde_json::Value::String("[REDACTED]".into());
                            }
                        }
                    }
                }
            }
            println!("{}", serde_json::to_string_pretty(&val)?);
            return Ok(());
        }

        if updated {
            println!();
            println!(
                "  {} {}",
                Self::emerald_bold("✓"),
                Self::emerald_bold("Configuration updated successfully")
            );
        }

        println!();
        println!(
            "  {} {}",
            Self::crimson_bold("❖"),
            Self::white_bold("L I G H T M E M  Configuration")
        );
        println!(
            "  {}",
            Self::crimson("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━")
        );

        let active_db = effective_db
            .map(Path::to_path_buf)
            .unwrap_or_else(|| LightMemConfig::resolve_db_path(global));
        let db_mode = Self::vault_mode_label(&active_db);

        println!(
            "  {} {} {}",
            Self::slate("◫"),
            Self::pad_styled("Config Root:", Self::white_bold("Config Root:"), 20),
            Self::format_path(&LightMemConfig::config_dir())
        );
        println!(
            "  {} {} {} {}",
            Self::slate("◈"),
            Self::pad_styled("Active Vault:", Self::white_bold("Active Vault:"), 20),
            Self::format_path(&active_db),
            Self::slate(&format!("({})", db_mode))
        );
        println!(
            "  {} {} shared across vaults in this root",
            Self::slate("✦"),
            Self::pad_styled("Settings Scope:", Self::white_bold("Settings Scope:"), 20)
        );
        println!();

        println!("  ╭─ {}", Self::crimson_bold("ANSWER GENERATION ENGINE"));
        let provider = Self::model_provider_name(cfg);
        println!(
            "  │  {} {:<20} {}",
            Self::slate("▸"),
            "Provider:",
            Self::violet_bold(provider)
        );
        let model_display = if cfg.reranker == "ollama" || cfg.reranker == "auto" {
            "ollama (auto)".to_string()
        } else {
            cfg.reranker.clone()
        };

        println!(
            "  │  {} {:<20} {}",
            Self::slate("▸"),
            "Answer Model:",
            Self::emerald_bold(&model_display)
        );
        println!(
            "  │  {} {:<20} {}",
            Self::slate("▸"),
            "Model Endpoint:",
            Self::model_endpoint_display(cfg, provider)
        );
        println!(
            "  │  {} {:<20} {}",
            Self::slate("▸"),
            "Model API Key:",
            Self::model_api_key_display(cfg, provider)
        );
        let extraction_summary = if !cfg.has_active_llm() {
            Self::slate("skipped (requires LLM)")
        } else if cfg.entity_extraction != "off" && !cfg.entity_extraction.is_empty() {
            Self::gold_bold(&cfg.active_entity_extraction_summary())
        } else {
            Self::slate("off")
        };
        println!(
            "  ╰─ {} {:<20} {}",
            Self::slate("▸"),
            "Entity Extraction:",
            extraction_summary
        );
        println!();

        println!("  ╭─ {}", Self::crimson_bold("VECTOR SEARCH EMBEDDINGS"));
        println!(
            "  │  {} {:<20} {}",
            Self::slate("▸"),
            "Search Embedder:",
            Self::emerald_bold(&cfg.active_embedding_summary())
        );
        let emb_ep_disp = if cfg.backend == "ollama" {
            Self::emerald(&cfg.effective_embedding_url())
        } else {
            Self::slate("local (offline, built-in)")
        };
        println!(
            "  │  {} {:<20} {}",
            Self::slate("▸"),
            "Embedding Endpoint:",
            emb_ep_disp
        );
        if cfg.backend == "ollama" {
            println!(
                "  │  {} {:<20} {}",
                Self::slate("▸"),
                "Embedding API Key:",
                Self::embedding_api_key_display(cfg)
            );
        }
        println!(
            "  ╰─ {} {:<20} {}",
            Self::slate("▸"),
            "Config File:",
            Self::format_path(&LightMemConfig::config_file())
        );
        println!();

        println!("  ╭─ {}", Self::crimson_bold("ROUTING & REMOTE"));
        if let Some(endpoint) = cfg.effective_remote_url() {
            println!(
                "  │  {} {:<20} {}",
                Self::slate("▸"),
                "Remote Server:",
                Self::violet_bold(&endpoint)
            );
            println!(
                "  │  {} {:<20} {}",
                Self::slate("▸"),
                "Remote Credential:",
                if cfg.effective_api_key().is_some() {
                    Self::gold("configured (secret)")
                } else {
                    Self::slate("none")
                }
            );
        } else {
            println!(
                "  │  {} {:<20} {}",
                Self::slate("▸"),
                "Remote Server:",
                Self::slate("not configured (local mode active)")
            );
            println!(
                "  │  {} {:<20} {}",
                Self::slate("▸"),
                "Remote Credential:",
                Self::slate("none (default)")
            );
        }
        println!(
            "  ╰─ {} {:<20} {}",
            Self::slate("▸"),
            "Offline Policy:",
            if LightMemConfig::offline_requested() {
                Self::gold_bold("enabled (forced offline)")
            } else {
                Self::slate("not enforced (normal network access)")
            }
        );
        println!();
        Ok(())
    }

    pub fn render_stats(stats: &StorageStats, db_path: &Path, json: bool) -> Result<()> {
        if json {
            let mut val = serde_json::to_value(stats)?;
            if let Some(obj) = val.as_object_mut() {
                obj.insert(
                    "vector_count".into(),
                    serde_json::json!(stats.total_vectors),
                );
                let categories_map: serde_json::Map<String, serde_json::Value> = stats
                    .by_category
                    .iter()
                    .map(|(k, v)| (k.clone(), serde_json::json!(*v)))
                    .collect();
                obj.insert(
                    "categories".into(),
                    serde_json::Value::Object(categories_map),
                );
                let size_bytes = std::fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);
                obj.insert("storage_size_bytes".into(), serde_json::json!(size_bytes));
                obj.insert(
                    "db_path".into(),
                    serde_json::Value::String(db_path.to_string_lossy().to_string()),
                );
                if let Ok(cfg) = LightMemConfig::try_load() {
                    obj.insert(
                        "backend".into(),
                        serde_json::Value::String(cfg.backend.clone()),
                    );
                    let emb_model = if cfg.backend == "onnx" {
                        cfg.onnx_model
                            .clone()
                            .unwrap_or_else(|| "bge-small".to_string())
                    } else {
                        cfg.embedding_model.clone()
                    };
                    obj.insert(
                        "embedding_model".into(),
                        serde_json::Value::String(emb_model),
                    );
                    obj.insert("reranker".into(), serde_json::Value::String(cfg.reranker));
                }
            }
            println!("{}", serde_json::to_string_pretty(&val)?);
            return Ok(());
        }

        println!("{}", Self::banner_string(Some(db_path), Some(stats)));
        println!();

        let db_str = Self::format_path(db_path);
        println!(
            "  {} {}",
            Self::crimson_bold("◫"),
            Self::white_bold("Vault Storage Telemetry")
        );
        println!(
            "  {} {} {}",
            Self::slate("├─"),
            Self::pad_styled("Database", Self::slate("Database"), 14),
            Self::white_bold(&db_str)
        );
        println!(
            "  {} {} {} total  ({} active, {} expired)",
            Self::slate("├─"),
            Self::pad_styled("Memories", Self::slate("Memories"), 14),
            Self::white_bold(&stats.total_memories.to_string()),
            Self::emerald_bold(&stats.active_memories.to_string()),
            Self::gold(&stats.expired_memories.to_string())
        );
        println!(
            "  {} {} {} embedded",
            Self::slate("╰─"),
            Self::pad_styled("Vectors", Self::slate("Vectors"), 14),
            Self::violet_bold(&stats.total_vectors.to_string())
        );

        if !stats.by_category.is_empty() {
            println!();
            println!(
                "  {} {}",
                Self::crimson_bold("≡"),
                Self::white_bold("Category Distribution")
            );
            let max_count = stats
                .by_category
                .iter()
                .map(|(_, c)| *c)
                .max()
                .unwrap_or(1)
                .max(1);
            for (idx, (cat, count)) in stats.by_category.iter().enumerate() {
                let branch = if idx + 1 == stats.by_category.len() {
                    "╰─"
                } else {
                    "├─"
                };
                let bar_len = ((*count as f32 / max_count as f32) * 16.0).round() as usize;
                let bar = "▰".repeat(bar_len.max(1)).truecolor(220, 38, 38);
                let count_str = count.to_string();
                println!(
                    "  {} {} {}  {}",
                    Self::slate(branch),
                    Self::pad_styled(cat, Self::violet_bold(cat), 14),
                    Self::pad_right_styled(&count_str, Self::white_bold(&count_str), 4),
                    bar
                );
            }
        }
        Ok(())
    }

    pub fn render_link(
        src: &str,
        dst: &str,
        relation: &str,
        weight: f32,
        json: bool,
    ) -> Result<()> {
        if json {
            let obj = serde_json::json!({
                "source": src,
                "target": dst,
                "relation": relation,
                "weight": weight,
                "status": "linked"
            });
            println!("{}", serde_json::to_string_pretty(&obj)?);
            return Ok(());
        }

        let short_src: String = src.chars().take(8).collect();
        let short_dst: String = dst.chars().take(8).collect();

        println!(
            "{} {} ({}) ──{}──▶ ({}) {}",
            Self::crimson_bold("◈"),
            Self::emerald_bold("Linked"),
            Self::gold(&short_src),
            Self::violet_bold(relation),
            Self::gold(&short_dst),
            Self::slate(&format!("[weight: {:.1}]", weight))
        );
        Ok(())
    }

    pub fn render_unlink(
        src: &str,
        dst: &str,
        relation: Option<&str>,
        removed: bool,
        json: bool,
    ) -> Result<()> {
        if json {
            let obj = serde_json::json!({
                "source": src,
                "target": dst,
                "relation": relation,
                "removed": removed
            });
            println!("{}", serde_json::to_string_pretty(&obj)?);
            return Ok(());
        }

        let short_src: String = src.chars().take(8).collect();
        let short_dst: String = dst.chars().take(8).collect();

        if removed {
            println!(
                "{} {} connection between ({}) and ({})",
                Self::crimson_bold("◈"),
                Self::rose("Removed"),
                Self::gold(&short_src),
                Self::gold(&short_dst)
            );
        } else {
            println!(
                "{} No matching link found between ({}) and ({})",
                Self::crimson_bold("◈"),
                Self::gold(&short_src),
                Self::gold(&short_dst)
            );
        }
        Ok(())
    }

    pub fn render_tags(tags: &[(String, usize)], json: bool) -> Result<()> {
        if json {
            let list: Vec<serde_json::Value> = tags
                .iter()
                .map(|(t, c)| serde_json::json!({ "tag": t, "count": c }))
                .collect();
            println!("{}", serde_json::to_string_pretty(&list)?);
            return Ok(());
        }

        if tags.is_empty() {
            println!("\n  {} No active tags found in vault.\n", Self::slate("○"));
            return Ok(());
        }

        println!();
        println!(
            "  {} {}",
            Self::crimson_bold("❖"),
            Self::white_bold("Active Tags")
        );
        println!(
            "  {}",
            Self::crimson("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━")
        );
        let tag_w = tags
            .iter()
            .map(|(t, _)| t.chars().count())
            .max()
            .unwrap_or(3)
            .clamp(20, 44);
        println!(
            "  {} {:>10}",
            Self::pad_styled("TAG", Self::slate("TAG"), tag_w),
            Self::slate("COUNT")
        );
        println!("  {}", Self::slate(&"─".repeat(tag_w + 11)));
        for (tag, count) in tags {
            println!(
                "  {} {}",
                Self::pad_styled(tag, Self::gold(tag), tag_w),
                Self::pad_right_styled(
                    &count.to_string(),
                    Self::white_bold(&count.to_string()),
                    10
                )
            );
        }
        println!();
        Ok(())
    }

    pub fn render_entities(entities: &[crate::models::EntitySummary], json: bool) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(entities)?);
            return Ok(());
        }

        if entities.is_empty() {
            println!(
                "\n  {} No active entities found in vault.\n",
                Self::slate("○")
            );
            return Ok(());
        }

        println!();
        println!(
            "  {} {}",
            Self::crimson_bold("❖"),
            Self::white_bold("Extracted Entities")
        );
        println!(
            "  {}",
            Self::crimson("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━")
        );
        let ent_w = entities
            .iter()
            .map(|e| e.name.chars().count())
            .max()
            .unwrap_or(6)
            .clamp(14, 24);
        let val_w = entities
            .iter()
            .map(|e| e.val.chars().count())
            .max()
            .unwrap_or(5)
            .clamp(20, 36);
        println!(
            "  {} {} {}",
            Self::pad_styled("ENTITY", Self::slate("ENTITY"), ent_w),
            Self::pad_styled("VALUE", Self::slate("VALUE"), val_w),
            Self::pad_right_styled("COUNT", Self::slate("COUNT"), 8)
        );
        println!("  {}", Self::slate(&"─".repeat(ent_w + val_w + 10)));
        for ent in entities {
            let count_s = ent.count.to_string();
            println!(
                "  {} {} {}",
                Self::pad_styled(&ent.name, Self::violet_bold(&ent.name), ent_w),
                Self::pad_styled(&ent.val, Self::gold(&ent.val), val_w),
                Self::pad_right_styled(&count_s, Self::white_bold(&count_s), 8)
            );
        }
        println!();
        Ok(())
    }

    pub fn render_identity_entry(
        action: &str,
        value: &serde_json::Value,
        json: bool,
    ) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(value)?);
            return Ok(());
        }
        println!(
            "\n  {} {} {}",
            Self::emerald_bold("✓"),
            Self::white_bold(action),
            Self::gold(
                value
                    .get("connection_id")
                    .or_else(|| value.get("id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            )
        );
        if let Some(obj) = value.as_object() {
            for (k, v) in obj {
                if v.is_null() {
                    continue;
                }
                let disp = match v {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                println!(
                    "  {} {} {}",
                    Self::slate("▸"),
                    Self::pad_styled(k, Self::slate(k), 16),
                    disp
                );
            }
        }
        println!();
        Ok(())
    }

    pub fn render_identity_list(kind: &str, value: &serde_json::Value, json: bool) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(value)?);
            return Ok(());
        }
        let items = value.as_array().map(Vec::as_slice).unwrap_or(&[]);
        if items.is_empty() {
            println!("\n  {} No {} registered.\n", Self::slate("○"), kind);
            return Ok(());
        }
        println!();
        println!(
            "  {} {} ({})",
            Self::crimson_bold("❖"),
            Self::white_bold(&format!("Registered {}", kind)),
            items.len()
        );
        println!(
            "  {}",
            Self::crimson("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━")
        );
        for item in items {
            let id = item
                .get("connection_id")
                .or_else(|| item.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            let name = item.get("name").and_then(|v| v.as_str());
            let extra = if let Some(scope) = item.get("scope").and_then(|v| v.as_str()) {
                let user = item.get("user_id").and_then(|v| v.as_str()).unwrap_or("");
                let agent = item.get("agent_id").and_then(|v| v.as_str()).unwrap_or("");
                let harness = item
                    .get("harness_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let project = item
                    .get("project_id")
                    .and_then(|v| v.as_str())
                    .map(|p| format!(" project={}", p))
                    .unwrap_or_default();
                format!(
                    "user={} agent={} harness={} scope={}{}",
                    user, agent, harness, scope, project
                )
            } else if let Some(u) = item.get("user_id").and_then(|v| v.as_str()) {
                format!("name={} user={}", name.unwrap_or(id), u)
            } else if let Some(sp) = item.get("skill_path").and_then(|v| v.as_str()) {
                format!("name={} path={}", name.unwrap_or(id), sp)
            } else {
                format!("name={}", name.unwrap_or(id))
            };
            println!(
                "  {} {} {}",
                Self::slate("▸"),
                Self::pad_styled(id, Self::gold(id), 18),
                Self::slate(&extra)
            );
        }
        println!();
        Ok(())
    }

    pub fn render_identity_removed(kind: &str, id: &str, removed: bool, json: bool) -> Result<()> {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "kind": kind,
                    "id": id,
                    "removed": removed,
                }))?
            );
            return Ok(());
        }
        if removed {
            println!(
                "\n  {} Removed {} '{}'\n",
                Self::emerald_bold("✓"),
                kind,
                Self::gold(id)
            );
        } else {
            println!(
                "\n  {} {} '{}' not found\n",
                Self::crimson_bold("✕"),
                kind,
                Self::gold(id)
            );
        }
        Ok(())
    }

    pub fn render_links_list(term: &str, links: &[MemoryLink], json: bool) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(&links)?);
            return Ok(());
        }

        if links.is_empty() {
            println!(
                "\n  {} No relationship links found for '{}'.\n",
                Self::slate("○"),
                term
            );
            return Ok(());
        }

        println!();
        println!(
            "  {} {} '{}'",
            Self::crimson_bold("❖"),
            Self::white_bold("Knowledge Graph Links for"),
            Self::gold(term)
        );
        println!(
            "  {}",
            Self::crimson("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━")
        );
        let rel_w = links
            .iter()
            .map(|l| l.relation.chars().count())
            .max()
            .unwrap_or(8)
            .clamp(16, 26);
        println!(
            "  {} {} {} {}",
            Self::pad_styled("DIRECTION", Self::slate("DIRECTION"), 14),
            Self::pad_styled("RELATION", Self::slate("RELATION"), rel_w),
            Self::pad_styled("CONNECTED ID", Self::slate("CONNECTED ID"), 16),
            Self::pad_right_styled("WEIGHT", Self::slate("WEIGHT"), 8)
        );
        println!("  {}", Self::slate(&"─".repeat(14 + rel_w + 16 + 11)));
        for link in links {
            let is_outgoing = link.source_id == term
                || (link.target_id != term && link.source_id.starts_with(term));
            let (dir, target_id) = if is_outgoing {
                (
                    "outgoing →",
                    link.target_id.chars().take(14).collect::<String>(),
                )
            } else {
                (
                    "← incoming",
                    link.source_id.chars().take(14).collect::<String>(),
                )
            };
            println!(
                "  {} {} {} {:>8.1}",
                Self::pad_styled(dir, Self::slate(dir), 14),
                Self::pad_styled(&link.relation, Self::violet_bold(&link.relation), rel_w),
                Self::pad_styled(&target_id, Self::gold(&target_id), 16),
                link.weight
            );
        }
        println!();
        Ok(())
    }

    pub fn render_related(start_term: &str, results: &[RelatedMemory], json: bool) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(results)?);
            return Ok(());
        }

        println!(
            "\n  {} {} for '{}'",
            Self::crimson_bold("❖"),
            Self::white_bold("MULTI-HOP RELATED MEMORIES"),
            Self::gold(start_term)
        );
        println!(
            "  {}",
            "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━".bright_black()
        );

        if results.is_empty() {
            println!(
                "  {}",
                Self::slate("No connected memories found within specified hops.")
            );
            println!();
            return Ok(());
        }

        println!(
            "  {} {} connected memories found\n",
            Self::crimson_bold("◈"),
            results.len()
        );

        for r in results {
            let short_id: String = r.memory.id.chars().take(8).collect();
            let path_str = r.relation_path.join(" ──▶ ");
            let snippet = if r.memory.content.chars().count() > 100 {
                format!(
                    "{}...",
                    r.memory.content.chars().take(100).collect::<String>()
                )
            } else {
                r.memory.content.clone()
            };

            println!(
                "  {} [{}] {} [{}] {} {}",
                Self::crimson_bold("◈"),
                Self::gold(&format!("Hop {}", r.distance)),
                Self::violet_bold(r.memory.category.as_str()),
                Self::white_bold(&r.memory.title),
                Self::gold(&format!("({})", short_id)),
                Self::slate(&format!("[score: {:.2}]", r.score))
            );
            println!(
                "    {} Path: {}",
                Self::slate("├─"),
                Self::violet_bold(&path_str)
            );
            println!("    {} {}\n", Self::slate("╰─"), Self::slate(&snippet));
        }

        Ok(())
    }

    pub fn render_graph(snapshot: &GraphSnapshot, json: bool) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(snapshot)?);
            return Ok(());
        }

        print!("{}", crate::services::render_terminal(snapshot));
        Ok(())
    }

    pub fn render_autolink(
        new_links: usize,
        total_nodes: usize,
        total_edges: usize,
        json: bool,
    ) -> Result<()> {
        if json {
            let obj = serde_json::json!({
                "new_links": new_links,
                "total_nodes": total_nodes,
                "total_edges": total_edges,
            });
            println!("{}", serde_json::to_string_pretty(&obj)?);
            return Ok(());
        }

        println!(
            "\n  {} {}",
            Self::crimson_bold("❖"),
            Self::white_bold("AUTOLINK VAULT KNOWLEDGE GRAPH")
        );
        println!(
            "  {}",
            "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━".bright_black()
        );
        if new_links > 0 {
            println!(
                "  {} Created {} new knowledge connections across {} memories",
                Self::crimson_bold("✦"),
                Self::emerald_bold(&new_links.to_string()),
                Self::white_bold(&total_nodes.to_string())
            );
        } else {
            println!(
                "  {} Vault is already fully connected (0 new links discovered)",
                Self::crimson_bold("✦")
            );
        }
        println!(
            "  {} Graph state: {} nodes · {} total links",
            Self::crimson_bold("◈"),
            Self::white_bold(&total_nodes.to_string()),
            Self::white_bold(&total_edges.to_string())
        );
        println!(
            "  {} Run {} to inspect the connection tree.\n",
            Self::slate("Tip:"),
            Self::gold("lmem graph")
        );
        Ok(())
    }

    pub fn render_connect(results: &[crate::services::ConnectResult], json: bool) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(results)?);
            return Ok(());
        }

        println!(
            "\n  {} {}",
            Self::crimson_bold("❖"),
            Self::white_bold("CONNECT LIGHTMEM AGENT SKILLS")
        );
        println!(
            "  {}",
            "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━".bright_black()
        );

        if results.is_empty() {
            println!(
                "  {} No agent platforms were selected or detected.",
                Self::slate("▪")
            );
            println!(
                "  {} Run {} to see all supported platforms.",
                Self::slate("Tip:"),
                Self::gold("lmem connect --list")
            );
            println!();
            return Ok(());
        }

        println!(
            "  {} Deployed LightMem skill to {} platform(s):\n",
            Self::crimson_bold("✦"),
            Self::white_bold(&results.len().to_string())
        );

        for r in results {
            let path_str = Self::format_path(&r.target_file);
            let badge = if r.created {
                Self::emerald_bold("[new]")
            } else {
                Self::gold("[updated]")
            };
            println!(
                "  {} [{}] {} {} {}",
                Self::crimson_bold("◈"),
                Self::violet_bold(&r.platform),
                badge,
                Self::white_bold(&path_str),
                Self::slate(&format!("({})", r.message))
            );
        }

        println!();
        println!(
            "  {} Your AI agents can now automatically read and run {} commands!",
            Self::slate("Tip:"),
            Self::gold("lmem")
        );
        println!();
        Ok(())
    }

    pub fn render_platforms_list(
        platforms: &[crate::services::PlatformInfo],
        workspace: bool,
        json: bool,
    ) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(platforms)?);
            return Ok(());
        }

        let mode_str = if workspace {
            "Workspace (local)"
        } else {
            "Global (~/)"
        };
        println!(
            "\n  {} {} {}",
            Self::crimson_bold("❖"),
            Self::white_bold("SUPPORTED AGENT PLATFORMS"),
            Self::slate(&format!("({})", mode_str))
        );
        println!(
            "  {}",
            "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━".bright_black()
        );

        for p in platforms {
            let (status_plain, status) = if p.detected {
                ("● detected", Self::emerald_bold("● detected"))
            } else {
                ("○ not found", Self::slate("○ not found"))
            };
            let path_str = Self::format_path(&p.target_file);
            println!(
                "  {} {} {} {}",
                Self::crimson_bold("▪"),
                Self::pad_styled(&p.id, Self::white_bold(&p.id), 16),
                Self::pad_styled(status_plain, status, 14),
                Self::slate(&path_str)
            );
        }

        println!();
        println!(
            "  {} Run {} to install to a platform, or {} for all.",
            Self::slate("Usage:"),
            Self::gold("lmem connect <platform>"),
            Self::gold("lmem connect all")
        );
        println!();
        Ok(())
    }

    pub fn render_vault_status_overview(
        overview: &crate::models::VaultStatusOverview,
        json: bool,
    ) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(overview)?);
            return Ok(());
        }

        println!(
            "\n  {} {}",
            Self::crimson_bold("❖"),
            Self::white_bold("MANAGED MEMORY VAULTS & CONNECTIONS")
        );
        println!(
            "  {}",
            "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━"
                .bright_black()
        );

        let def_path = Self::format_path(&overview.default_vault.db_path);
        let def_status = if overview.default_vault.db_exists {
            format!(
                "{} active  ·  {} total",
                Self::emerald_bold(&overview.default_vault.active_memories.to_string()),
                Self::slate(&overview.default_vault.total_memories.to_string())
            )
        } else {
            Self::slate("uninitialized (created on first remember)").to_string()
        };

        println!(
            "  {} {} {}",
            Self::crimson_bold("◫"),
            Self::white_bold("Default Vault"),
            Self::slate(&format!("({})", def_path))
        );
        println!("  ├─ Status: {}", def_status);
        println!(
            "  ╰─ Scope:  {}",
            Self::slate("global / standalone (no connection)")
        );

        println!();
        println!(
            "  {} {} {}",
            Self::crimson_bold("◫"),
            Self::white_bold("Registered Connections"),
            Self::slate(&format!("({})", overview.connections.len()))
        );

        if overview.connections.is_empty() {
            println!(
                "  {}",
                Self::slate("○ No harness connections registered yet.")
            );
            println!(
                "    Run '{}' to bind a harness to a project or user.",
                Self::gold("lmem identity connection-add <id> --user <user> --agent <agent> --harness <harness> --project <project>")
            );
        } else {
            let conn_w = overview
                .connections
                .iter()
                .map(|c| c.connection_id.chars().count())
                .max()
                .unwrap_or(10)
                .clamp(12, 20);
            let harness_w = overview
                .connections
                .iter()
                .map(|c| c.harness_id.chars().count())
                .max()
                .unwrap_or(7)
                .clamp(10, 16);
            let user_w = overview
                .connections
                .iter()
                .map(|c| c.user_id.chars().count())
                .max()
                .unwrap_or(4)
                .clamp(10, 16);
            let proj_w = overview
                .connections
                .iter()
                .map(|c| c.project_id.as_deref().unwrap_or("—").chars().count())
                .max()
                .unwrap_or(7)
                .clamp(10, 18);

            println!(
                "  {}",
                "────────────────────────────────────────────────────────────────────────────"
                    .bright_black()
            );
            println!(
                "  {} {} {} {} {} {}",
                Self::pad_styled("CONNECTION", Self::slate("CONNECTION"), conn_w),
                Self::pad_styled("HARNESS", Self::slate("HARNESS"), harness_w),
                Self::pad_styled("USER", Self::slate("USER"), user_w),
                Self::pad_styled("PROJECT", Self::slate("PROJECT"), proj_w),
                Self::pad_styled("SCOPE", Self::slate("SCOPE"), 8),
                Self::slate("MEMORIES")
            );
            println!(
                "  {}",
                "────────────────────────────────────────────────────────────────────────────"
                    .bright_black()
            );

            for c in &overview.connections {
                let project_display = c.project_id.as_deref().unwrap_or("—");
                let scope_display = match c.scope {
                    crate::models::MemoryScope::User => "user",
                    crate::models::MemoryScope::Project => "project",
                    crate::models::MemoryScope::Agent => "agent",
                };
                let mem_display = if c.db_exists {
                    format!("{} active", c.active_memories)
                } else {
                    "uninitialized".into()
                };
                let vault_path = Self::format_path(&c.db_path);

                println!(
                    "  {} {} {} {:<proj_w$} {} {}",
                    Self::pad_styled(&c.connection_id, Self::white_bold(&c.connection_id), conn_w),
                    Self::pad_styled(&c.harness_id, Self::violet_bold(&c.harness_id), harness_w),
                    Self::pad_styled(&c.user_id, Self::gold(&c.user_id), user_w),
                    project_display,
                    Self::pad_styled(scope_display, Self::slate(scope_display), 8),
                    if c.db_exists && c.active_memories > 0 {
                        Self::emerald_bold(&mem_display)
                    } else {
                        Self::slate(&mem_display)
                    }
                );
                println!(
                    "    {} {}",
                    Self::slate("╰─ Vault:"),
                    Self::slate(&vault_path)
                );
            }
            println!(
                "  {}",
                "────────────────────────────────────────────────────────────────────────────"
                    .bright_black()
            );
            println!(
                "  {} Run {} to query or remember within a bound connection.",
                Self::slate("Usage:"),
                Self::gold("lmem --connection <id> recall \"query\"")
            );
        }
        println!();
        Ok(())
    }

    pub fn render_observed_card(idx: usize, total: usize, candidate: &ObservedCandidate) {
        let conf_pct = (candidate.confidence * 100.0).round() as u32;
        println!(
            "  {} [{}] {} {} {}",
            Self::crimson_bold(&format!("{:02}/{:02}.", idx + 1, total)),
            Self::violet_bold(candidate.category.as_str()),
            Self::white_bold(&candidate.title),
            Self::emerald_bold(&format!("({}% confidence)", conf_pct)),
            Self::slate(&format!("[{}]", candidate.provenance))
        );
        let tags_str = if candidate.tags.is_empty() {
            String::new()
        } else {
            format!(" tags: [{}]", candidate.tags.join(", "))
        };
        if !tags_str.is_empty() {
            println!("       {}", Self::slate(&tags_str));
        }
        println!(
            "       {}",
            Self::gold(&format!("\"{}\"", candidate.content))
        );
        println!();
    }

    pub fn render_observed_candidates(
        candidates: &[ObservedCandidate],
        dry_run: bool,
        json: bool,
    ) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(candidates)?);
            return Ok(());
        }

        let mode_label = if dry_run {
            "DRY RUN (PREVIEW ONLY — NOT SAVED)"
        } else {
            "DISCOVERED CANDIDATES"
        };

        println!(
            "\n  {} {} {}",
            Self::crimson_bold("❖"),
            Self::white_bold("OBSERVED CONVERSATIONAL MEMORIES"),
            Self::slate(&format!("({})", mode_label))
        );
        println!(
            "  {}",
            "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━".bright_black()
        );

        if candidates.is_empty() {
            println!(
                "  {}",
                Self::slate("No atomic facts or observations detected in the provided input.")
            );
            println!();
            return Ok(());
        }

        for (i, c) in candidates.iter().enumerate() {
            Self::render_observed_card(i, candidates.len(), c);
        }

        if dry_run {
            println!(
                "  {} Found {} candidate memories. Remove {} to save them.",
                Self::gold("Notice:"),
                candidates.len(),
                Self::crimson_bold("--dry-run")
            );
            println!();
        }

        Ok(())
    }

    pub fn render_observed_summary(
        saved: usize,
        skipped: usize,
        dry_run: bool,
        json: bool,
    ) -> Result<()> {
        if json {
            let res = serde_json::json!({
                "saved": saved,
                "skipped": skipped,
                "dry_run": dry_run,
            });
            println!("{}", serde_json::to_string_pretty(&res)?);
            return Ok(());
        }

        if dry_run {
            println!(
                "  {} Dry-run completed: {} candidates inspected, 0 saved.",
                Self::gold("✦"),
                saved + skipped
            );
        } else {
            println!(
                "  {} Observation ingestion complete: {} saved, {} skipped.",
                Self::emerald_bold("✦"),
                Self::emerald_bold(&saved.to_string()),
                Self::slate(&skipped.to_string())
            );
        }
        println!();
        Ok(())
    }

    /// Render command history list in a branded table format or JSON.
    pub fn render_history(
        entries: &[crate::services::history::CommandHistoryEntry],
        total: usize,
        db_path: &Path,
        json: bool,
    ) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(entries)?);
            return Ok(());
        }

        println!();
        println!(
            "  {} {}",
            Self::crimson_bold("❖"),
            Self::white_bold("L I G H T M E M  Command History")
        );
        println!(
            "  {}",
            Self::crimson("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━")
        );
        println!(
            "  {} {} {}",
            Self::slate("◫"),
            Self::pad_styled("Storage:", "Storage:".dimmed(), 18),
            Self::format_path(db_path).bold()
        );
        let count_str = if entries.len() < total {
            format!("{} recorded (showing latest {})", total, entries.len())
        } else {
            format!("{} recorded", total)
        };
        println!(
            "  {} {} {}",
            Self::slate("◈"),
            Self::pad_styled("Total Entries:", "Total Entries:".dimmed(), 18),
            Self::emerald_bold(&count_str)
        );
        println!();

        if entries.is_empty() {
            println!("  {}", "No command history found.".dimmed());
            println!();
            return Ok(());
        }

        println!(
            "  {} {} {} {} {}",
            Self::pad_styled("#", "#".dimmed(), 6),
            Self::pad_styled("STATUS", "STATUS".dimmed(), 8),
            Self::pad_styled("TIME", "TIME".dimmed(), 14),
            Self::pad_styled("DURATION", "DURATION".dimmed(), 10),
            "COMMAND".dimmed()
        );
        println!(
            "  {}",
            "─────────────────────────────────────────────────────────────".dimmed()
        );

        for (idx, entry) in entries.iter().enumerate() {
            let row_id = if entry.id > 0 {
                entry.id as usize
            } else {
                entries.len() - idx
            };
            let row_num = format!("{:>4}", row_id);
            let (status_plain, status_mark) = if entry.status == "success" {
                ("  ✓", format!("  {}", Self::emerald_bold("✓")))
            } else {
                ("  ✗", format!("  {}", Self::crimson_bold("✗")))
            };
            let status_padded = format!(
                "{}{}",
                status_mark,
                " ".repeat(8usize.saturating_sub(status_plain.chars().count()))
            );
            let time_disp = Self::format_relative_time(&entry.created_at);
            let dur_disp = if entry.duration_ms < 1000 {
                format!("{}ms", entry.duration_ms)
            } else {
                format!("{:.2}s", entry.duration_ms as f64 / 1000.0)
            };

            println!(
                "  {} {} {} {} {}",
                Self::pad_styled(&row_num, Self::slate(&row_num), 6),
                status_padded,
                Self::pad_styled(&time_disp, Self::slate(&time_disp), 14),
                Self::pad_styled(&dur_disp, Self::slate(&dur_disp), 10),
                entry.command.white().bold()
            );
            if let Some(ref err_msg) = entry.error_message {
                if !err_msg.trim().is_empty() {
                    println!(
                        "           {} {}",
                        Self::crimson("↳"),
                        Self::slate(err_msg.trim())
                    );
                }
            }
        }

        println!(
            "  {}",
            "─────────────────────────────────────────────────────────────".dimmed()
        );
        println!(
            "  {} Tip: Filter with '{}', or clear with '{}'.",
            Self::gold("💡"),
            Self::violet("lmem history <query>"),
            Self::violet("lmem history --clear")
        );
        println!();

        Ok(())
    }

    /// Render message confirming command history was cleared.
    pub fn render_history_cleared(cleared_count: usize, json: bool) -> Result<()> {
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "status": "ok",
                    "cleared": cleared_count
                })
            );
            return Ok(());
        }
        println!();
        println!(
            "  {} {}",
            Self::emerald_bold("✓"),
            format!("Command history cleared ({cleared_count} entries removed).")
                .white()
                .bold()
        );
        println!();
        Ok(())
    }

    fn format_relative_time(iso_ts: &str) -> String {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(iso_ts) {
            let now = chrono::Utc::now();
            let diff = now.signed_duration_since(dt.with_timezone(&chrono::Utc));
            let secs = diff.num_seconds();
            if secs < 60 {
                "just now".to_string()
            } else if secs < 3600 {
                format!("{}m ago", secs / 60)
            } else if secs < 86400 {
                format!("{}h ago", secs / 3600)
            } else if secs < 172800 {
                "yesterday".to_string()
            } else if secs < 86400 * 30 {
                format!("{}d ago", secs / 86400)
            } else {
                dt.format("%b %d, %H:%M").to_string()
            }
        } else {
            iso_ts.to_string()
        }
    }

    /// Render a standardized, branded LightMem error card with reasons and actionable suggestions.
    pub fn render_error_fmt(err: &CliErrorCard, fmt: crate::OutputFormat) {
        if fmt.is_md() {
            crate::MdView::render_error(err);
        } else {
            Self::render_error(err, fmt.is_json());
        }
    }

    pub fn render_error(err: &CliErrorCard, json: bool) {
        if json {
            let details_map: serde_json::Map<String, serde_json::Value> = err
                .details
                .iter()
                .map(|(k, v)| {
                    (
                        k.to_lowercase().replace(' ', "_"),
                        serde_json::Value::String(v.to_string()),
                    )
                })
                .collect();
            let mut payload = serde_json::json!({
                "status": "error",
                "title": err.title,
                "reason": err.reason,
                "suggestions": err.suggestions.iter().map(|(l, c)| serde_json::json!({"action": l, "command": c})).collect::<Vec<_>>(),
            });
            if let Some(obj) = payload.as_object_mut() {
                for (k, v) in details_map {
                    obj.insert(k, v);
                }
            }
            eprintln!("{}", payload);
            return;
        }

        eprintln!();
        eprintln!(
            "  {} {}",
            Self::crimson_bold("⚠️ "),
            Self::crimson_bold(err.title)
        );
        eprintln!(
            "  {}",
            Self::crimson("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━")
        );
        let max_label_len = err
            .details
            .iter()
            .map(|(l, _)| l.len() + 1)
            .max()
            .unwrap_or(16)
            .max(16);
        eprintln!(
            "  {} {} {}",
            Self::slate("◈"),
            Self::pad_styled("Reason:", Self::white_bold("Reason:"), max_label_len),
            err.reason
        );
        for (label, val) in err.details {
            let label_colon = format!("{}:", label);
            eprintln!(
                "  {} {} {}",
                Self::slate("◈"),
                Self::pad_styled(&label_colon, Self::white_bold(&label_colon), max_label_len),
                val
            );
        }
        if !err.suggestions.is_empty() {
            eprintln!();
            eprintln!("  {} {}", Self::gold("💡"), Self::white_bold("How to fix:"));
            let max_action_len = err
                .suggestions
                .iter()
                .map(|(a, _)| a.len())
                .max()
                .unwrap_or(18)
                .max(18);
            for (action, cmd) in err.suggestions {
                eprintln!(
                    "    {} {:<width$} {}",
                    Self::slate("•"),
                    action,
                    cmd.cyan(),
                    width = max_action_len + 1
                );
            }
        }
        eprintln!();
    }

    /// Parse and render a model or embedding HTTP error using a standardized LightMem error card.
    /// Returns `true` if the error was recognized as a model error and rendered, or `false` otherwise.
    pub fn try_render_model_error(err_str: &str, json: bool) -> bool {
        Self::try_render_model_error_fmt(err_str, crate::OutputFormat::from_flags(json, false))
    }

    pub fn try_render_model_error_fmt(err_str: &str, fmt: crate::OutputFormat) -> bool {
        let lower_raw = err_str.to_lowercase();
        let is_embedding = lower_raw.contains("/v1/embeddings")
            || lower_raw.contains("/api/embeddings")
            || lower_raw.contains("embedding request")
            || lower_raw.contains("embeddings request")
            || lower_raw.contains("ollama embedding");
        let is_chat = err_str.contains("Chat completions request to")
            || err_str.contains("Ollama QA request to")
            || err_str.contains("/v1/chat/completions")
            || err_str.contains("chat/completions")
            || err_str.contains("/api/generate");

        if !is_chat && !is_embedding {
            return false;
        }

        // Extract endpoint URL
        let endpoint = if let Some(start) = err_str.find("request to ") {
            let rest = &err_str[start + "request to ".len()..];
            let end = rest.find(' ').unwrap_or(rest.len());
            rest[..end].trim()
        } else if let Some(start) = err_str.find("https://") {
            let rest = &err_str[start..];
            let end = rest
                .find(|c: char| c.is_whitespace() || c == ')' || c == '\'' || c == '"')
                .unwrap_or(rest.len());
            rest[..end].trim()
        } else if let Some(start) = err_str.find("http://") {
            let rest = &err_str[start..];
            let end = rest
                .find(|c: char| c.is_whitespace() || c == ')' || c == '\'' || c == '"')
                .unwrap_or(rest.len());
            rest[..end].trim()
        } else {
            ""
        };

        // Extract model name
        let model = if let Some(start) = err_str.find("(model '") {
            let rest = &err_str[start + "(model '".len()..];
            let end = rest.find("')").unwrap_or(rest.len());
            rest[..end].trim()
        } else if let Some(start) = err_str.find("model '") {
            let rest = &err_str[start + "model '".len()..];
            let end = rest.find('\'').unwrap_or(rest.len());
            rest[..end].trim()
        } else {
            ""
        };

        // Extract failure details
        let failure_detail = if let Some(idx) = err_str.rfind("failed:") {
            err_str[idx + "failed:".len()..].trim()
        } else {
            err_str.trim()
        };

        // Check error category
        let lower = failure_detail.to_lowercase();
        let is_401 = lower.contains("401")
            || lower.contains("unauthorized")
            || lower.contains("invalid_api_key")
            || lower.contains("incorrect api key");
        let is_403 = lower.contains("403") || lower.contains("forbidden");
        let is_404 = lower.contains("404") || lower.contains("not found");
        let is_429 =
            lower.contains("429") || lower.contains("rate limit") || lower.contains("quota");
        let is_tls = lower.contains("tls")
            || lower.contains("certificate")
            || lower.contains("x509")
            || lower.contains("webpki");
        let is_connection = lower.contains("connection refused")
            || lower.contains("connection failed")
            || lower.contains("failed to connect")
            || lower.contains("timed out")
            || lower.contains("timeout")
            || lower.contains("dns")
            || lower.contains("could not resolve")
            || lower.contains("network is unreachable")
            || lower.contains("network unreachable");

        let is_local_endpoint = {
            let ep_lower = endpoint.to_lowercase();
            ep_lower.contains("localhost")
                || ep_lower.contains("127.0.0.1")
                || ep_lower.contains("[::1]")
                || ep_lower.contains(":11434")
        };
        let short_detail: String = failure_detail.chars().take(220).collect();

        let mut details_vec: Vec<(&str, String)> = Vec::new();

        let (title, reason_str, suggestions): (&str, String, &[(&str, &str)]) = if is_401 {
            if !model.is_empty() {
                details_vec.push(("Model", model.to_string()));
            }
            if !endpoint.is_empty() {
                details_vec.push(("Endpoint", endpoint.to_string()));
            }
            details_vec.push(("HTTP Status", "401 Unauthorized".to_string()));

            if let Some(pos) = failure_detail.find("401:") {
                let msg = failure_detail[pos + "401:".len()..].trim();
                if !msg.is_empty() {
                    details_vec.push(("Provider Note", msg.to_string()));
                }
            } else if lower.contains("incorrect api key") {
                if let Some(pos) = failure_detail.find("Incorrect API key") {
                    details_vec.push(("Provider Note", failure_detail[pos..].trim().to_string()));
                }
            }

            let env_hint: &'static str = if endpoint.contains("groq.com") {
                "export GROQ_API_KEY=\"gsk-...\""
            } else if endpoint.contains("googleapis.com") {
                "export GEMINI_API_KEY=\"AIza...\""
            } else if endpoint.contains("openrouter.ai") {
                "export OPENROUTER_API_KEY=\"sk-or-...\""
            } else if endpoint.contains("deepseek.com") {
                "export DEEPSEEK_API_KEY=\"sk-...\""
            } else if endpoint.contains("mistral.ai") {
                "export MISTRAL_API_KEY=\"...\""
            } else {
                "export OPENAI_API_KEY=\"sk-...\""
            };

            let auth_suggestions: &'static [(&'static str, &'static str)] = match env_hint {
                "export GROQ_API_KEY=\"gsk-...\"" => &[
                    ("Set API key:", "lmem model --api-key <key>"),
                    ("Set via environment:", "export GROQ_API_KEY=\"gsk-...\""),
                    ("Switch to local model:", "lmem model local"),
                    ("Switch to Ollama:", "lmem model ollama"),
                ],
                "export GEMINI_API_KEY=\"AIza...\"" => &[
                    ("Set API key:", "lmem model --api-key <key>"),
                    ("Set via environment:", "export GEMINI_API_KEY=\"AIza...\""),
                    ("Switch to local model:", "lmem model local"),
                    ("Switch to Ollama:", "lmem model ollama"),
                ],
                "export OPENROUTER_API_KEY=\"sk-or-...\"" => &[
                    ("Set API key:", "lmem model --api-key <key>"),
                    (
                        "Set via environment:",
                        "export OPENROUTER_API_KEY=\"sk-or-...\"",
                    ),
                    ("Switch to local model:", "lmem model local"),
                    ("Switch to Ollama:", "lmem model ollama"),
                ],
                "export DEEPSEEK_API_KEY=\"sk-...\"" => &[
                    ("Set API key:", "lmem model --api-key <key>"),
                    ("Set via environment:", "export DEEPSEEK_API_KEY=\"sk-...\""),
                    ("Switch to local model:", "lmem model local"),
                    ("Switch to Ollama:", "lmem model ollama"),
                ],
                "export MISTRAL_API_KEY=\"...\"" => &[
                    ("Set API key:", "lmem model --api-key <key>"),
                    ("Set via environment:", "export MISTRAL_API_KEY=\"...\""),
                    ("Switch to local model:", "lmem model local"),
                    ("Switch to Ollama:", "lmem model ollama"),
                ],
                _ => &[
                    ("Set API key:", "lmem model --api-key <key>"),
                    ("Set via environment:", "export OPENAI_API_KEY=\"sk-...\""),
                    ("Switch to local model:", "lmem model local"),
                    ("Switch to Ollama:", "lmem model ollama"),
                ],
            };

            (
                "Chat Model Authentication Failed",
                "The endpoint rejected authentication (HTTP 401 Unauthorized). The configured API key is missing or invalid.".to_string(),
                auth_suggestions,
            )
        } else if is_403 {
            if !model.is_empty() {
                details_vec.push(("Model", model.to_string()));
            }
            if !endpoint.is_empty() {
                details_vec.push(("Endpoint", endpoint.to_string()));
            }
            details_vec.push(("HTTP Status", "403 Forbidden".to_string()));
            (
                "Chat Model Access Forbidden",
                "Access to the model or endpoint was forbidden (HTTP 403 Forbidden).".to_string(),
                &[
                    (
                        "Check permissions:",
                        "Verify API key permissions with provider",
                    ),
                    ("Switch to local model:", "lmem config --preset local"),
                ],
            )
        } else if is_404 {
            if !model.is_empty() {
                details_vec.push(("Model", model.to_string()));
            }
            if !endpoint.is_empty() {
                details_vec.push(("Endpoint", endpoint.to_string()));
            }
            details_vec.push(("HTTP Status", "404 Not Found".to_string()));
            (
                "Chat Model Not Found",
                "The requested model or endpoint was not found (HTTP 404 Not Found).".to_string(),
                if is_embedding {
                    &[
                        ("Configure model:", "lmem config --embedding-model <model>"),
                        ("Pull model (Ollama):", "ollama pull <model>"),
                        ("Switch to local ONNX:", "lmem config --backend onnx"),
                    ]
                } else {
                    &[
                        ("Configure model:", "lmem config --answer-model <model>"),
                        ("Pull model (Ollama):", "ollama pull <model>"),
                        ("Switch to local model:", "lmem config --preset local"),
                    ]
                },
            )
        } else if is_429 {
            if !model.is_empty() {
                details_vec.push(("Model", model.to_string()));
            }
            if !endpoint.is_empty() {
                details_vec.push(("Endpoint", endpoint.to_string()));
            }
            details_vec.push(("HTTP Status", "429 Too Many Requests".to_string()));
            (
                "Chat Model Rate Limit Exceeded",
                "API rate limit reached or quota exhausted (HTTP 429 Too Many Requests)."
                    .to_string(),
                &[
                    (
                        "Check provider quota:",
                        "Verify billing and rate limits on provider platform",
                    ),
                    ("Switch provider:", "lmem config --preset groq"),
                    ("Switch to local model:", "lmem config --preset local"),
                ],
            )
        } else if is_tls {
            if !model.is_empty() {
                details_vec.push(("Model", model.to_string()));
            }
            if !endpoint.is_empty() {
                details_vec.push(("Endpoint", endpoint.to_string()));
            }
            if !short_detail.is_empty() {
                details_vec.push(("Detail", short_detail));
            }
            (
                "Chat Model TLS / Certificate Error",
                "Secure TLS connection to the model endpoint failed.".to_string(),
                &[
                    (
                        "Check connectivity:",
                        "Verify system clock (date), DNS, and CA certificates",
                    ),
                    ("Set endpoint URL:", "lmem config --endpoint <url>"),
                    ("Switch to local model:", "lmem config --preset local"),
                ],
            )
        } else if is_connection {
            if !model.is_empty() {
                details_vec.push(("Model", model.to_string()));
            }
            if !endpoint.is_empty() {
                details_vec.push(("Endpoint", endpoint.to_string()));
            }
            if !short_detail.is_empty() {
                details_vec.push(("Detail", short_detail));
            }
            (
                "Chat Model Endpoint Unreachable",
                "Could not connect to the model endpoint.".to_string(),
                if is_local_endpoint {
                    &[
                        ("Start Ollama daemon:", "ollama serve"),
                        ("Set endpoint URL:", "lmem config --endpoint <url>"),
                        ("Switch to local model:", "lmem config --preset local"),
                    ]
                } else {
                    &[
                        (
                            "Check connectivity:",
                            "Verify internet access, DNS, and system clock",
                        ),
                        ("Set endpoint URL:", "lmem config --endpoint <url>"),
                        ("Switch to local model:", "lmem config --preset local"),
                    ]
                },
            )
        } else {
            if !model.is_empty() {
                details_vec.push(("Model", model.to_string()));
            }
            if !endpoint.is_empty() {
                details_vec.push(("Endpoint", endpoint.to_string()));
            }
            (
                "Chat Model Request Failed",
                format!(
                    "Failed to communicate with generative model: {}",
                    failure_detail
                ),
                &[
                    ("Check configuration:", "lmem config"),
                    ("Test embedding engine:", "lmem config --test"),
                    ("Switch to local model:", "lmem config --preset local"),
                ],
            )
        };

        let borrowed_details: Vec<(&str, &str)> =
            details_vec.iter().map(|(k, v)| (*k, v.as_str())).collect();

        Self::render_error_fmt(
            &CliErrorCard {
                title,
                reason: &reason_str,
                details: &borrowed_details,
                suggestions,
            },
            fmt,
        );

        true
    }

    /// Render a known model error or fallback to a general error card for answer generation.
    pub fn render_llm_or_error(err: &anyhow::Error, json: bool) {
        Self::render_llm_or_error_fmt(err, crate::OutputFormat::from_flags(json, false));
    }

    pub fn render_llm_or_error_fmt(err: &anyhow::Error, fmt: crate::OutputFormat) {
        let err_str = err.to_string();
        if !Self::try_render_model_error_fmt(&err_str, fmt) {
            Self::render_error_fmt(
                &CliErrorCard {
                    title: "Answer Generation Failed",
                    reason: &err_str,
                    details: &[],
                    suggestions: &[
                        ("Check configuration:", "lmem config"),
                        ("Test embedding engine:", "lmem config --test"),
                        ("Switch to local model:", "lmem config --preset local"),
                    ],
                },
                fmt,
            );
        }
    }

    /// Try to render any known error (such as model or chat error) as a branded card.
    pub fn try_render_known_error(err: &anyhow::Error, json: bool) -> bool {
        Self::try_render_known_error_fmt(err, crate::OutputFormat::from_flags(json, false))
    }

    pub fn try_render_known_error_fmt(err: &anyhow::Error, fmt: crate::OutputFormat) -> bool {
        if let Some(me) = err.downcast_ref::<crate::models::ModelError>() {
            let formatted = format!(
                "Chat completions request to {} (model '{}') failed: {}",
                me.endpoint, me.model, me.details
            );
            return Self::try_render_model_error_fmt(&formatted, fmt);
        }
        let err_str = err.to_string();
        Self::try_render_model_error_fmt(&err_str, fmt)
    }

    fn print_skill_header(title: &str) {
        println!();
        println!("  {} {}", Self::crimson_bold("❖"), Self::white_bold(title));
        println!(
            "  {}",
            Self::crimson("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━")
        );
    }

    pub fn render_skill_added(
        skill: &crate::models::SkillRecord,
        extractor: &str,
        db_path: &Path,
        json: bool,
    ) -> Result<()> {
        if json {
            let payload = serde_json::json!({
                "skill": skill,
                "keyword_extractor": extractor,
                "skills_db": db_path,
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
            return Ok(());
        }
        Self::print_skill_header("SKILL INDEXED");
        println!(
            "  {} [{}] {}  {} {} {}  {} {}",
            Self::emerald_bold("◈"),
            Self::violet_bold("skill"),
            Self::white_bold(&skill.name),
            Self::emerald_bold(&skill.file_count.to_string()),
            Self::slate("file(s)"),
            Self::slate("·"),
            Self::gold_bold(&skill.keywords.len().to_string()),
            Self::slate("keyword(s)")
        );
        if !skill.description.is_empty() {
            println!(
                "    {} {}",
                Self::slate("├─"),
                Self::slate(&skill.description)
            );
        }
        if !skill.keywords.is_empty() {
            let preview: Vec<&str> = skill.keywords.iter().take(12).map(String::as_str).collect();
            let more = skill.keywords.len().saturating_sub(preview.len());
            let suffix = if more > 0 {
                format!(" (+{} more)", more)
            } else {
                String::new()
            };
            println!(
                "    {} {} {}{}",
                Self::slate("├─"),
                Self::pad_styled("Keywords:", Self::slate("Keywords:"), 12),
                Self::violet(&preview.join(", ")),
                Self::slate(&suffix)
            );
        }
        println!(
            "    {} {} {}",
            Self::slate("├─"),
            Self::pad_styled("Folder:", Self::slate("Folder:"), 12),
            Self::format_path(Path::new(&skill.folder_path))
        );
        println!(
            "    {} {} {}",
            Self::slate("├─"),
            Self::pad_styled("Skills DB:", Self::slate("Skills DB:"), 12),
            Self::format_path(db_path)
        );
        println!(
            "    {} {} {}",
            Self::slate("╰─▸"),
            Self::pad_styled("Extractor:", Self::slate("Extractor:"), 12),
            Self::emerald(&skill.keyword_source)
        );
        println!();
        Ok(())
    }

    pub fn render_skill_sync(report: &crate::models::SkillSyncReport, json: bool) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(report)?);
            return Ok(());
        }
        Self::print_skill_header("SKILLS SYNC COMPLETE");
        println!(
            "  {} Added: {}  {}  Updated: {}  {}  Unchanged: {}  {}  Removed: {}",
            Self::emerald_bold("◈"),
            Self::emerald_bold(&report.added.len().to_string()),
            Self::slate("·"),
            Self::gold_bold(&report.updated.len().to_string()),
            Self::slate("·"),
            Self::white_bold(&report.unchanged.len().to_string()),
            Self::slate("·"),
            Self::crimson_bold(&report.removed.len().to_string()),
        );
        println!(
            "    {} {} {}",
            Self::slate("├─"),
            Self::slate("Extractor:"),
            Self::emerald(&report.keyword_extractor)
        );
        for (idx, (label, badge, list)) in [
            ("Added", Self::emerald_bold("[+]"), &report.added),
            ("Updated", Self::gold_bold("[~]"), &report.updated),
            ("Removed", Self::crimson_bold("[-]"), &report.removed),
        ]
        .iter()
        .enumerate()
        {
            if !list.is_empty() {
                let branch = if idx == 2 { "╰─▸" } else { "├─" };
                println!(
                    "    {} {} {}: {}",
                    Self::slate(branch),
                    badge,
                    Self::white_bold(label),
                    list.join(", ")
                );
            }
        }
        println!();
        Ok(())
    }

    pub fn render_skill_search(
        hits: &[crate::models::SkillSearchHit],
        query: &str,
        include_body: bool,
        json: bool,
    ) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string_pretty(hits)?);
            return Ok(());
        }
        println!();
        if hits.is_empty() {
            println!(
                "  {} {}",
                Self::crimson_bold("⌖"),
                Self::slate(&format!("No matching skills found for \"{}\".", query))
            );
            println!();
            return Ok(());
        }
        let count_label = if hits.len() == 1 { "skill" } else { "skills" };
        println!(
            "  {} Found {} matching {} for {}",
            Self::crimson_bold("⌖"),
            Self::crimson_bold(&hits.len().to_string()),
            count_label,
            Self::white_bold(&format!("\"{}\"", query))
        );
        println!(
            "  {}",
            Self::crimson("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━")
        );
        for (idx, hit) in hits.iter().enumerate() {
            println!(
                "  {} [{}] {} {} {} {}",
                Self::crimson_bold(&format!("{:02}.", idx + 1)),
                Self::violet_bold("skill"),
                Self::white_bold(&hit.skill.name),
                Self::confidence_bar(hit.score),
                Self::rose(&format!("{:.3}", hit.score)),
                Self::slate(&format!("({} kw)", hit.matched_keywords.len()))
            );
            if !hit.skill.description.is_empty() {
                println!("     {} {}", Self::slate("│"), hit.skill.description);
            }
            println!(
                "     {} {} {}: {}",
                Self::slate("│"),
                Self::gold(&hit.matched_source),
                Self::slate("→"),
                Self::slate(&hit.matched_excerpt)
            );
            let mut meta = vec![format!(
                "{} {}",
                Self::slate("Files:"),
                Self::emerald_bold(&hit.matched_files.join(", "))
            )];
            if !hit.matched_keywords.is_empty() {
                meta.push(format!(
                    "{} {}",
                    Self::slate("Matched:"),
                    Self::gold(&hit.matched_keywords.join(", "))
                ));
            }
            if !hit.skill.tags.is_empty() {
                meta.push(format!(
                    "{} {}",
                    Self::slate("Tags:"),
                    Self::violet(&hit.skill.tags.join(", "))
                ));
            }
            println!(
                "     {} {}",
                Self::slate("╰─▸"),
                meta.join(&format!(" {} ", Self::slate("·")))
            );
            if include_body {
                if let Some(ref body) = hit.skill_md {
                    println!(
                        "     {} {}",
                        Self::slate("───"),
                        Self::gold(&hit.skill.skill_md_path)
                    );
                    println!("{}", body);
                }
            }
            if idx + 1 < hits.len() {
                println!();
            }
        }
        println!();
        Ok(())
    }

    pub fn render_skill_list(
        skills: &[crate::models::SkillRecord],
        meta: &crate::models::SkillIndexMeta,
        json: bool,
    ) -> Result<()> {
        if json {
            let payload = serde_json::json!({
                "meta": meta,
                "skills": skills,
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
            return Ok(());
        }
        Self::print_skill_header("AGENT SKILLS INDEX");
        println!(
            "  {} Skills: {}  {}  Keywords: {}  {}  Mode: {}",
            Self::crimson_bold("◈"),
            Self::emerald_bold(&skills.len().to_string()),
            Self::slate("·"),
            Self::gold_bold(&meta.keywords_count.to_string()),
            Self::slate("·"),
            Self::white_bold(&meta.mode)
        );
        println!(
            "  {} {} {}",
            Self::slate("◈"),
            Self::slate("Extractor:"),
            Self::violet(&meta.keyword_extractor)
        );
        println!();
        if skills.is_empty() {
            println!(
                "  {} No skills indexed yet. Run {} or {}.",
                Self::slate("○"),
                Self::gold("lmem skill add <folder>"),
                Self::gold("lmem skill sync")
            );
            println!();
            return Ok(());
        }
        let name_w = skills
            .iter()
            .map(|s| s.name.chars().count())
            .max()
            .unwrap_or(8)
            .clamp(14, 30);
        println!(
            "  {}  {}  {}  {}  {}",
            Self::pad_styled("SKILL", Self::slate("SKILL"), name_w),
            Self::pad_right_styled("FILES", Self::slate("FILES"), 5),
            Self::pad_right_styled("KW", Self::slate("KW"), 4),
            Self::pad_styled("SOURCE", Self::slate("SOURCE"), 14),
            Self::slate("DESCRIPTION")
        );
        println!("  {}", Self::slate(&"─".repeat(name_w + 52)));
        for s in skills {
            let desc: String = if s.description.chars().count() > 48 {
                let head: String = s.description.chars().take(45).collect();
                format!("{}...", head)
            } else {
                s.description.clone()
            };
            let src: String = if s.keyword_source.chars().count() > 14 {
                let head: String = s.keyword_source.chars().take(11).collect();
                format!("{}...", head)
            } else {
                s.keyword_source.clone()
            };
            println!(
                "  {}  {}  {}  {}  {}",
                Self::pad_styled(&s.name, Self::white_bold(&s.name), name_w),
                Self::pad_right_styled(
                    &s.file_count.to_string(),
                    Self::emerald(&s.file_count.to_string()),
                    5
                ),
                Self::pad_right_styled(
                    &s.keywords.len().to_string(),
                    Self::gold(&s.keywords.len().to_string()),
                    4
                ),
                Self::pad_styled(&src, Self::slate(&src), 14),
                Self::slate(&desc)
            );
        }
        println!();
        Ok(())
    }

    pub fn render_skill_get(
        skill: &crate::models::SkillRecord,
        content: &str,
        files: &[String],
        rel_file: Option<&str>,
        json: bool,
    ) -> Result<()> {
        if json {
            let payload = serde_json::json!({
                "skill": skill,
                "file": rel_file.unwrap_or("SKILL.md"),
                "content": content,
                "extra_files": files,
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
            return Ok(());
        }
        Self::print_skill_header(&format!(
            "SKILL: {} ({})",
            skill.name,
            rel_file.unwrap_or("SKILL.md")
        ));
        if !files.is_empty() {
            let shown: Vec<&str> = files.iter().take(8).map(String::as_str).collect();
            let more = files.len().saturating_sub(shown.len());
            let suffix = if more > 0 {
                format!(" (+{} more)", more)
            } else {
                String::new()
            };
            println!(
                "  {} {} {}{}",
                Self::slate("◈"),
                Self::slate("Inside files:"),
                Self::emerald(&shown.join(", ")),
                Self::slate(&suffix)
            );
            println!();
        }
        println!("{}", content);
        Ok(())
    }

    pub fn render_skill_removed(
        name: &str,
        removed: bool,
        purged_files: bool,
        json: bool,
    ) -> Result<()> {
        if json {
            let payload = serde_json::json!({
                "name": name,
                "removed": removed,
                "purged_files": purged_files,
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
            return Ok(());
        }
        Self::print_skill_header("SKILL REMOVE");
        if removed {
            println!(
                "  {} Removed skill '{}' from skills index{}.",
                Self::emerald_bold("◈"),
                Self::white_bold(name),
                if purged_files {
                    " and purged folder"
                } else {
                    ""
                }
            );
        } else {
            println!(
                "  {} Skill '{}' was not found.",
                Self::gold_bold("!"),
                Self::white_bold(name)
            );
        }
        println!();
        Ok(())
    }

    pub fn render_skill_reindexed(count: usize, extractor: &str, json: bool) -> Result<()> {
        if json {
            let payload = serde_json::json!({
                "reindexed": count,
                "keyword_extractor": extractor,
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
            return Ok(());
        }
        Self::print_skill_header("SKILLS REINDEXED");
        println!(
            "  {} Re-extracted keywords for {} skill(s) (extractor: {}).",
            Self::emerald_bold("◈"),
            Self::white_bold(&count.to_string()),
            Self::emerald(extractor)
        );
        println!();
        Ok(())
    }
}

/// Standardized CLI Error description for `CliView::render_error`.
#[derive(Debug, Clone)]
pub struct CliErrorCard<'a> {
    pub title: &'a str,
    pub reason: &'a str,
    pub details: &'a [(&'a str, &'a str)],
    pub suggestions: &'a [(&'a str, &'a str)],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_try_render_model_error_exact_user_string() {
        let err = "Chat completions request to https://api.openai.com/v1/chat/completions (model 'gpt-4o-mini') failed: https://api.openai.com/v1/chat/completions: status code 401";
        assert!(CliView::try_render_model_error(err, false));
        assert!(CliView::try_render_model_error(err, true));
    }

    #[test]
    fn test_try_render_model_error_variants() {
        let auth_err = "Chat completions request to https://api.openai.com/v1/chat/completions (model 'gpt-4o-mini') failed: status code 401: Incorrect API key provided";
        assert!(CliView::try_render_model_error(auth_err, false));

        let not_found_err = "Chat completions request to http://localhost:11434/v1/chat/completions (model 'qwen2.5:3b') failed: status code 404: model not found";
        assert!(CliView::try_render_model_error(not_found_err, false));

        let rate_err = "Chat completions request to https://api.openai.com/v1/chat/completions (model 'gpt-4o-mini') failed: status code 429: rate limit exceeded";
        assert!(CliView::try_render_model_error(rate_err, false));

        let conn_err = "Chat completions request to http://localhost:11434/v1/chat/completions (model 'bonsai-2:2b') failed: Connection refused";
        assert!(CliView::try_render_model_error(conn_err, false));

        let non_model_err = "Sqlite error: database disk image is malformed";
        assert!(!CliView::try_render_model_error(non_model_err, false));

        let emb_404 = "Embeddings request to http://localhost:11434/v1/embeddings (model 'bad-emb') failed: status code 404: model not found";
        assert!(CliView::try_render_model_error(emb_404, false));
        assert!(CliView::try_render_model_error(emb_404, true));
    }

    #[test]
    fn test_ansi_safe_column_padding() {
        let padded = CliView::pad_styled("tag-a", CliView::gold("tag-a"), 12);
        let right = CliView::pad_right_styled("42", CliView::white_bold("42"), 6);
        assert!(padded.ends_with(&" ".repeat(7)));
        assert!(right.starts_with(&" ".repeat(4)));
    }

    #[test]
    fn test_confidence_bar_reflects_low_scores_without_stretching() {
        let bar = CliView::confidence_bar(0.08);
        assert_eq!(bar.matches('▰').count(), 1);
        assert_eq!(bar.matches('▱').count(), 9);
    }

    #[test]
    fn test_try_render_cloud_connection_and_tls_errors() {
        let cloud_conn = "Chat completions request to https://api.groq.com/openai/v1/chat/completions (model 'openai/gpt-oss-120b') failed: Dns Failed: resolve dns name 'api.groq.com:443'";
        assert!(CliView::try_render_model_error(cloud_conn, false));
        assert!(CliView::try_render_model_error(cloud_conn, true));

        let tls_err = "Chat completions request to https://api.groq.com/openai/v1/chat/completions (model 'openai/gpt-oss-120b') failed: Connection Failed: tls connection init failed: invalid peer certificate";
        assert!(CliView::try_render_model_error(tls_err, false));
        assert!(CliView::try_render_model_error(tls_err, true));
    }
}
