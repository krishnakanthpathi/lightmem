use crate::models::{
    EntitySummary, GraphSnapshot, LightMemConfig, MemoryConflict, MemoryLink, MemoryRecord,
    MemoryStatus, PaginatedMemories, RelatedMemory, ScoredMemory, SkillIndexMeta, SkillRecord,
    SkillSearchHit, SkillSyncReport, StorageStats, VaultStatusOverview,
};
use crate::services::{
    AnswerResult, BundleImportResult, BundleManifest, CommandHistoryEntry, ConnectResult,
    ObservedCandidate, PlatformInfo,
};
use crate::views::cli_view::{CliErrorCard, CliView};
use crate::BackupEntry;
use anyhow::Result;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OutputFormat {
    #[default]
    Terminal,
    Json,
    Markdown,
}

impl OutputFormat {
    pub fn from_flags(json: bool, md: bool) -> Self {
        if md {
            Self::Markdown
        } else if json {
            Self::Json
        } else {
            Self::Terminal
        }
    }

    pub fn is_json(self) -> bool {
        self == Self::Json
    }

    pub fn is_md(self) -> bool {
        self == Self::Markdown
    }

    pub fn is_machine(self) -> bool {
        self != Self::Terminal
    }
}

pub struct MdView;

impl MdView {
    fn append_memory(
        out: &mut String,
        heading: &str,
        m: &MemoryRecord,
        score: Option<f32>,
        hop_and_path: Option<(usize, &[String])>,
        links: Option<&[MemoryLink]>,
        saved_paths: Option<&[PathBuf]>,
    ) {
        let _ = writeln!(out, "{heading}");
        let _ = writeln!(out, "- **ID:** `{}`", m.id);
        let status_label = match m.status {
            MemoryStatus::Active => "active",
            MemoryStatus::Expired => "expired",
        };
        let mut meta = format!(
            "- **Category:** `{}` | **Status:** `{}` | **Confidence:** `{:.2}`",
            m.category.as_str(),
            status_label,
            m.confidence
        );
        if let Some(s) = score {
            let _ = write!(meta, " | **Score:** `{:.3}`", s);
        }
        let _ = writeln!(out, "{meta}");
        if let Some((dist, path)) = hop_and_path {
            let _ = writeln!(
                out,
                "- **Hop:** `{}` | **Path:** `{}`",
                dist,
                path.join(" -> ")
            );
        }
        if !m.tags.is_empty() {
            let _ = writeln!(out, "- **Tags:** `{}`", m.tags.join("`, `"));
        }
        if !m.entities.is_empty() {
            let ents: Vec<String> = m
                .entities
                .iter()
                .map(|e| format!("{}={}", e.name, e.val))
                .collect();
            let _ = writeln!(out, "- **Entities:** `{}`", ents.join("`, `"));
        }
        if !m.attachments.is_empty() {
            let atts: Vec<String> = m
                .attachments
                .iter()
                .map(|a| format!("{} ({}, {} bytes)", a.filename, a.media_kind, a.size_bytes))
                .collect();
            let _ = writeln!(out, "- **Attachments:** {}", atts.join(", "));
        }
        if let Some(exp) = m.expired_at {
            let _ = writeln!(out, "- **Expires:** `{}`", exp.to_rfc3339());
        }
        let _ = writeln!(out);
        if !m.content.trim().is_empty() {
            let _ = writeln!(out, "{}", m.content.trim());
            let _ = writeln!(out);
        }
        if let Some(paths) = saved_paths {
            if !paths.is_empty() {
                let _ = writeln!(out, "#### Saved Attachments");
                for p in paths {
                    let _ = writeln!(out, "- `{}`", p.display());
                }
                let _ = writeln!(out);
            }
        }
        if let Some(edge_list) = links {
            if !edge_list.is_empty() {
                let _ = writeln!(out, "#### Links ({})", edge_list.len());
                Self::append_links(out, Some(&m.id), edge_list);
                let _ = writeln!(out);
            }
        }
    }

    fn append_links(out: &mut String, self_id: Option<&str>, links: &[MemoryLink]) {
        for link in links {
            if let Some(id) = self_id {
                if link.source_id == id || (link.target_id != id && link.source_id.starts_with(id))
                {
                    let _ = writeln!(
                        out,
                        "- `outgoing` `--{}-->` `{}` (weight `{:.1}`)",
                        link.relation, link.target_id, link.weight
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "- `incoming` `<--{}--` `{}` (weight `{:.1}`)",
                        link.relation, link.source_id, link.weight
                    );
                }
            } else {
                let _ = writeln!(
                    out,
                    "- `{}` `--{}-->` `{}` (weight `{:.1}`)",
                    link.source_id, link.relation, link.target_id, link.weight
                );
            }
        }
    }

    pub fn render_recall(
        query: &str,
        results: &[ScoredMemory],
        db_path: &Path,
        saved_paths: Option<&[PathBuf]>,
    ) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Recall: \"{}\"\n", query);
        let _ = writeln!(out, "## Structure");
        let _ = writeln!(out, "- **Vault:** `{}`", CliView::format_path(db_path));
        let _ = writeln!(out, "- **Count:** {}\n", results.len());
        let _ = writeln!(out, "## Memories");
        if results.is_empty() {
            let _ = writeln!(out, "No relevant memories found.");
        } else {
            let _ = writeln!(out);
            for (idx, r) in results.iter().enumerate() {
                let heading = format!(
                    "### {}. [{}] {}",
                    idx + 1,
                    r.memory.category.as_str(),
                    r.memory.title
                );
                Self::append_memory(
                    &mut out,
                    &heading,
                    &r.memory,
                    Some(r.score),
                    None,
                    None,
                    None,
                );
            }
        }
        if let Some(paths) = saved_paths {
            if !paths.is_empty() {
                let _ = writeln!(out, "## Saved Attachments");
                for p in paths {
                    let _ = writeln!(out, "- `{}`", p.display());
                }
            }
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_paginated_list(
        paginated: &PaginatedMemories,
        db_path: &Path,
        saved_paths: Option<&[PathBuf]>,
    ) -> Result<()> {
        let mut out = String::new();
        let start_idx = if paginated.items.is_empty() {
            0
        } else {
            paginated.offset + 1
        };
        let end_idx = paginated.offset + paginated.items.len();

        let _ = writeln!(out, "# Memories\n");
        let _ = writeln!(out, "## Structure");
        let _ = writeln!(out, "- **Vault:** `{}`", CliView::format_path(db_path));
        let _ = writeln!(
            out,
            "- **Showing:** {}-{} of {}",
            start_idx, end_idx, paginated.total
        );
        let _ = writeln!(
            out,
            "- **Page:** {}/{} (offset `{}`, limit `{}`)",
            paginated.page, paginated.total_pages, paginated.offset, paginated.limit
        );
        let _ = writeln!(out, "- **Has More:** {}\n", paginated.has_more);

        let _ = writeln!(out, "## Memories");
        if paginated.items.is_empty() {
            let _ = writeln!(out, "No memories found.");
        } else {
            let _ = writeln!(out);
            for (idx, m) in paginated.items.iter().enumerate() {
                let num = paginated.offset + idx + 1;
                let heading = format!("### {}. [{}] {}", num, m.category.as_str(), m.title);
                Self::append_memory(&mut out, &heading, m, None, None, None, None);
            }
        }
        if let Some(paths) = saved_paths {
            if !paths.is_empty() {
                let _ = writeln!(out, "## Saved Attachments");
                for p in paths {
                    let _ = writeln!(out, "- `{}`", p.display());
                }
                let _ = writeln!(out);
            }
        }
        if paginated.has_more {
            let _ = writeln!(
                out,
                "Next: `lmem list --page {} -l {} --md`",
                paginated.page + 1,
                paginated.limit
            );
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_inspect_list(
        items: &[(&MemoryRecord, &[MemoryLink], &[PathBuf])],
        db_path: &Path,
    ) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Memory Inspection\n");
        let _ = writeln!(out, "## Structure");
        let _ = writeln!(out, "- **Vault:** `{}`", CliView::format_path(db_path));
        let _ = writeln!(out, "- **Count:** {}\n", items.len());
        let _ = writeln!(out, "## Memories\n");
        for (idx, (m, links, saved)) in items.iter().enumerate() {
            let heading = format!("### {}. [{}] {}", idx + 1, m.category.as_str(), m.title);
            let saved_opt = if saved.is_empty() { None } else { Some(*saved) };
            Self::append_memory(&mut out, &heading, m, None, None, Some(links), saved_opt);
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_remembered(
        memory: &MemoryRecord,
        conflicts: &[MemoryConflict],
        superseded: bool,
        db_path: &Path,
        warning: Option<&str>,
    ) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Stored Memory\n");
        let _ = writeln!(out, "## Structure");
        let _ = writeln!(out, "- **Vault:** `{}`", CliView::format_path(db_path));
        let _ = writeln!(out, "- **Superseded:** {}\n", superseded);
        if let Some(w) = warning {
            let _ = writeln!(out, "## Notice\n{}\n", w);
        }
        let _ = writeln!(out, "## Memory\n");
        let heading = format!("### [{}] {}", memory.category.as_str(), memory.title);
        Self::append_memory(&mut out, &heading, memory, None, None, None, None);
        if !conflicts.is_empty() {
            let _ = writeln!(out, "## Conflicts ({})", conflicts.len());
            for c in conflicts {
                let _ = writeln!(
                    out,
                    "- `{}` ({:.0}% match): {}",
                    c.older_memory.id,
                    c.similarity * 100.0,
                    c.older_memory.title
                );
            }
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_answer(result: &AnswerResult) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Answer\n");
        let _ = writeln!(out, "{}\n", result.answer.trim());
        let _ = writeln!(out, "## Structure");
        let _ = writeln!(out, "- **Confidence:** `{:.0}%`", result.confidence * 100.0);
        let _ = writeln!(out, "- **Engine:** `{}`", result.reranker_used);
        if let Some(m) = &result.selected_memory {
            let _ = writeln!(
                out,
                "- **Source Memory:** `{}` ([{}] {})",
                m.id,
                m.category.as_str(),
                m.title
            );
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_graph(snapshot: &GraphSnapshot) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Knowledge Graph\n");
        let _ = writeln!(out, "## Structure");
        let _ = writeln!(out, "- **Nodes:** {}", snapshot.nodes.len());
        let _ = writeln!(out, "- **Edges:** {}\n", snapshot.edges.len());

        let _ = writeln!(out, "## Memories");
        if snapshot.nodes.is_empty() {
            let _ = writeln!(out, "No memories in graph.\n");
        } else {
            for n in &snapshot.nodes {
                let tags = if n.tags.is_empty() {
                    String::new()
                } else {
                    format!(", tags: `{}`", n.tags.join(", "))
                };
                let _ = writeln!(
                    out,
                    "- `{}` | [{}] **{}** (degree `{}`, conf `{:.2}`{}) — {}",
                    n.id, n.category, n.label, n.degree, n.confidence, tags, n.snippet
                );
            }
            let _ = writeln!(out);
        }

        let _ = writeln!(out, "## Links");
        if snapshot.edges.is_empty() {
            let _ = writeln!(out, "No links in graph.");
        } else {
            for e in &snapshot.edges {
                let _ = writeln!(
                    out,
                    "- `{}` `--{}-->` `{}` (weight `{:.1}`)",
                    e.source, e.relation, e.target, e.weight
                );
            }
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_related(start_term: &str, results: &[RelatedMemory]) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Related Memories for `{}`\n", start_term);
        let _ = writeln!(out, "## Structure");
        let _ = writeln!(out, "- **Start:** `{}`", start_term);
        let _ = writeln!(out, "- **Connected:** {}\n", results.len());
        let _ = writeln!(out, "## Memories & Links");
        if results.is_empty() {
            let _ = writeln!(out, "No connected memories found.");
        } else {
            let _ = writeln!(out);
            for (idx, r) in results.iter().enumerate() {
                let heading = format!(
                    "### {}. [{}] {}",
                    idx + 1,
                    r.memory.category.as_str(),
                    r.memory.title
                );
                Self::append_memory(
                    &mut out,
                    &heading,
                    &r.memory,
                    Some(r.score),
                    Some((r.distance, &r.relation_path)),
                    None,
                    None,
                );
            }
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_links_list(term: &str, links: &[MemoryLink]) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Links for `{}`\n", term);
        let _ = writeln!(out, "## Links ({})", links.len());
        if links.is_empty() {
            let _ = writeln!(out, "No relationship links found.");
        } else {
            Self::append_links(&mut out, Some(term), links);
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_link(src: &str, dst: &str, relation: &str, weight: f32) -> Result<()> {
        println!(
            "# Link Created\n\n- `{}` `--{}-->` `{}` (weight `{:.1}`)",
            src, relation, dst, weight
        );
        Ok(())
    }

    pub fn render_unlink(
        src: &str,
        dst: &str,
        relation: Option<&str>,
        removed: bool,
    ) -> Result<()> {
        println!(
            "# Unlink\n\n- **Source:** `{}`\n- **Target:** `{}`\n- **Relation:** `{}`\n- **Removed:** {}",
            src,
            dst,
            relation.unwrap_or("*"),
            removed
        );
        Ok(())
    }

    pub fn render_autolink(new_links: usize, total_nodes: usize, total_edges: usize) -> Result<()> {
        println!(
            "# Autolink Complete\n\n## Structure\n- **New Links:** {}\n- **Nodes:** {}\n- **Total Links:** {}",
            new_links, total_nodes, total_edges
        );
        Ok(())
    }

    pub fn render_conflicts(
        conflicts: &[MemoryConflict],
        resolved: bool,
        db_path: &Path,
    ) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Memory Conflicts\n");
        let _ = writeln!(out, "## Structure");
        let _ = writeln!(out, "- **Vault:** `{}`", CliView::format_path(db_path));
        let _ = writeln!(out, "- **Resolved:** {}", resolved);
        let _ = writeln!(out, "- **Count:** {}\n", conflicts.len());
        let _ = writeln!(out, "## Conflicts");
        if conflicts.is_empty() {
            let _ = writeln!(out, "No conflicts found.");
        } else {
            for (idx, c) in conflicts.iter().enumerate() {
                let _ = writeln!(
                    out,
                    "\n### {}. {} ({:.0}% similarity, {:.0}% overlap)",
                    idx + 1,
                    c.newer_memory.title,
                    c.similarity * 100.0,
                    c.overlap_ratio * 100.0
                );
                let _ = writeln!(
                    out,
                    "- **Older (`{}`):** {}",
                    c.older_memory.id,
                    c.older_memory.content.trim()
                );
                let _ = writeln!(
                    out,
                    "- **Newer (`{}`):** {}",
                    c.newer_memory.id,
                    c.newer_memory.content.trim()
                );
            }
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_tags(tags: &[(String, usize)]) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Tags ({})\n", tags.len());
        if tags.is_empty() {
            let _ = writeln!(out, "No tags found.");
        } else {
            for (t, c) in tags {
                let _ = writeln!(out, "- `{}` ({})", t, c);
            }
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_entities(entities: &[EntitySummary]) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Entities ({})\n", entities.len());
        if entities.is_empty() {
            let _ = writeln!(out, "No entities found.");
        } else {
            for e in entities {
                let _ = writeln!(out, "- `{}` = `{}` ({})", e.name, e.val, e.count);
            }
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_stats(stats: &StorageStats, db_path: &Path) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Vault Stats\n");
        let _ = writeln!(out, "## Structure");
        let _ = writeln!(out, "- **Vault:** `{}`", CliView::format_path(db_path));
        let _ = writeln!(out, "- **Total Memories:** {}", stats.total_memories);
        let _ = writeln!(out, "- **Active:** {}", stats.active_memories);
        let _ = writeln!(out, "- **Expired:** {}", stats.expired_memories);
        let _ = writeln!(out, "- **Vectors:** {}", stats.total_vectors);
        if !stats.by_category.is_empty() {
            let _ = writeln!(out, "\n## Categories");
            for (cat, count) in &stats.by_category {
                let _ = writeln!(out, "- `{}`: {}", cat, count);
            }
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_context(value: &serde_json::Value) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Active Context\n");
        if let Some(obj) = value.as_object() {
            for (k, v) in obj {
                if v.is_null() {
                    continue;
                }
                let disp = v
                    .as_str()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| v.to_string());
                let _ = writeln!(out, "- **{}:** `{}`", k, disp);
            }
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_vault_status_overview(overview: &VaultStatusOverview) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Vaults & Connections\n");
        let _ = writeln!(out, "## Default Vault");
        let _ = writeln!(
            out,
            "- **Path:** `{}`",
            CliView::format_path(&overview.default_vault.db_path)
        );
        let _ = writeln!(out, "- **Exists:** {}", overview.default_vault.db_exists);
        let _ = writeln!(
            out,
            "- **Memories:** {} active / {} total\n",
            overview.default_vault.active_memories, overview.default_vault.total_memories
        );
        let _ = writeln!(out, "## Connections ({})", overview.connections.len());
        if overview.connections.is_empty() {
            let _ = writeln!(out, "No connections registered.");
        } else {
            for c in &overview.connections {
                let _ = writeln!(
                    out,
                    "- `{}` | harness: `{}` | user: `{}` | scope: `{:?}` | project: `{}` | {} active (`{}`)",
                    c.connection_id,
                    c.harness_id,
                    c.user_id,
                    c.scope,
                    c.project_id.as_deref().unwrap_or("-"),
                    c.active_memories,
                    CliView::format_path(&c.db_path)
                );
            }
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_observed_candidates(
        candidates: &[ObservedCandidate],
        dry_run: bool,
    ) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "# Observed Candidates{}\n",
            if dry_run { " (Dry Run)" } else { "" }
        );
        let _ = writeln!(out, "## Memories ({})", candidates.len());
        if candidates.is_empty() {
            let _ = writeln!(out, "No atomic facts or observations detected.");
        } else {
            for (idx, c) in candidates.iter().enumerate() {
                let _ = writeln!(
                    out,
                    "\n### {}. [{}] {}",
                    idx + 1,
                    c.category.as_str(),
                    c.title
                );
                let _ = writeln!(out, "- **Confidence:** `{:.2}`", c.confidence);
                if !c.tags.is_empty() {
                    let _ = writeln!(out, "- **Tags:** `{}`", c.tags.join("`, `"));
                }
                let _ = writeln!(out, "\n{}", c.content.trim());
            }
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_observed_summary(saved: usize, skipped: usize, dry_run: bool) -> Result<()> {
        println!(
            "# Observation Summary\n\n- **Saved:** {}\n- **Skipped:** {}\n- **Dry Run:** {}",
            saved, skipped, dry_run
        );
        Ok(())
    }

    pub fn render_saved_observed(records: &[MemoryRecord], db_path: &Path) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Saved Observed Memories\n");
        let _ = writeln!(out, "## Structure");
        let _ = writeln!(out, "- **Vault:** `{}`", CliView::format_path(db_path));
        let _ = writeln!(out, "- **Saved:** {}\n", records.len());
        let _ = writeln!(out, "## Memories\n");
        for (idx, m) in records.iter().enumerate() {
            let heading = format!("### {}. [{}] {}", idx + 1, m.category.as_str(), m.title);
            Self::append_memory(&mut out, &heading, m, None, None, None, None);
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_paths(paths: &[PathBuf]) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Attachment Paths ({})\n", paths.len());
        for p in paths {
            let _ = writeln!(out, "- `{}`", p.display());
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_dedup(merged: usize) -> Result<()> {
        println!("# Deduplicate\n\n- **Merged:** {}", merged);
        Ok(())
    }

    pub fn render_forget(id: &str, ok: bool, hard: bool) -> Result<()> {
        println!(
            "# Delete Memory\n\n- **ID:** `{}`\n- **Success:** {}\n- **Hard Deleted:** {}",
            id, ok, hard
        );
        Ok(())
    }

    pub fn render_delete_batch(ids: &[String], hard: bool) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Deleted Memories ({})\n", ids.len());
        let _ = writeln!(out, "- **Hard Deleted:** {}\n", hard);
        for id in ids {
            let _ = writeln!(out, "- `{}`", id);
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_clear(
        removed: usize,
        hard: bool,
        db_path: &Path,
        backup_path: Option<&Path>,
    ) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Clear Vault\n");
        let _ = writeln!(out, "- **Vault:** `{}`", CliView::format_path(db_path));
        let _ = writeln!(out, "- **Removed:** {}", removed);
        let _ = writeln!(out, "- **Hard Deleted:** {}", hard);
        if let Some(bp) = backup_path {
            let _ = writeln!(out, "- **Backup:** `{}`", bp.display());
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_export(exported_path: &Path, is_json_backup: bool) -> Result<()> {
        println!(
            "# Export Complete\n\n- **Format:** `{}`\n- **Path:** `{}`",
            if is_json_backup { "json" } else { "okf" },
            exported_path.display()
        );
        Ok(())
    }

    pub fn render_import(count: usize, file: &Path) -> Result<()> {
        println!(
            "# Import Complete\n\n- **Imported:** {}\n- **File:** `{}`",
            count,
            file.display()
        );
        Ok(())
    }

    pub fn render_bundle_export(bundle_path: &Path, manifest: &BundleManifest) -> Result<()> {
        println!(
            "# Bundle Export\n\n- **Path:** `{}`\n- **Memories:** {}\n- **Links:** {}\n- **Attachments:** {} ({} bytes)",
            bundle_path.display(),
            manifest.stats.total_memories,
            manifest.stats.total_links,
            manifest.stats.total_attachments,
            manifest.stats.total_attachment_bytes
        );
        Ok(())
    }

    pub fn render_bundle_import(res: &BundleImportResult) -> Result<()> {
        println!(
            "# Bundle Import\n\n- **Mode:** `{}`\n- **File:** `{}`\n- **Memories:** {}\n- **Attachments:** {} ({} bytes)",
            res.mode,
            res.bundle_file.display(),
            res.memories_imported,
            res.attachments_extracted,
            res.total_attachment_bytes
        );
        Ok(())
    }

    pub fn render_bundle_info(manifest: &BundleManifest, bundle_path: &Path) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Bundle Info\n");
        let _ = writeln!(out, "- **File:** `{}`", bundle_path.display());
        let _ = writeln!(out, "- **Format:** `{}`", manifest.format);
        let _ = writeln!(out, "- **Version:** `{}`", manifest.lightmem_version);
        let _ = writeln!(out, "- **Memories:** {}", manifest.stats.total_memories);
        let _ = writeln!(out, "- **Links:** {}", manifest.stats.total_links);
        let _ = writeln!(
            out,
            "- **Attachments:** {} ({} bytes)",
            manifest.stats.total_attachments, manifest.stats.total_attachment_bytes
        );
        print!("{out}");
        Ok(())
    }

    pub fn render_backups_list(entries: &[BackupEntry], backup_dir: &Path) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Backups\n");
        let _ = writeln!(
            out,
            "- **Directory:** `{}`\n- **Count:** {}\n",
            CliView::format_path(backup_dir),
            entries.len()
        );
        for e in entries {
            let _ = writeln!(
                out,
                "- `{}` ({} bytes, {})",
                e.filename,
                e.size_bytes,
                e.modified_at.format("%Y-%m-%d %H:%M:%S UTC")
            );
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_history(
        entries: &[CommandHistoryEntry],
        total: usize,
        db_path: &Path,
    ) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Command History\n");
        let _ = writeln!(out, "- **DB:** `{}`", CliView::format_path(db_path));
        let _ = writeln!(out, "- **Total:** {}\n", total);
        for e in entries {
            let _ = writeln!(
                out,
                "- `#{} ` `[{}]` `{}` ({}ms, {})",
                e.id, e.status, e.command, e.duration_ms, e.created_at
            );
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_history_cleared(count: usize) -> Result<()> {
        println!("# History Cleared\n\n- **Removed:** {}", count);
        Ok(())
    }

    pub fn render_version() -> Result<()> {
        println!(
            "# LightMem Version\n\n- **Name:** `lightmem`\n- **Version:** `{}`\n- **MCP:** {}",
            env!("CARGO_PKG_VERSION"),
            cfg!(feature = "mcp")
        );
        Ok(())
    }

    pub fn render_config(
        cfg: &LightMemConfig,
        updated: bool,
        effective_db: Option<&Path>,
        global: bool,
    ) -> Result<()> {
        let active_db = effective_db
            .map(Path::to_path_buf)
            .unwrap_or_else(|| LightMemConfig::resolve_db_path(global));
        let mut out = String::new();
        let _ = writeln!(
            out,
            "# LightMem Config{}\n",
            if updated { " (Updated)" } else { "" }
        );
        let _ = writeln!(
            out,
            "- **Active Vault:** `{}`",
            CliView::format_path(&active_db)
        );
        let _ = writeln!(
            out,
            "- **Config File:** `{}`",
            CliView::format_path(&LightMemConfig::config_file())
        );
        let _ = writeln!(
            out,
            "- **Answer Model:** `{}`",
            cfg.active_reranker_summary()
        );
        let _ = writeln!(
            out,
            "- **Embeddings:** `{}`",
            cfg.active_embedding_summary()
        );
        let _ = writeln!(
            out,
            "- **Entity Extraction:** `{}`",
            cfg.active_entity_extraction_summary()
        );
        if let Some(remote) = cfg.effective_remote_url() {
            let _ = writeln!(out, "- **Remote URL:** `{}`", remote);
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_configuration_plan(cfg: &LightMemConfig, plan: &serde_json::Value) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Configuration Preview (Dry Run)\n");
        let _ = writeln!(
            out,
            "- **Config File:** `{}`",
            plan["config_file"].as_str().unwrap_or_default()
        );
        let _ = writeln!(
            out,
            "- **Selected Vault:** `{}`",
            plan["selected_db"].as_str().unwrap_or_default()
        );
        let _ = writeln!(
            out,
            "- **Answer Model:** `{}`",
            cfg.active_reranker_summary()
        );
        let _ = writeln!(
            out,
            "- **Embeddings:** `{}`",
            cfg.active_embedding_summary()
        );
        let _ = writeln!(
            out,
            "- **Migration Required:** {}",
            plan["migration_required"] == true
        );
        print!("{out}");
        Ok(())
    }

    pub fn render_connect(results: &[ConnectResult]) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Connect LightMem Skills ({})\n", results.len());
        for r in results {
            let _ = writeln!(
                out,
                "- **{}:** `{}` ({})",
                r.platform,
                CliView::format_path(&r.target_file),
                r.message
            );
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_platforms_list(platforms: &[PlatformInfo], workspace: bool) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "# Supported Platforms ({})\n",
            if workspace { "workspace" } else { "global" }
        );
        for p in platforms {
            let _ = writeln!(
                out,
                "- `{}` ({}) — detected: {} — `{}`",
                p.id,
                p.name,
                p.detected,
                CliView::format_path(&p.target_file)
            );
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_identity_entry(action: &str, value: &serde_json::Value) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# {}\n", action);
        if let Some(obj) = value.as_object() {
            for (k, v) in obj {
                if v.is_null() {
                    continue;
                }
                let disp = v
                    .as_str()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| v.to_string());
                let _ = writeln!(out, "- **{}:** `{}`", k, disp);
            }
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_identity_list(kind: &str, value: &serde_json::Value) -> Result<()> {
        let items = value.as_array().map(Vec::as_slice).unwrap_or(&[]);
        let mut out = String::new();
        let _ = writeln!(out, "# Registered {} ({})\n", kind, items.len());
        for item in items {
            let _ = writeln!(out, "- {}", item);
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_identity_removed(kind: &str, id: &str, removed: bool) -> Result<()> {
        println!(
            "# Remove {}\n\n- **ID:** `{}`\n- **Removed:** {}",
            kind, id, removed
        );
        Ok(())
    }

    pub fn render_skill_added(skill: &SkillRecord, extractor: &str, db_path: &Path) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Skill Indexed: {}\n", skill.name);
        let _ = writeln!(out, "- **Skills DB:** `{}`", CliView::format_path(db_path));
        let _ = writeln!(
            out,
            "- **Folder:** `{}`",
            CliView::format_path(Path::new(&skill.folder_path))
        );
        let _ = writeln!(out, "- **Files:** {}", skill.file_count);
        let _ = writeln!(out, "- **Extractor:** `{}`", extractor);
        if !skill.description.is_empty() {
            let _ = writeln!(out, "- **Description:** {}", skill.description);
        }
        if !skill.keywords.is_empty() {
            let _ = writeln!(out, "- **Keywords:** `{}`", skill.keywords.join("`, `"));
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_skill_sync(report: &SkillSyncReport) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Skills Sync\n");
        let _ = writeln!(out, "- **Extractor:** `{}`", report.keyword_extractor);
        let _ = writeln!(out, "- **Added:** {}", report.added.join(", "));
        let _ = writeln!(out, "- **Updated:** {}", report.updated.join(", "));
        let _ = writeln!(out, "- **Unchanged:** {}", report.unchanged.len());
        let _ = writeln!(out, "- **Removed:** {}", report.removed.join(", "));
        print!("{out}");
        Ok(())
    }

    pub fn render_skill_search(
        hits: &[SkillSearchHit],
        query: &str,
        include_body: bool,
    ) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Skill Search: \"{}\"\n", query);
        let _ = writeln!(out, "## Structure");
        let _ = writeln!(out, "- **Matches:** {}\n", hits.len());
        let _ = writeln!(out, "## Skills");
        if hits.is_empty() {
            let _ = writeln!(out, "No matching skills found.");
        } else {
            let _ = writeln!(out);
            for (idx, hit) in hits.iter().enumerate() {
                let _ = writeln!(out, "### {}. {}", idx + 1, hit.skill.name);
                let _ = writeln!(out, "- **Score:** `{:.3}`", hit.score);
                if !hit.skill.description.is_empty() {
                    let _ = writeln!(out, "- **Description:** {}", hit.skill.description);
                }
                if !hit.matched_keywords.is_empty() {
                    let _ = writeln!(
                        out,
                        "- **Matched Keywords:** `{}`",
                        hit.matched_keywords.join("`, `")
                    );
                }
                let _ = writeln!(out, "- **Source:** `{}`", hit.matched_source);
                let _ = writeln!(out, "- **Files:** `{}`", hit.matched_files.join("`, `"));
                let _ = writeln!(out, "- **Path:** `{}`", hit.skill.skill_md_path);
                if !hit.matched_excerpt.is_empty() {
                    let _ = writeln!(out, "\n{}", hit.matched_excerpt);
                }
                if include_body {
                    if let Some(ref body) = hit.skill_md {
                        let _ = writeln!(out, "\n```markdown\n{}\n```", body.trim());
                    }
                }
                let _ = writeln!(out);
            }
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_skill_list(skills: &[SkillRecord], meta: &SkillIndexMeta) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(out, "# Agent Skills Index\n");
        let _ = writeln!(out, "## Structure");
        let _ = writeln!(out, "- **Mode:** `{}`", meta.mode);
        let _ = writeln!(out, "- **Extractor:** `{}`", meta.keyword_extractor);
        let _ = writeln!(out, "- **Skills:** {}", meta.skills_count);
        let _ = writeln!(out, "- **Keywords:** {}\n", meta.keywords_count);
        let _ = writeln!(out, "## Skills");
        if skills.is_empty() {
            let _ = writeln!(out, "No skills indexed.");
        } else {
            for s in skills {
                let kw = if s.keywords.is_empty() {
                    String::new()
                } else {
                    format!(
                        " | keywords: `{}`",
                        s.keywords
                            .iter()
                            .take(10)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join("`, `")
                    )
                };
                let _ = writeln!(
                    out,
                    "- **{}** ({} files, `{}`): {}{}",
                    s.name, s.file_count, s.keyword_source, s.description, kw
                );
            }
        }
        print!("{out}");
        Ok(())
    }

    pub fn render_skill_get(
        skill: &SkillRecord,
        content: &str,
        extra_files: &[String],
        rel_file: Option<&str>,
    ) -> Result<()> {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "# Skill: {} ({})\n",
            skill.name,
            rel_file.unwrap_or("SKILL.md")
        );
        let _ = writeln!(out, "- **Path:** `{}`", skill.skill_md_path);
        if !extra_files.is_empty() {
            let _ = writeln!(out, "- **Extra Files:** `{}`", extra_files.join("`, `"));
        }
        let _ = writeln!(out, "\n{}", content.trim());
        print!("{out}");
        Ok(())
    }

    pub fn render_skill_removed(name: &str, removed: bool, purged_files: bool) -> Result<()> {
        println!(
            "# Skill Removed\n\n- **Name:** `{}`\n- **Removed:** {}\n- **Purged Files:** {}",
            name, removed, purged_files
        );
        Ok(())
    }

    pub fn render_skill_reindexed(count: usize, extractor: &str) -> Result<()> {
        println!(
            "# Skills Reindexed\n\n- **Reindexed:** {}\n- **Extractor:** `{}`",
            count, extractor
        );
        Ok(())
    }

    pub fn render_error(err: &CliErrorCard) {
        eprintln!("# Error: {}\n", err.title);
        eprintln!("- **Reason:** {}", err.reason);
        for (label, val) in err.details {
            eprintln!("- **{}:** {}", label, val);
        }
        if !err.suggestions.is_empty() {
            eprintln!("\n## How to Fix");
            for (action, cmd) in err.suggestions {
                eprintln!("- **{}** `{}`", action, cmd);
            }
        }
    }
}
