use crate::models::{
    LightMemConfig, SkillAddOptions, SkillIndexMeta, SkillRecord, SkillSearchHit, SkillSyncReport,
};
use crate::repositories::SkillRepository;
use crate::services::skills::{
    collect_skill_extra_files, extract_query_keywords, install_skill_folder,
    prepare_skill_from_dir, validate_skill_name, SkillProgress,
};
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct SkillController {
    repo: Arc<SkillRepository>,
    skills_dir: PathBuf,
    config: LightMemConfig,
}

impl SkillController {
    pub fn open_default() -> Result<Self> {
        let config = LightMemConfig::try_load()?;
        Self::open_at(
            &LightMemConfig::skills_db_path(),
            &LightMemConfig::skills_dir(),
            config,
        )
    }

    pub fn open_at(db_path: &Path, skills_dir: &Path, config: LightMemConfig) -> Result<Self> {
        let repo = SkillRepository::open(db_path)?;
        Ok(Self {
            repo: Arc::new(repo),
            skills_dir: skills_dir.to_path_buf(),
            config,
        })
    }

    pub fn db_path(&self) -> &Path {
        self.repo.path()
    }

    pub fn skills_dir(&self) -> &Path {
        &self.skills_dir
    }

    pub fn config(&self) -> &LightMemConfig {
        &self.config
    }

    pub fn keyword_extractor_label(&self) -> String {
        if self.config.has_active_llm() {
            self.config.reranker.clone()
        } else {
            "local".to_string()
        }
    }

    pub fn add_folder(&self, source_dir: &Path, opts: SkillAddOptions) -> Result<SkillRecord> {
        self.add_folder_with_progress(source_dir, opts, |_| {})
    }

    pub fn add_folder_with_progress(
        &self,
        source_dir: &Path,
        opts: SkillAddOptions,
        mut progress: impl FnMut(SkillProgress),
    ) -> Result<SkillRecord> {
        progress(SkillProgress::Scanning { total_skills: 1 });
        let (_name, installed_dir) = install_skill_folder(
            source_dir,
            &self.skills_dir,
            opts.name.as_deref(),
            opts.symlink,
        )?;
        let skill_display = installed_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("skill")
            .to_string();
        progress(SkillProgress::Extracting {
            skill_name: skill_display,
            skill_idx: 1,
            total_skills: 1,
        });
        let prep = prepare_skill_from_dir(&installed_dir, &self.config, &opts)?;
        progress(SkillProgress::Prepared {
            total_skills: 1,
            total_files: prep.record.file_count,
        });
        self.repo.upsert_skill(&prep.record, &prep.chunks)?;
        progress(SkillProgress::Done { total_skills: 1 });
        Ok(prep.record)
    }

    pub fn sync(&self, opts: SkillAddOptions) -> Result<SkillSyncReport> {
        self.sync_with_progress(opts, |_| {})
    }

    pub fn sync_with_progress(
        &self,
        opts: SkillAddOptions,
        mut progress: impl FnMut(SkillProgress),
    ) -> Result<SkillSyncReport> {
        std::fs::create_dir_all(&self.skills_dir).with_context(|| {
            format!(
                "Failed to create skills directory {}",
                self.skills_dir.display()
            )
        })?;

        let existing: HashMap<String, SkillRecord> = self
            .repo
            .list_skills()?
            .into_iter()
            .map(|s| (s.name.clone(), s))
            .collect();

        let mut on_disk_dirs: Vec<PathBuf> = std::fs::read_dir(&self.skills_dir)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.join("SKILL.md").is_file())
            .collect();
        on_disk_dirs.sort();
        progress(SkillProgress::Scanning {
            total_skills: on_disk_dirs.len(),
        });

        let mut pending_dirs = Vec::new();
        let mut added = Vec::new();
        let mut updated = Vec::new();
        let mut unchanged = Vec::new();
        let mut seen_names = HashSet::new();

        for dir in on_disk_dirs {
            let mut local_opts = opts.clone();
            local_opts.name = None;
            let raw_md = std::fs::read_to_string(dir.join("SKILL.md"))?;
            let parsed = crate::services::skills::parse_skill_markdown(&raw_md);
            let raw_name = parsed
                .name
                .clone()
                .or_else(|| dir.file_name().map(|s| s.to_string_lossy().to_string()))
                .context("Unable to determine skill name")?;
            let skill_name = validate_skill_name(&raw_name)?;
            seen_names.insert(skill_name.clone());

            let extra_files = if local_opts.skip_files {
                Vec::new()
            } else {
                collect_skill_extra_files(
                    &dir,
                    local_opts.max_file_bytes,
                    local_opts.max_extra_files,
                )?
            };
            let mut hash_buf = Vec::new();
            hash_buf.extend_from_slice(if local_opts.skip_files { b"1|" } else { b"0|" });
            hash_buf.extend_from_slice(raw_md.as_bytes());
            for (rel, content) in &extra_files {
                hash_buf.push(0);
                hash_buf.extend_from_slice(rel.as_bytes());
                hash_buf.push(0);
                hash_buf.extend_from_slice(content.as_bytes());
            }
            let content_hash = crate::models::compute_sha256_hex(&hash_buf);

            let needs_index = match existing.get(&skill_name) {
                None => {
                    added.push(skill_name.clone());
                    true
                }
                Some(prev) => {
                    if prev.keywords.is_empty()
                        || prev.content_hash != content_hash
                        || prev.folder_path != dir.display().to_string()
                    {
                        updated.push(skill_name.clone());
                        true
                    } else {
                        unchanged.push(skill_name.clone());
                        false
                    }
                }
            };
            if needs_index {
                pending_dirs.push((skill_name, dir, local_opts));
            }
        }

        let total_skills = pending_dirs.len();
        progress(SkillProgress::Prepared {
            total_skills,
            total_files: 0,
        });

        for (idx, (skill_name, dir, local_opts)) in pending_dirs.into_iter().enumerate() {
            progress(SkillProgress::Extracting {
                skill_name,
                skill_idx: idx + 1,
                total_skills,
            });
            let prep = prepare_skill_from_dir(&dir, &self.config, &local_opts)?;
            self.repo.upsert_skill(&prep.record, &prep.chunks)?;
        }

        let mut removed = Vec::new();
        for old_name in existing.keys() {
            if !seen_names.contains(old_name) {
                self.repo.remove_skill(old_name)?;
                removed.push(old_name.clone());
            }
        }

        progress(SkillProgress::Done { total_skills });

        Ok(SkillSyncReport {
            added,
            updated,
            unchanged,
            removed,
            keyword_extractor: self.keyword_extractor_label(),
        })
    }

    pub fn reindex(&self, skip_files: bool) -> Result<usize> {
        self.reindex_with_progress(skip_files, |_| {})
    }

    pub fn reindex_with_progress(
        &self,
        skip_files: bool,
        mut progress: impl FnMut(SkillProgress),
    ) -> Result<usize> {
        let skills = self.repo.list_skills()?;
        let valid_skills: Vec<_> = skills
            .into_iter()
            .filter(|s| PathBuf::from(&s.folder_path).join("SKILL.md").is_file())
            .collect();
        let total_skills = valid_skills.len();
        progress(SkillProgress::Scanning { total_skills });
        progress(SkillProgress::Prepared {
            total_skills,
            total_files: valid_skills.iter().map(|s| s.file_count).sum(),
        });

        for (idx, skill) in valid_skills.into_iter().enumerate() {
            progress(SkillProgress::Extracting {
                skill_name: skill.name.clone(),
                skill_idx: idx + 1,
                total_skills,
            });
            let folder = PathBuf::from(&skill.folder_path);
            let opts = SkillAddOptions {
                name: Some(skill.name),
                skip_files,
                ..SkillAddOptions::default()
            };
            let prep = prepare_skill_from_dir(&folder, &self.config, &opts)?;
            self.repo.upsert_skill(&prep.record, &prep.chunks)?;
        }

        progress(SkillProgress::Done { total_skills });
        Ok(total_skills)
    }

    pub fn search(
        &self,
        query: &str,
        limit: usize,
        min_score: Option<f32>,
        include_body: bool,
    ) -> Result<Vec<SkillSearchHit>> {
        let trimmed = query.trim();
        anyhow::ensure!(!trimmed.is_empty(), "Skill search query cannot be blank");
        let (query_keywords, _) = extract_query_keywords(trimmed, &self.config);
        self.repo
            .search_skills(&query_keywords, trimmed, limit, min_score, include_body)
    }

    pub fn get(
        &self,
        name: &str,
        rel_file: Option<&str>,
    ) -> Result<(SkillRecord, String, Vec<String>)> {
        let clean_name = validate_skill_name(name)?;
        let skill = self.repo.get_skill(&clean_name)?.with_context(|| {
            format!(
                "Skill '{}' is not indexed. Run 'lmem skill list' or 'lmem skill add <folder>'",
                clean_name
            )
        })?;
        let folder = PathBuf::from(&skill.folder_path);
        let extra = collect_skill_extra_files(&folder, 256 * 1024, 500).unwrap_or_default();
        let file_names: Vec<String> = extra.into_iter().map(|(p, _)| p).collect();

        let content = if let Some(rel) = rel_file {
            let norm = rel.trim().trim_start_matches("./").replace('\\', "/");
            anyhow::ensure!(
                !norm.is_empty() && !norm.starts_with('/') && !norm.contains(".."),
                "Invalid relative file path '{}'",
                rel
            );
            let target = folder.join(&norm);
            let canon_root = std::fs::canonicalize(&folder)
                .with_context(|| format!("Skill folder missing: {}", folder.display()))?;
            let canon_target = std::fs::canonicalize(&target)
                .with_context(|| format!("File '{}' not found in skill '{}'", norm, clean_name))?;
            anyhow::ensure!(
                canon_target.starts_with(&canon_root),
                "File path '{}' escapes skill directory",
                rel
            );
            std::fs::read_to_string(&canon_target)
                .with_context(|| format!("Failed to read {}", canon_target.display()))?
        } else {
            std::fs::read_to_string(&skill.skill_md_path)
                .with_context(|| format!("Failed to read {}", skill.skill_md_path))?
        };
        Ok((skill, content, file_names))
    }

    pub fn list(&self) -> Result<(Vec<SkillRecord>, SkillIndexMeta)> {
        let skills = self.repo.list_skills()?;
        let meta = self.repo.index_meta(&self.keyword_extractor_label())?;
        Ok((skills, meta))
    }

    pub fn remove(&self, name: &str, purge_files: bool) -> Result<bool> {
        let clean_name = validate_skill_name(name)?;
        let removed = self.repo.remove_skill(&clean_name)?;
        if purge_files {
            let folder = removed
                .as_ref()
                .map(|r| PathBuf::from(&r.folder_path))
                .unwrap_or_else(|| self.skills_dir.join(&clean_name));
            if let Ok(meta) = std::fs::symlink_metadata(&folder) {
                if meta.file_type().is_symlink() {
                    let _ = std::fs::remove_file(&folder);
                } else if meta.is_dir() {
                    let _ = std::fs::remove_dir_all(&folder);
                }
            }
        }
        Ok(removed.is_some())
    }
}
