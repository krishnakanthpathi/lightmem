use anyhow::Result;
use lightmem::{
    CliView, LightMemConfig, MdView, OutputFormat, SkillAddOptions, SkillController, SkillProgress,
};
use std::path::{Path, PathBuf};

use crate::{terminal, SkillCommand};

pub fn resolve_skills_paths(effective_db: Option<&Path>) -> (PathBuf, PathBuf) {
    if let Some(db) = effective_db {
        let parent = db
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let is_mem_db = db
            .file_name()
            .and_then(|f| f.to_str())
            .is_some_and(|n| n == "memories.db");
        let skills_db = if is_mem_db {
            parent.join("skills.db")
        } else {
            db.to_path_buf()
        };
        (skills_db, parent.join("skills"))
    } else {
        (
            LightMemConfig::skills_db_path(),
            LightMemConfig::skills_dir(),
        )
    }
}

fn print_progress_banner(title: &str, ctrl: &SkillController) {
    eprintln!();
    eprintln!(
        "  {} {}",
        CliView::crimson_bold("❖"),
        CliView::white_bold(title)
    );
    eprintln!(
        "  {}",
        CliView::crimson("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━")
    );
    eprintln!(
        "  {} {} {}",
        CliView::slate("◈"),
        CliView::pad_styled("Skills DB:", CliView::white_bold("Skills DB:"), 14),
        ctrl.db_path().display()
    );
    eprintln!(
        "  {} {} {}",
        CliView::slate("◫"),
        CliView::pad_styled("Folder:", CliView::white_bold("Folder:"), 14),
        ctrl.skills_dir().display()
    );
    eprintln!();
}

fn make_progress_handler<'a>(
    bar: &'a mut terminal::TerminalProgress,
    machine: bool,
) -> impl FnMut(SkillProgress) + 'a {
    move |evt| {
        if machine {
            return;
        }
        match evt {
            SkillProgress::Scanning { total_skills } => {
                eprintln!(
                    "  {} Scanning {} skill folder(s)...",
                    CliView::slate("▸"),
                    total_skills
                );
            }
            SkillProgress::Prepared { total_skills, .. } => {
                bar.set_total(total_skills);
                if total_skills > 0 {
                    bar.update(0, "extracting keywords...");
                }
            }
            SkillProgress::Extracting {
                skill_name,
                skill_idx,
                total_skills,
            } => {
                bar.update(
                    skill_idx,
                    &format!("[{}/{}] {}", skill_idx, total_skills, skill_name),
                );
            }
            SkillProgress::Done { total_skills } => {
                if total_skills > 0 {
                    bar.finish(&format!("Indexed {} skill(s)", total_skills));
                }
            }
        }
    }
}

pub fn handle_skill(
    action: SkillCommand,
    fmt: OutputFormat,
    effective_db: Option<&Path>,
) -> Result<()> {
    let config = LightMemConfig::try_load()?;
    let (skills_db, skills_dir) = resolve_skills_paths(effective_db);
    let ctrl = SkillController::open_at(&skills_db, &skills_dir, config)?;
    let machine = fmt.is_machine();

    match action {
        SkillCommand::Add {
            path,
            name,
            link,
            skip_files,
        } => {
            if !machine {
                print_progress_banner("L I G H T M E M  Skill Add", &ctrl);
            }
            let opts = SkillAddOptions {
                name,
                symlink: link,
                skip_files,
                ..SkillAddOptions::default()
            };
            let mut bar = terminal::TerminalProgress::new("Indexing", 0);
            let record = ctrl.add_folder_with_progress(
                &path,
                opts,
                make_progress_handler(&mut bar, machine),
            )?;
            let extractor = ctrl.keyword_extractor_label();
            if fmt.is_md() {
                MdView::render_skill_added(&record, &extractor, ctrl.db_path())?;
            } else {
                CliView::render_skill_added(&record, &extractor, ctrl.db_path(), fmt.is_json())?;
            }
        }
        SkillCommand::Sync { skip_files } => {
            if !machine {
                print_progress_banner("L I G H T M E M  Skills Sync", &ctrl);
            }
            let opts = SkillAddOptions {
                skip_files,
                ..SkillAddOptions::default()
            };
            let mut bar = terminal::TerminalProgress::new("Syncing", 0);
            let report = ctrl.sync_with_progress(opts, make_progress_handler(&mut bar, machine))?;
            if fmt.is_md() {
                MdView::render_skill_sync(&report)?;
            } else {
                CliView::render_skill_sync(&report, fmt.is_json())?;
            }
        }
        SkillCommand::Search {
            query,
            limit,
            min_similarity,
            full,
        } => {
            let hits = ctrl.search(&query, limit, min_similarity, full)?;
            if fmt.is_md() {
                MdView::render_skill_search(&hits, &query, full)?;
            } else {
                CliView::render_skill_search(&hits, &query, full, fmt.is_json())?;
            }
        }
        SkillCommand::Get { name, file } => {
            let (skill, content, extra_files) = ctrl.get(&name, file.as_deref())?;
            if fmt.is_md() {
                MdView::render_skill_get(&skill, &content, &extra_files, file.as_deref())?;
            } else {
                CliView::render_skill_get(
                    &skill,
                    &content,
                    &extra_files,
                    file.as_deref(),
                    fmt.is_json(),
                )?;
            }
        }
        SkillCommand::List => {
            let (skills, meta) = ctrl.list()?;
            if fmt.is_md() {
                MdView::render_skill_list(&skills, &meta)?;
            } else {
                CliView::render_skill_list(&skills, &meta, fmt.is_json())?;
            }
        }
        SkillCommand::Remove { name, purge_files } => {
            let removed = ctrl.remove(&name, purge_files)?;
            if fmt.is_md() {
                MdView::render_skill_removed(&name, removed, purge_files)?;
            } else {
                CliView::render_skill_removed(&name, removed, purge_files, fmt.is_json())?;
            }
        }
        SkillCommand::Reindex { skip_files } => {
            if !machine {
                print_progress_banner("L I G H T M E M  Skills Reindex", &ctrl);
            }
            let mut bar = terminal::TerminalProgress::new("Reindexing", 0);
            let count =
                ctrl.reindex_with_progress(skip_files, make_progress_handler(&mut bar, machine))?;
            let extractor = ctrl.keyword_extractor_label();
            if fmt.is_md() {
                MdView::render_skill_reindexed(count, &extractor)?;
            } else {
                CliView::render_skill_reindexed(count, &extractor, fmt.is_json())?;
            }
        }
    }
    Ok(())
}
