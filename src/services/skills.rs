use crate::models::{
    compute_sha256_hex, LightMemConfig, SkillAddOptions, SkillChunkRecord, SkillRecord,
};
use crate::repositories::sqlite_repo::extract_clean_fts_tokens;
use crate::services::reranker::OllamaReranker;
use anyhow::{Context, Result};
use chrono::Utc;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSkillFrontmatter {
    pub name: Option<String>,
    pub description: String,
    pub tags: Vec<String>,
    pub body: String,
}

#[derive(Debug, Clone)]
pub struct PreparedSkill {
    pub record: SkillRecord,
    pub chunks: Vec<SkillChunkRecord>,
}

#[derive(Debug, Clone)]
pub enum SkillProgress {
    Scanning {
        total_skills: usize,
    },
    Prepared {
        total_skills: usize,
        total_files: usize,
    },
    Extracting {
        skill_name: String,
        skill_idx: usize,
        total_skills: usize,
    },
    Done {
        total_skills: usize,
    },
}

fn unquote_yaml(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].trim().to_string()
    } else {
        s.to_string()
    }
}

fn parse_inline_tags(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    inner
        .split(',')
        .map(unquote_yaml)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Parse YAML frontmatter (`name`, `description`, `tags`) and markdown body from a `SKILL.md` document.
pub fn parse_skill_markdown(raw_md: &str) -> ParsedSkillFrontmatter {
    let normalized = raw_md.replace("\r\n", "\n");
    let mut name: Option<String> = None;
    let mut description = String::new();
    let mut tags: Vec<String> = Vec::new();
    let mut body = normalized.clone();

    if let Some(after_open) = normalized.strip_prefix("---\n") {
        if let Some(end_idx) = after_open
            .find("\n---\n")
            .or_else(|| after_open.find("\n---"))
        {
            let fm = &after_open[..end_idx];
            let rest_start = end_idx + 4;
            body = if after_open[end_idx..].starts_with("\n---\n") {
                after_open[end_idx + 5..].to_string()
            } else if rest_start <= after_open.len() {
                after_open[rest_start..]
                    .trim_start_matches('\n')
                    .to_string()
            } else {
                String::new()
            };

            let lines: Vec<&str> = fm.lines().collect();
            let mut i = 0usize;
            while i < lines.len() {
                let line = lines[i];
                let indent = line.len() - line.trim_start().len();
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    i += 1;
                    continue;
                }
                if let Some((k_raw, v_raw)) = trimmed.split_once(':') {
                    let key = k_raw.trim();
                    let val = v_raw.trim();
                    if indent == 0 && key == "name" && !val.is_empty() {
                        name = Some(unquote_yaml(val));
                    } else if indent == 0 && key == "description" {
                        if matches!(val, "|" | "|-" | ">" | ">-") {
                            let mut block = Vec::new();
                            i += 1;
                            while i < lines.len() {
                                let next = lines[i];
                                let next_indent = next.len() - next.trim_start().len();
                                if !next.trim().is_empty() && next_indent == 0 {
                                    i -= 1;
                                    break;
                                }
                                if !next.trim().is_empty() {
                                    block.push(next.trim());
                                }
                                i += 1;
                            }
                            description = block.join(" ");
                        } else {
                            description = unquote_yaml(val);
                        }
                    } else if key == "tags" {
                        if val.is_empty() {
                            i += 1;
                            while i < lines.len() {
                                let next = lines[i].trim();
                                if let Some(item) = next.strip_prefix("- ") {
                                    let clean = unquote_yaml(item);
                                    if !clean.is_empty() {
                                        tags.push(clean);
                                    }
                                    i += 1;
                                } else if next.is_empty() {
                                    i += 1;
                                } else {
                                    i -= 1;
                                    break;
                                }
                            }
                        } else {
                            tags.extend(parse_inline_tags(val));
                        }
                    }
                }
                i += 1;
            }
        }
    }

    if description.trim().is_empty() {
        for para in body.split("\n\n") {
            let clean = para.trim();
            if !clean.is_empty() && !clean.starts_with('#') && !clean.starts_with("```") {
                description = clean.lines().map(str::trim).collect::<Vec<_>>().join(" ");
                if description.len() > 280 {
                    let mut end = 280;
                    while !description.is_char_boundary(end) {
                        end -= 1;
                    }
                    description.truncate(end);
                }
                break;
            }
        }
    }

    let mut dedup = BTreeSet::new();
    let unique_tags: Vec<String> = tags
        .into_iter()
        .filter(|t| dedup.insert(t.to_ascii_lowercase()))
        .collect();

    ParsedSkillFrontmatter {
        name,
        description,
        tags: unique_tags,
        body,
    }
}

pub fn validate_skill_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    anyhow::ensure!(
        !trimmed.is_empty()
            && !trimmed.contains('/')
            && !trimmed.contains('\\')
            && trimmed != "."
            && trimmed != ".."
            && !trimmed.starts_with('.'),
        "Invalid skill name '{}': must be a single non-hidden directory name",
        raw
    );
    Ok(trimmed.to_string())
}

fn is_ignored_dir_name(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".obsidian"
            | "__pycache__"
            | "node_modules"
            | ".venv"
            | "venv"
            | "target"
            | ".pytest_cache"
            | ".mypy_cache"
            | ".next"
    )
}

fn is_supported_text_file(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
        if matches!(
            name,
            "Dockerfile" | "Makefile" | "README" | "LICENSE" | "SKILL.md"
        ) {
            return true;
        }
        if name == ".DS_Store" || name.ends_with(".pyc") || name.ends_with(".pyo") {
            return false;
        }
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "md" | "txt"
            | "rst"
            | "adoc"
            | "py"
            | "rs"
            | "js"
            | "mjs"
            | "cjs"
            | "ts"
            | "tsx"
            | "jsx"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "ps1"
            | "swift"
            | "go"
            | "java"
            | "kt"
            | "c"
            | "cc"
            | "cpp"
            | "h"
            | "hpp"
            | "rb"
            | "php"
            | "lua"
            | "sql"
            | "json"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "cfg"
            | "conf"
            | "xml"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "svg"
            | "env"
    )
}

fn load_ignore_patterns(skill_dir: &Path) -> Vec<String> {
    let mut patterns = Vec::new();
    for fname in [".lmemignore", ".gitignore"] {
        if let Ok(raw) = std::fs::read_to_string(skill_dir.join(fname)) {
            for line in raw.lines() {
                let p = line.trim();
                if !p.is_empty() && !p.starts_with('#') && !p.starts_with('!') {
                    patterns.push(p.trim_start_matches("./").trim_end_matches('/').to_string());
                }
            }
        }
    }
    patterns
}

fn matches_ignore(rel: &str, patterns: &[String]) -> bool {
    for pat in patterns {
        if let Some(ext) = pat.strip_prefix("*.") {
            if rel.ends_with(&format!(".{}", ext)) {
                return true;
            }
        } else if rel == pat
            || rel.starts_with(&format!("{}/", pat))
            || rel.rsplit('/').next() == Some(pat.as_str())
        {
            return true;
        }
    }
    false
}

pub fn collect_skill_extra_files(
    skill_dir: &Path,
    max_file_bytes: usize,
    max_extra_files: usize,
) -> Result<Vec<(String, String)>> {
    let ignores = load_ignore_patterns(skill_dir);
    let mut collected_paths = Vec::new();

    fn walk(root: &Path, cur: &Path, ignores: &[String], out: &mut Vec<PathBuf>) -> Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(cur)
            .with_context(|| format!("Failed to read skill directory {}", cur.display()))?
            .filter_map(|e| e.ok())
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let fname = entry.file_name();
            let fname_str = fname.to_string_lossy();
            if fname_str == ".DS_Store" {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let Ok(rel_path) = path.strip_prefix(root) else {
                continue;
            };
            let rel_str = rel_path.to_string_lossy().replace('\\', "/");
            if ft.is_dir() {
                if !is_ignored_dir_name(&fname_str) && !matches_ignore(&rel_str, ignores) {
                    walk(root, &path, ignores, out)?;
                }
            } else if ft.is_file()
                && !rel_str.eq_ignore_ascii_case("SKILL.md")
                && !matches_ignore(&rel_str, ignores)
                && is_supported_text_file(&path)
            {
                out.push(path);
            }
        }
        Ok(())
    }

    walk(skill_dir, skill_dir, &ignores, &mut collected_paths)?;
    let mut results = Vec::new();
    for path in collected_paths.into_iter().take(max_extra_files) {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.len() == 0 || meta.len() as usize > max_file_bytes {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        if let Ok(text) = String::from_utf8(bytes) {
            if !text.trim().is_empty() {
                let rel = path
                    .strip_prefix(skill_dir)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                results.push((rel, text));
            }
        }
    }
    Ok(results)
}

fn split_markdown_sections(body: &str) -> Vec<(Option<String>, String)> {
    let mut sections: Vec<(Option<String>, String)> = Vec::new();
    let mut current_heading: Option<String> = None;
    let mut current_lines: Vec<&str> = Vec::new();
    let mut in_code_fence = false;

    for line in body.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
        }
        let is_heading = !in_code_fence
            && (trimmed.starts_with("# ")
                || trimmed.starts_with("## ")
                || trimmed.starts_with("### ")
                || trimmed.starts_with("#### "));
        if is_heading {
            let text = current_lines.join("\n");
            if !text.trim().is_empty() {
                sections.push((current_heading.take(), text));
            }
            current_heading = Some(trimmed.trim_start_matches('#').trim().to_string());
            current_lines.clear();
            current_lines.push(line);
        } else {
            current_lines.push(line);
        }
    }
    let tail = current_lines.join("\n");
    if !tail.trim().is_empty() {
        sections.push((current_heading, tail));
    }
    sections
}

fn split_text_sections(text: &str, max_chars: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.len() <= max_chars {
        return vec![trimmed.to_string()];
    }
    let mut out = Vec::new();
    let mut buf = String::new();
    for line in trimmed.lines() {
        if !buf.is_empty() && buf.len() + line.len() + 1 > max_chars {
            out.push(std::mem::take(&mut buf));
        }
        if !buf.is_empty() {
            buf.push('\n');
        }
        buf.push_str(line);
    }
    if !buf.trim().is_empty() {
        out.push(buf);
    }
    out
}

pub fn install_skill_folder(
    source_dir: &Path,
    skills_root: &Path,
    name_override: Option<&str>,
    symlink: bool,
) -> Result<(String, PathBuf)> {
    anyhow::ensure!(
        source_dir.is_dir(),
        "Skill path is not a directory: {}",
        source_dir.display()
    );
    let skill_md = source_dir.join("SKILL.md");
    anyhow::ensure!(
        skill_md.is_file(),
        "Skill folder '{}' must contain a SKILL.md file",
        source_dir.display()
    );
    let raw_md = std::fs::read_to_string(&skill_md)
        .with_context(|| format!("Failed to read {}", skill_md.display()))?;
    let parsed = parse_skill_markdown(&raw_md);
    let raw_name = name_override
        .map(str::to_string)
        .or(parsed.name)
        .or_else(|| {
            source_dir
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
        })
        .context("Could not infer skill name from folder or SKILL.md")?;
    let skill_name = validate_skill_name(&raw_name)?;

    std::fs::create_dir_all(skills_root).with_context(|| {
        format!(
            "Failed to create skills directory {}",
            skills_root.display()
        )
    })?;
    let dest_dir = skills_root.join(&skill_name);

    let same_location = match (
        std::fs::canonicalize(source_dir),
        std::fs::canonicalize(&dest_dir),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if same_location {
        return Ok((skill_name, dest_dir));
    }

    if dest_dir.exists() || std::fs::symlink_metadata(&dest_dir).is_ok() {
        let meta = std::fs::symlink_metadata(&dest_dir)?;
        if meta.file_type().is_symlink() {
            std::fs::remove_file(&dest_dir)?;
        } else {
            std::fs::remove_dir_all(&dest_dir)?;
        }
    }

    if symlink {
        let abs_source = std::fs::canonicalize(source_dir)
            .with_context(|| format!("Failed to resolve {}", source_dir.display()))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&abs_source, &dest_dir).with_context(|| {
            format!(
                "Failed to symlink {} -> {}",
                dest_dir.display(),
                abs_source.display()
            )
        })?;
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&abs_source, &dest_dir).with_context(|| {
            format!(
                "Failed to symlink {} -> {}",
                dest_dir.display(),
                abs_source.display()
            )
        })?;
    } else {
        copy_skill_dir_filtered(source_dir, &dest_dir)?;
    }

    Ok((skill_name, dest_dir))
}

fn copy_skill_dir_filtered(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".DS_Store" || is_ignored_dir_name(&name_str) || name_str.ends_with(".pyc") {
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        if ft.is_dir() {
            copy_skill_dir_filtered(&src_path, &dst_path)?;
        } else if ft.is_file() {
            std::fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

const SKILL_KEYWORD_STOPWORDS: &[&str] = &[
    "this", "that", "with", "from", "when", "where", "which", "while", "will", "would", "could",
    "should", "there", "their", "these", "those", "them", "they", "then", "than", "into", "onto",
    "have", "has", "had", "does", "done", "make", "made", "used", "uses", "using", "only", "also",
    "more", "most", "some", "such", "very", "each", "both", "need", "needs", "file", "files",
    "step", "steps", "flow", "rule", "rules", "note", "notes", "example", "examples", "check",
    "never", "always", "keep", "clean", "cleanly",
];

fn split_subwords(raw: &str) -> Vec<String> {
    raw.split(|c: char| !c.is_alphanumeric())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.len() >= 2 && !SKILL_KEYWORD_STOPWORDS.contains(&s.as_str()))
        .collect()
}

fn push_unique_kw(out: &mut Vec<String>, seen: &mut HashSet<String>, kw: &str) {
    let clean = kw.trim().to_ascii_lowercase();
    if clean.len() < 2 || clean.len() > 64 || SKILL_KEYWORD_STOPWORDS.contains(&clean.as_str()) {
        return;
    }
    if seen.insert(clean.clone()) {
        out.push(clean);
    }
}

pub fn extract_local_skill_keywords(
    skill_name: &str,
    parsed: &ParsedSkillFrontmatter,
    extra_files: &[(String, String)],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    push_unique_kw(&mut out, &mut seen, skill_name);
    for part in split_subwords(skill_name) {
        push_unique_kw(&mut out, &mut seen, &part);
    }
    for tag in &parsed.tags {
        push_unique_kw(&mut out, &mut seen, tag);
        for part in split_subwords(tag) {
            push_unique_kw(&mut out, &mut seen, &part);
        }
    }
    for tok in extract_clean_fts_tokens(&parsed.description) {
        push_unique_kw(&mut out, &mut seen, &tok);
        for part in split_subwords(&tok) {
            push_unique_kw(&mut out, &mut seen, &part);
        }
    }
    for (heading, _) in split_markdown_sections(&parsed.body) {
        if let Some(h) = heading {
            for tok in extract_clean_fts_tokens(&h) {
                push_unique_kw(&mut out, &mut seen, &tok);
                for part in split_subwords(&tok) {
                    push_unique_kw(&mut out, &mut seen, &part);
                }
            }
        }
    }
    for (rel, _) in extra_files {
        for part in split_subwords(rel) {
            push_unique_kw(&mut out, &mut seen, &part);
        }
    }

    let mut freq: HashMap<String, usize> = HashMap::new();
    let mut count_text = |txt: &str| {
        for tok in extract_clean_fts_tokens(txt) {
            for part in split_subwords(&tok) {
                if !seen.contains(&part) && !part.chars().all(|c| c.is_ascii_digit()) {
                    *freq.entry(part).or_insert(0) += 1;
                }
            }
        }
    };
    count_text(&parsed.body);
    for (_, content) in extra_files.iter().take(20) {
        count_text(content);
    }

    let mut ranked: Vec<(String, usize)> = freq.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (tok, _) in ranked {
        if out.len() >= 35 {
            break;
        }
        push_unique_kw(&mut out, &mut seen, &tok);
    }
    out.truncate(35);
    out
}

fn is_offline_mode() -> bool {
    LightMemConfig::offline_requested()
}

fn build_skill_keyword_prompt(
    skill_name: &str,
    parsed: &ParsedSkillFrontmatter,
    extra_files: &[(String, String)],
) -> (&'static str, String) {
    let system_prompt = "Extract important search keywords for this AI agent skill. Return JSON: {\"keywords\": [\"...\"]}. Return 10 to 25 lowercase single words or short 2-word terms covering the skill's purpose, tools, commands, file formats, domains, and trigger words.";
    let mut user_prompt = format!(
        "Skill: {}\nDescription: {}\n",
        skill_name,
        parsed.description.trim()
    );
    if !parsed.tags.is_empty() {
        user_prompt.push_str(&format!("Tags: {}\n", parsed.tags.join(", ")));
    }
    if !extra_files.is_empty() {
        let file_names: Vec<&str> = extra_files
            .iter()
            .take(20)
            .map(|(p, _)| p.as_str())
            .collect();
        user_prompt.push_str(&format!("Files: {}\n", file_names.join(", ")));
    }
    let body_excerpt: String = parsed.body.trim().chars().take(3500).collect();
    if !body_excerpt.is_empty() {
        user_prompt.push_str("\nInstructions:\n");
        user_prompt.push_str(&body_excerpt);
        user_prompt.push('\n');
    }
    let mut extra_budget = 1500usize;
    for (rel, content) in extra_files.iter().take(10) {
        if extra_budget == 0 {
            break;
        }
        let take_len = extra_budget.min(400);
        let snippet: String = content.trim().chars().take(take_len).collect();
        if !snippet.is_empty() {
            extra_budget = extra_budget.saturating_sub(snippet.chars().count());
            user_prompt.push_str(&format!("\nFile {}:\n{}\n", rel, snippet));
        }
    }
    (system_prompt, user_prompt)
}

pub fn extract_skill_keywords(
    skill_name: &str,
    parsed: &ParsedSkillFrontmatter,
    extra_files: &[(String, String)],
    config: &LightMemConfig,
) -> (Vec<String>, String) {
    let local_kw = extract_local_skill_keywords(skill_name, parsed, extra_files);
    if !is_offline_mode() {
        if let Some(llm) = OllamaReranker::from_config(config) {
            let (sys, usr) = build_skill_keyword_prompt(skill_name, parsed, extra_files);
            match llm.extract_keywords(sys, &usr, 256) {
                Ok((source, llm_kw)) if !llm_kw.is_empty() => {
                    let mut merged = Vec::new();
                    let mut seen = HashSet::new();
                    push_unique_kw(&mut merged, &mut seen, skill_name);
                    for part in split_subwords(skill_name) {
                        push_unique_kw(&mut merged, &mut seen, &part);
                    }
                    for tag in &parsed.tags {
                        push_unique_kw(&mut merged, &mut seen, tag);
                    }
                    for kw in &llm_kw {
                        push_unique_kw(&mut merged, &mut seen, kw);
                        for part in split_subwords(kw) {
                            push_unique_kw(&mut merged, &mut seen, &part);
                        }
                    }
                    for kw in &local_kw {
                        if merged.len() >= 40 {
                            break;
                        }
                        push_unique_kw(&mut merged, &mut seen, kw);
                    }
                    merged.truncate(40);
                    return (merged, source);
                }
                Ok(_) => {}
                Err(err) => {
                    eprintln!(
                        "Warning: Answer LLM keyword extraction failed for '{}': {}. Using local keywords.",
                        skill_name, err
                    );
                }
            }
        }
    }
    (local_kw, "local".to_string())
}

pub fn extract_query_keywords(query: &str, config: &LightMemConfig) -> (Vec<String>, String) {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for tok in extract_clean_fts_tokens(query) {
        push_unique_kw(&mut out, &mut seen, &tok);
        for part in split_subwords(&tok) {
            push_unique_kw(&mut out, &mut seen, &part);
        }
    }

    if !is_offline_mode() && out.len() >= 2 {
        if let Some(llm) = OllamaReranker::from_config(config) {
            let sys = "Extract 3 to 12 lowercase search keywords (tools, actions, domains, synonyms) to match an AI agent skill for this request. Return JSON: {\"keywords\": [\"...\"]}.";
            if let Ok((source, llm_kw)) = llm.extract_keywords(sys, query.trim(), 128) {
                if !llm_kw.is_empty() {
                    for kw in &llm_kw {
                        push_unique_kw(&mut out, &mut seen, kw);
                        for part in split_subwords(kw) {
                            push_unique_kw(&mut out, &mut seen, &part);
                        }
                    }
                    out.truncate(24);
                    return (out, source);
                }
            }
        }
    }

    out.truncate(24);
    (out, "local".to_string())
}

pub fn prepare_skill_from_dir(
    skill_dir: &Path,
    config: &LightMemConfig,
    opts: &SkillAddOptions,
) -> Result<PreparedSkill> {
    let skill_md_path = skill_dir.join("SKILL.md");
    anyhow::ensure!(
        skill_md_path.is_file(),
        "Missing SKILL.md in {}",
        skill_dir.display()
    );
    let raw_md = std::fs::read_to_string(&skill_md_path)
        .with_context(|| format!("Failed to read {}", skill_md_path.display()))?;
    let parsed = parse_skill_markdown(&raw_md);
    let raw_name = opts
        .name
        .clone()
        .or_else(|| parsed.name.clone())
        .or_else(|| {
            skill_dir
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
        })
        .context("Unable to determine skill name")?;
    let skill_name = validate_skill_name(&raw_name)?;

    let extra_files = if opts.skip_files {
        Vec::new()
    } else {
        collect_skill_extra_files(skill_dir, opts.max_file_bytes, opts.max_extra_files)?
    };

    let mut hash_buf = Vec::new();
    hash_buf.extend_from_slice(if opts.skip_files { b"1|" } else { b"0|" });
    hash_buf.extend_from_slice(raw_md.as_bytes());
    for (rel, content) in &extra_files {
        hash_buf.push(0);
        hash_buf.extend_from_slice(rel.as_bytes());
        hash_buf.push(0);
        hash_buf.extend_from_slice(content.as_bytes());
    }
    let content_hash = compute_sha256_hex(&hash_buf);

    let (keywords, keyword_source) =
        extract_skill_keywords(&skill_name, &parsed, &extra_files, config);

    let skill_id = format!("skill:{}", skill_name);
    let mut chunks: Vec<SkillChunkRecord> = Vec::new();
    let mut next_idx = 0usize;

    let file_summary_list: Vec<&str> = extra_files
        .iter()
        .take(30)
        .map(|(p, _)| p.as_str())
        .collect();
    let mut header_text = format!("skill: {}\ndescription: {}", skill_name, parsed.description);
    if !parsed.tags.is_empty() {
        header_text.push_str(&format!("\ntags: {}", parsed.tags.join(", ")));
    }
    if !keywords.is_empty() {
        header_text.push_str(&format!("\nkeywords: {}", keywords.join(", ")));
    }
    if !file_summary_list.is_empty() {
        header_text.push_str(&format!("\nfiles: {}", file_summary_list.join(", ")));
    }
    chunks.push(SkillChunkRecord {
        id: format!("{}::{}", skill_id, next_idx),
        skill_id: skill_id.clone(),
        skill_name: skill_name.clone(),
        source_rel_path: "SKILL.md#header".to_string(),
        chunk_kind: "header".to_string(),
        chunk_index: next_idx,
        content: header_text,
    });
    next_idx += 1;

    for (heading, section_text) in split_markdown_sections(&parsed.body) {
        let prefix = match heading {
            Some(ref h) if !h.is_empty() => format!("skill:{} section:{}\n", skill_name, h),
            _ => format!("skill:{}\n", skill_name),
        };
        for part in split_text_sections(&section_text, 1500) {
            chunks.push(SkillChunkRecord {
                id: format!("{}::{}", skill_id, next_idx),
                skill_id: skill_id.clone(),
                skill_name: skill_name.clone(),
                source_rel_path: "SKILL.md".to_string(),
                chunk_kind: "body".to_string(),
                chunk_index: next_idx,
                content: format!("{}{}", prefix, part),
            });
            next_idx += 1;
        }
    }

    for (rel_path, content) in &extra_files {
        let prefix = format!("skill:{} file:{}\n", skill_name, rel_path);
        for part in split_text_sections(content, 1500) {
            chunks.push(SkillChunkRecord {
                id: format!("{}::{}", skill_id, next_idx),
                skill_id: skill_id.clone(),
                skill_name: skill_name.clone(),
                source_rel_path: rel_path.clone(),
                chunk_kind: "file".to_string(),
                chunk_index: next_idx,
                content: format!("{}{}", prefix, part),
            });
            next_idx += 1;
        }
    }

    let now = Utc::now();
    let record = SkillRecord {
        id: skill_id,
        name: skill_name,
        description: parsed.description,
        tags: parsed.tags,
        keywords,
        keyword_source,
        folder_path: skill_dir.display().to_string(),
        skill_md_path: skill_md_path.display().to_string(),
        content_hash,
        file_count: 1 + extra_files.len(),
        created_at: now,
        updated_at: now,
    };

    Ok(PreparedSkill { record, chunks })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_parse_skill_frontmatter_variants() {
        let folded = "---\nname: family-vault\ndescription: >-\n  Manage family documents\n  in ~/Documents/FamilyVault.\nmetadata:\n  tags: [family, documents, vault]\n---\n# Family Vault\n\nBody paragraph.\n";
        let p = parse_skill_markdown(folded);
        assert_eq!(p.name.as_deref(), Some("family-vault"));
        assert_eq!(
            p.description,
            "Manage family documents in ~/Documents/FamilyVault."
        );
        assert_eq!(p.tags, vec!["family", "documents", "vault"]);
        assert!(p.body.contains("# Family Vault"));

        let list_tags = "---\nname: sample\ndescription: \"Quoted description\"\ntags:\n  - alpha\n  - beta\n---\nHello world\n";
        let p2 = parse_skill_markdown(list_tags);
        assert_eq!(p2.description, "Quoted description");
        assert_eq!(p2.tags, vec!["alpha", "beta"]);
    }

    #[test]
    fn test_prepare_skill_extracts_keywords_and_sections_without_embeddings() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("demo-skill");
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        let mut long_body =
            String::from("---\nname: demo-skill\ndescription: Inspect erlang beam bytecode\ntags: [bytecode, reverse]\n---\n# Intro\n\n");
        for i in 0..80 {
            long_body.push_str(&format!(
                "Instruction block {} for beam disassembly and ELF headers.\n",
                i
            ));
        }
        std::fs::write(dir.join("SKILL.md"), long_body).unwrap();
        std::fs::write(
            dir.join("scripts/helper.py"),
            "def run_helper():\n    return 'helper active'\n",
        )
        .unwrap();

        let cfg = LightMemConfig::default(); // local ONNX QA, no active chat LLM
        let prep = prepare_skill_from_dir(&dir, &cfg, &SkillAddOptions::default()).unwrap();
        assert_eq!(prep.record.name, "demo-skill");
        assert_eq!(prep.record.file_count, 2);
        assert_eq!(prep.record.keyword_source, "local");
        assert!(prep.record.keywords.contains(&"erlang".to_string()));
        assert!(prep.record.keywords.contains(&"beam".to_string()));
        assert!(prep.record.keywords.contains(&"bytecode".to_string()));
        assert!(prep.chunks.iter().any(|c| c.chunk_kind == "header"));
        assert!(prep
            .chunks
            .iter()
            .any(|c| c.chunk_kind == "file" && c.source_rel_path == "scripts/helper.py"));
    }
}
