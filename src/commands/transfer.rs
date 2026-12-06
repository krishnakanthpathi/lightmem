use anyhow::Result;
use lightmem::{
    CliView, EntityFilter, ExportFilter, MdView, MemoryStatus, MemoryType, OutputFormat,
    ResolvedConnection,
};
use std::io::Write;
use std::path::{Path, PathBuf};

use super::config::migrate_embeddings;
use super::context::open_controller;
use crate::terminal;
use crate::{parse_tag_list, BundleCommand};

#[allow(clippy::too_many_arguments)]
pub fn handle_export(
    format: Option<String>,
    okf: bool,
    bundle: bool,
    output: Option<PathBuf>,
    category: Option<MemoryType>,
    tags: Vec<String>,
    status: Option<MemoryStatus>,
    entity: Option<EntityFilter>,
    session: Option<&str>,
    output_json: bool,
    fmt: OutputFormat,
    effective_db: Option<&Path>,
    global: bool,
    connection: Option<&ResolvedConnection>,
) -> Result<()> {
    let lm = open_controller(effective_db, global, connection)?;
    let export_fmt = format.unwrap_or_else(|| "json".to_string());
    let is_bundle = bundle
        || export_fmt == "bundle"
        || output
            .as_ref()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("zip") || e.eq_ignore_ascii_case("lmbundle"))
            .unwrap_or(false);

    let is_okf = okf || export_fmt == "okf";
    let filter = ExportFilter {
        category,
        status,
        tags: parse_tag_list(&tags),
        session_id: session.map(ToString::to_string),
        entity,
    };
    anyhow::ensure!(
        !(is_bundle && !filter.is_empty()),
        "Filters (--type, --tag, --status, --session, --entity) are only supported for --format json and --format okf, not full vault .zip bundles."
    );

    let eff_fmt = if output_json { OutputFormat::Json } else { fmt };
    if is_bundle {
        let exported_path = lm.export_bundle(output.as_deref())?;
        let manifest = lm.inspect_bundle(&exported_path)?;
        if eff_fmt.is_md() {
            MdView::render_bundle_export(&exported_path, &manifest)?;
        } else {
            CliView::render_bundle_export(&exported_path, &manifest, eff_fmt.is_json())?;
        }
    } else if is_okf {
        let exported_path = lm.export_okf_filtered(output.as_deref(), &filter)?;
        if eff_fmt.is_md() {
            MdView::render_export(&exported_path, false)?;
        } else {
            CliView::render_export(&exported_path, false, eff_fmt.is_json())?;
        }
    } else {
        let target = output.unwrap_or_else(|| PathBuf::from("lightmem-backup.json"));
        let exported_path = lm.export_json_filtered(&target, &filter)?;
        if eff_fmt.is_md() {
            MdView::render_export(&exported_path, true)?;
        } else {
            CliView::render_export(&exported_path, true, eff_fmt.is_json())?;
        }
    }
    Ok(())
}

pub fn handle_import(
    file: PathBuf,
    enrich: bool,
    replace: bool,
    merge: bool,
    fmt: OutputFormat,
    effective_db: Option<&Path>,
    global: bool,
    connection: Option<&ResolvedConnection>,
) -> Result<()> {
    anyhow::ensure!(
        !(replace && merge),
        "--replace and --merge cannot be used together."
    );
    anyhow::ensure!(
        !enrich,
        "Import enrichment is not supported yet. Remove --enrich; use observe --dry-run to review extracted candidates."
    );
    let lm = open_controller(effective_db, global, connection)?;
    let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("");
    if ext.eq_ignore_ascii_case("zip") || ext.eq_ignore_ascii_case("lmbundle") {
        let res = lm.import_bundle(&file, replace, merge)?;
        if fmt.is_md() {
            MdView::render_bundle_import(&res)?;
        } else {
            CliView::render_bundle_import(&res, fmt.is_json())?;
        }
    } else {
        anyhow::ensure!(
            !merge,
            "--merge is only supported for .zip / .lmbundle transfer bundles; JSON/OKF imports already merge into the active vault (use --replace to overwrite matching IDs)."
        );
        if !migrate_embeddings(&lm, false, fmt.is_machine(), false)? {
            return Ok(());
        }
        let count = lm.import_file_with_options(&file, enrich, replace)?;
        if fmt.is_md() {
            MdView::render_import(count, &file)?;
        } else {
            CliView::render_import(count, &file, fmt.is_json())?;
        }
    }
    Ok(())
}

pub fn handle_bundle(
    action: BundleCommand,
    fmt: OutputFormat,
    effective_db: Option<&Path>,
    global: bool,
    connection: Option<&ResolvedConnection>,
) -> Result<()> {
    match action {
        BundleCommand::Export {
            output,
            json: cmd_json,
        } => {
            let eff_fmt = if cmd_json { OutputFormat::Json } else { fmt };
            let is_machine = eff_fmt.is_machine();
            let lm = open_controller(effective_db, global, connection)?;
            let mut progress_bar = terminal::TerminalProgress::new("Packaging", 0);
            if !is_machine {
                eprintln!();
                eprintln!(
                    "  {} {}",
                    CliView::crimson_bold("❖"),
                    CliView::white_bold("L I G H T M E M  Bundle Export")
                );
                eprintln!(
                    "  {}",
                    CliView::crimson(
                        "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━"
                    )
                );
                if let Some(out_p) = output.as_deref() {
                    eprintln!(
                        "  {} {} {}",
                        CliView::slate("◫"),
                        CliView::pad_styled(
                            "Destination:",
                            CliView::white_bold("Destination:"),
                            16
                        ),
                        out_p.display()
                    );
                }
                eprintln!(
                    "  {} {} {}",
                    CliView::slate("◈"),
                    CliView::pad_styled("Vault:", CliView::white_bold("Vault:"), 16),
                    lm.db_path().display()
                );
                eprintln!();
            }

            let exported_path = lm.export_bundle_with_progress(output.as_deref(), |prog| {
                if is_machine {
                    return;
                }
                match prog {
                    lightmem::services::BundleProgress::StageStart {
                        stage,
                        total_stages,
                        title,
                    } => {
                        if stage == 1 || stage == 2 {
                            eprint!(
                                "  {} [{}/{}] {:<38}",
                                CliView::slate("▸"),
                                stage,
                                total_stages,
                                title
                            );
                            let _ = std::io::stderr().flush();
                        }
                    }
                    lightmem::services::BundleProgress::StageDone { stage, summary } => {
                        if stage == 1 || stage == 2 {
                            eprintln!(" {} {}", CliView::emerald_bold("✓"), summary);
                        } else if stage == 3 {
                            progress_bar.finish("Archive finalized");
                        }
                    }
                    lightmem::services::BundleProgress::FileProgress {
                        current,
                        total,
                        filename,
                        ..
                    } => {
                        progress_bar.set_total(total);
                        progress_bar.update(current, &filename);
                    }
                }
            })?;

            let manifest = lm.inspect_bundle(&exported_path)?;
            if !is_machine {
                eprintln!();
            }
            if eff_fmt.is_md() {
                MdView::render_bundle_export(&exported_path, &manifest)?;
            } else {
                CliView::render_bundle_export(&exported_path, &manifest, eff_fmt.is_json())?;
            }
        }
        BundleCommand::Import {
            file,
            replace,
            merge,
            json: cmd_json,
        } => {
            let eff_fmt = if cmd_json { OutputFormat::Json } else { fmt };
            let is_machine = eff_fmt.is_machine();
            let lm = open_controller(effective_db, global, connection)?;
            let mut progress_bar = terminal::TerminalProgress::new("Extracting", 0);
            if !is_machine {
                eprintln!();
                eprintln!(
                    "  {} {}",
                    CliView::crimson_bold("❖"),
                    CliView::white_bold("L I G H T M E M  Bundle Import")
                );
                eprintln!(
                    "  {}",
                    CliView::crimson(
                        "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━"
                    )
                );
                eprintln!(
                    "  {} {} {}",
                    CliView::slate("◫"),
                    CliView::pad_styled(
                        "Bundle Archive:",
                        CliView::white_bold("Bundle Archive:"),
                        16
                    ),
                    file.display()
                );
                eprintln!(
                    "  {} {} {}",
                    CliView::slate("◈"),
                    CliView::pad_styled("Mode:", CliView::white_bold("Mode:"), 16),
                    if replace {
                        "Overwrite / Replace active vault (--replace)"
                    } else if merge {
                        "Merge into active vault (--merge)"
                    } else {
                        "Import into empty vault"
                    }
                );
                eprintln!();
            }

            let res = lm.import_bundle_with_progress(&file, replace, merge, |prog| {
                if is_machine {
                    return;
                }
                match prog {
                    lightmem::services::BundleProgress::StageStart {
                        stage,
                        total_stages,
                        title,
                    } => {
                        if stage == 1 || stage == 3 {
                            eprint!(
                                "  {} [{}/{}] {:<42}",
                                CliView::slate("▸"),
                                stage,
                                total_stages,
                                title
                            );
                            let _ = std::io::stderr().flush();
                        }
                    }
                    lightmem::services::BundleProgress::StageDone { stage, summary } => {
                        if stage == 1 || stage == 3 {
                            eprintln!(" {} {}", CliView::emerald_bold("✓"), summary);
                        } else if stage == 2 {
                            progress_bar.finish("All attachments extracted");
                        }
                    }
                    lightmem::services::BundleProgress::FileProgress {
                        current,
                        total,
                        filename,
                        ..
                    } => {
                        progress_bar.set_total(total);
                        progress_bar.update(current, &filename);
                    }
                }
            })?;

            if !is_machine {
                eprintln!();
            }
            if eff_fmt.is_md() {
                MdView::render_bundle_import(&res)?;
            } else {
                CliView::render_bundle_import(&res, eff_fmt.is_json())?;
            }
        }
        BundleCommand::Info {
            file,
            json: cmd_json,
        } => {
            let eff_fmt = if cmd_json { OutputFormat::Json } else { fmt };
            let manifest = lightmem::services::bundle::BundleService::inspect_bundle(&file)?;
            if eff_fmt.is_md() {
                MdView::render_bundle_info(&manifest, &file)?;
            } else {
                CliView::render_bundle_info(&manifest, &file, eff_fmt.is_json())?;
            }
        }
    }
    Ok(())
}
