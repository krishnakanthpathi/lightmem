use anyhow::{Context, Result};
use colored::*;
use lightmem::{
    CliErrorCard, CliView, EntityFilter, MdView, OutputFormat, PaginatedMemories, RemoteClient,
};
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

use super::context::AlreadyHandledError;
use crate::{parse_tag_list, BundleCommand, Commands, SkillCommand};

fn encode_attachments(files: &[PathBuf]) -> Result<Option<Vec<lightmem::AttachmentPayload>>> {
    if files.is_empty() {
        return Ok(None);
    }
    let mut payloads = Vec::with_capacity(files.len());
    for fpath in files {
        let data = std::fs::read(fpath)
            .with_context(|| format!("Failed to read attachment file: {}", fpath.display()))?;
        let fname = fpath
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_string();
        let (mime, _) = lightmem::detect_mime_and_kind(&fname, &data);
        payloads.push(lightmem::AttachmentPayload {
            name: fname,
            mime: Some(mime),
            data_base64: lightmem::encode_base64(&data),
        });
    }
    Ok(Some(payloads))
}

fn format_entity_filter(entity: Option<&EntityFilter>) -> Option<String> {
    entity.map(|e| match &e.val {
        Some(v) => format!("{}={}", e.name, v),
        None => e.name.clone(),
    })
}

pub fn handle_remote_command(
    client: &RemoteClient,
    command: &Commands,
    session: Option<&str>,
    fmt: OutputFormat,
) -> Result<bool> {
    let clean_session = session
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    match command {
        Commands::Remember {
            content,
            files,
            extract,
            reranker,
            category,
            title,
            tags,
            confidence,
            ttl,
            supersede,
            provenance,
            no_entities,
        } => {
            anyhow::ensure!(
                !extract && reranker.is_none(),
                "Remote remember does not support --extract or --reranker. Configure extraction on the server or omit these options."
            );
            let resolved_content = if content.as_deref() == Some("-")
                || (content.is_none() && files.is_empty() && !io::stdin().is_terminal())
            {
                let mut buf = String::new();
                io::stdin().read_to_string(&mut buf)?;
                let trimmed = buf.trim().to_string();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                }
            } else {
                content.clone()
            };
            let attachment_payloads = encode_attachments(files)?;
            let req = lightmem::RememberRequest {
                content: resolved_content,
                category: *category,
                tags: tags
                    .as_ref()
                    .map(|t| parse_tag_list(std::slice::from_ref(t))),
                source: provenance.clone(),
                title: title.clone(),
                ttl: ttl.map(|d| format!("{}ms", d.num_milliseconds())),
                confidence: Some(*confidence),
                supersede: *supersede,
                no_entities: Some(*no_entities),
                attachments: attachment_payloads,
            };
            let response = client.remember_detailed(&req)?;
            if fmt.is_json() {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else if fmt.is_md() {
                let warn = if response.warnings.is_empty() {
                    None
                } else {
                    Some(response.warnings.join("; "))
                };
                MdView::render_remembered(
                    &response.memory,
                    &[],
                    false,
                    Path::new(&client.base_url),
                    warn.as_deref(),
                )?;
            } else {
                CliView::render_remembered(&response.memory, Path::new(&client.base_url), false)?;
                for warning in response.warnings {
                    eprintln!("Warning: {}", warning);
                }
            }
            Ok(true)
        }

        Commands::Recall {
            query,
            image,
            category,
            tag,
            entity,
            media,
            as_of,
            date,
            limit,
            min_similarity,
            precision,
            multi_hop,
            save_to,
            path,
            open,
        } => {
            anyhow::ensure!(
                image.is_none() && save_to.is_none() && !path && !open,
                "Remote recall does not support --image, --save-to, --path, or --open. Use local mode to download attachments."
            );
            let tags = parse_tag_list(tag);
            let entity_str = format_entity_filter(entity.as_ref());
            if *precision {
                anyhow::ensure!(
                    media.is_none() && !multi_hop && min_similarity.is_none(),
                    "Precision recall returns an answer; media, multi-hop, and similarity filters are not supported. Use recall without --precision for filtered results."
                );
                let answer = match client.answer(&lightmem::AnswerRequest {
                    question: query.clone(),
                    category: *category,
                    tags,
                    session: clean_session,
                    entity: entity_str,
                    as_of: *as_of,
                    date: *date,
                    limit: *limit,
                    ..Default::default()
                }) {
                    Ok(ans) => ans,
                    Err(err) => {
                        let msg = err.to_string();
                        CliView::render_llm_or_error_fmt(&err, fmt);
                        return Err(AlreadyHandledError::new(msg).into());
                    }
                };
                if fmt.is_md() {
                    MdView::render_answer(&answer)?;
                } else {
                    CliView::render_answer(&answer, fmt.is_json())?;
                }
                return Ok(true);
            }
            let req = lightmem::RecallRequest {
                query: query.clone(),
                category: *category,
                tags,
                session: clean_session,
                entity: entity_str,
                media: media.clone(),
                as_of: *as_of,
                date: *date,
                limit: *limit,
                min_similarity: *min_similarity,
                precision: *precision,
                multi_hop: *multi_hop,
            };
            let results = client.recall(&req)?;
            if fmt.is_json() {
                println!("{}", serde_json::to_string_pretty(&results)?);
            } else if fmt.is_md() {
                MdView::render_recall(query, &results, Path::new(&client.base_url), None)?;
            } else {
                CliView::render_recall(query, &results, Path::new(&client.base_url), false)?;
            }
            Ok(true)
        }

        Commands::Answer {
            question,
            precision,
            reranker,
            category,
            tag,
            entity,
            as_of,
            date,
            limit,
        } => {
            let req = lightmem::AnswerRequest {
                question: question.clone(),
                precision: *precision,
                reranker: reranker.clone(),
                category: *category,
                tags: parse_tag_list(tag),
                session: clean_session,
                entity: format_entity_filter(entity.as_ref()),
                as_of: *as_of,
                date: *date,
                limit: *limit,
            };
            let result = match client.answer(&req) {
                Ok(ans) => ans,
                Err(err) => {
                    let msg = err.to_string();
                    CliView::render_llm_or_error_fmt(&err, fmt);
                    return Err(AlreadyHandledError::new(msg).into());
                }
            };
            if fmt.is_md() {
                MdView::render_answer(&result)?;
            } else {
                CliView::render_answer(&result, fmt.is_json())?;
            }
            Ok(true)
        }

        Commands::List {
            category,
            tag,
            entity,
            media,
            status,
            sort,
            as_of,
            date,
            limit,
            offset,
            page,
            save_to,
            path,
            open,
        } => {
            anyhow::ensure!(
                save_to.is_none() && !path && !open,
                "Remote list does not support --save-to, --path, or --open. Use local mode to download attachments."
            );
            let tags = parse_tag_list(tag);
            let entity_str = format_entity_filter(entity.as_ref());
            let paginated = client.list_filtered(
                *limit,
                *offset,
                *page,
                *category,
                status.into_memory_status(),
                matches!(status, crate::ListStatusFilter::All),
                media.clone(),
                *date,
                *as_of,
                &tags,
                clean_session.as_deref(),
                entity_str.as_deref(),
                *sort,
            )?;
            if fmt.is_md() {
                MdView::render_paginated_list(&paginated, Path::new(&client.base_url), None)?;
            } else {
                CliView::render_paginated_list(
                    &paginated,
                    Path::new(&client.base_url),
                    fmt.is_json(),
                )?;
            }
            Ok(true)
        }

        Commands::Inspect {
            terms,
            save_to,
            path,
            open,
        } => {
            anyhow::ensure!(
                save_to.is_none() && !path && !open,
                "Remote inspect does not support --save-to, --path, or --open. Use local mode to download attachments."
            );
            let mut inspected = Vec::new();
            for term in terms {
                if let Some(record) = client.get(term)? {
                    let links = client.links(&record.id)?;
                    if fmt.is_machine() {
                        inspected.push((record, links));
                    } else {
                        CliView::render_inspect(
                            &record,
                            &links,
                            Path::new(&client.base_url),
                            false,
                        )?;
                        inspected.push((record, links));
                    }
                }
            }
            if inspected.is_empty() {
                if fmt.is_json() {
                    if terms.len() > 1 {
                        println!("[]");
                    } else {
                        println!("null");
                    }
                } else if fmt.is_md() {
                    eprintln!(
                        "# Memory Not Found\n\nNo matching memories for: `{}`",
                        terms.join("`, `")
                    );
                } else {
                    eprintln!("Memory not found: {}", terms.join(", "));
                }
                return Err(AlreadyHandledError::new(format!(
                    "Memory not found: {}",
                    terms.join(", ")
                ))
                .into());
            }
            if fmt.is_json() {
                let json_items: Vec<serde_json::Value> = inspected
                    .into_iter()
                    .map(|(memory, links)| serde_json::json!({"memory": memory, "links": links}))
                    .collect();
                let value = if terms.len() > 1 {
                    serde_json::json!(json_items)
                } else {
                    json_items
                        .into_iter()
                        .next()
                        .unwrap_or(serde_json::Value::Null)
                };
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else if fmt.is_md() {
                let refs: Vec<(&lightmem::MemoryRecord, &[lightmem::MemoryLink], &[PathBuf])> =
                    inspected
                        .iter()
                        .map(|(rec, links)| (rec, links.as_slice(), [].as_slice()))
                        .collect();
                MdView::render_inspect_list(&refs, Path::new(&client.base_url))?;
            }
            Ok(true)
        }

        Commands::Update {
            id,
            content,
            title,
            category,
            tags,
            add_tags,
            remove_tags,
            confidence,
            ttl,
            clear_ttl,
            provenance,
            files,
            refresh_entities,
        } => {
            let attachments = encode_attachments(files)?;
            let req = lightmem::UpdateRequest {
                id: id.clone(),
                content: content.clone(),
                title: title.clone(),
                category: *category,
                tags: tags
                    .as_ref()
                    .map(|t| parse_tag_list(std::slice::from_ref(t))),
                add_tags: parse_tag_list(add_tags),
                remove_tags: parse_tag_list(remove_tags),
                confidence: *confidence,
                provenance: provenance.clone(),
                ttl: ttl.map(|d| format!("{}ms", d.num_milliseconds())),
                clear_ttl: *clear_ttl,
                attachments,
                refresh_entities: *refresh_entities,
            };
            let updated = client.update(&req)?;
            let links = client.links(&updated.id)?;
            if !fmt.is_machine() {
                println!(
                    "\n  {} {}",
                    CliView::emerald_bold("✓"),
                    CliView::emerald_bold("Memory updated in-place")
                );
            }
            if fmt.is_md() {
                MdView::render_inspect_list(
                    &[(&updated, &links, &[])],
                    Path::new(&client.base_url),
                )?;
            } else {
                CliView::render_inspect(
                    &updated,
                    &links,
                    Path::new(&client.base_url),
                    fmt.is_json(),
                )?;
            }
            Ok(true)
        }

        Commands::Deduplicate => {
            let merged = client.deduplicate()?;
            if fmt.is_md() {
                MdView::render_dedup(merged)?;
            } else {
                CliView::render_dedup(merged, fmt.is_json())?;
            }
            Ok(true)
        }

        Commands::Delete {
            ids,
            all,
            tag,
            category,
            hard,
            no_backup: _,
            yes,
        } => {
            let filter_tags = parse_tag_list(tag);
            if *all {
                if !*yes {
                    if !fmt.is_machine()
                        && std::io::stdin().is_terminal()
                        && std::io::stderr().is_terminal()
                    {
                        let action = if *hard {
                            "permanently delete"
                        } else {
                            "soft-delete"
                        };
                        eprint!(
                            "Are you sure you want to {} all memories on remote server '{}'? [y/N]: ",
                            action, client.base_url
                        );
                        std::io::stderr().flush()?;
                        let mut input = String::new();
                        std::io::stdin().read_line(&mut input)?;
                        if !matches!(input.trim().to_lowercase().as_str(), "y" | "yes") {
                            eprintln!("Operation cancelled.");
                            return Ok(true);
                        }
                    } else {
                        anyhow::bail!("Refusing to delete all remote memories without confirmation. Pass --yes (or -y) to proceed non-interactively.");
                    }
                }
                let deleted = client.forget_all(*hard)?;
                if fmt.is_md() {
                    MdView::render_clear(deleted, *hard, Path::new(&client.base_url), None)?;
                } else {
                    CliView::render_clear(
                        deleted,
                        *hard,
                        Path::new(&client.base_url),
                        fmt.is_json(),
                    )?;
                }
            } else if category.is_some() || !filter_tags.is_empty() {
                anyhow::ensure!(
                    ids.is_empty(),
                    "Do not combine positional IDs with --tag or --type filters"
                );
                if !*yes {
                    if !fmt.is_machine()
                        && std::io::stdin().is_terminal()
                        && std::io::stderr().is_terminal()
                    {
                        let action = if *hard {
                            "permanently delete"
                        } else {
                            "soft-delete"
                        };
                        eprint!(
                            "Are you sure you want to {} all matching memories on remote server '{}'? [y/N]: ",
                            action, client.base_url
                        );
                        std::io::stderr().flush()?;
                        let mut input = String::new();
                        std::io::stdin().read_line(&mut input)?;
                        if !matches!(input.trim().to_lowercase().as_str(), "y" | "yes") {
                            eprintln!("Operation cancelled.");
                            return Ok(true);
                        }
                    } else {
                        anyhow::bail!("Refusing to delete matching remote memories without confirmation. Pass --yes (or -y) to proceed non-interactively.");
                    }
                }
                let status = if *hard {
                    None
                } else {
                    Some(lightmem::MemoryStatus::Active)
                };
                let mut target_ids = Vec::new();
                let mut offset = 0usize;
                let page_size = 500usize;
                loop {
                    let page = client.list_filtered(
                        page_size,
                        offset,
                        None,
                        *category,
                        status,
                        *hard,
                        None,
                        None,
                        None,
                        &filter_tags,
                        clean_session.as_deref(),
                        None,
                        lightmem::ListSort::Newest,
                    )?;
                    let batch_len = page.items.len();
                    target_ids.extend(page.items.into_iter().map(|m| m.id));
                    if batch_len < page_size || target_ids.len() >= page.total {
                        break;
                    }
                    offset += batch_len;
                }
                let mut results = Vec::new();
                for target_id in &target_ids {
                    if client.forget(Some(target_id), false, *hard)? {
                        results.push(target_id.clone());
                    }
                }
                if fmt.is_json() {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "deleted": results.len(),
                            "hard_deleted": *hard,
                            "ids": results,
                        }))?
                    );
                } else if fmt.is_md() {
                    MdView::render_delete_batch(&results, *hard)?;
                } else if results.is_empty() {
                    println!("No matching memories found on remote server.");
                } else {
                    for target_id in &results {
                        CliView::render_forget(target_id, true, *hard, false)?;
                    }
                }
            } else if ids.len() == 1 {
                let target_id = &ids[0];
                let ok = client.forget(Some(target_id), false, *hard)?;
                if fmt.is_md() {
                    MdView::render_forget(target_id, ok, *hard)?;
                } else {
                    CliView::render_forget(target_id, ok, *hard, fmt.is_json())?;
                }
                if !ok {
                    return Err(AlreadyHandledError::new(format!(
                        "Memory '{}' not found",
                        target_id
                    ))
                    .into());
                }
            } else if ids.len() > 1 {
                let mut results = Vec::with_capacity(ids.len());
                let mut deleted_ids = Vec::new();
                let mut all_ok = true;
                for target_id in ids {
                    let ok = client.forget(Some(target_id), false, *hard)?;
                    if !ok {
                        all_ok = false;
                    } else {
                        deleted_ids.push(target_id.clone());
                    }
                    if fmt.is_json() {
                        results.push(serde_json::json!({
                            "id": target_id,
                            "success": ok,
                            "hard_deleted": *hard,
                        }));
                    } else if !fmt.is_md() {
                        CliView::render_forget(target_id, ok, *hard, false)?;
                    }
                }
                if fmt.is_json() {
                    println!("{}", serde_json::to_string_pretty(&results)?);
                } else if fmt.is_md() {
                    MdView::render_delete_batch(&deleted_ids, *hard)?;
                }
                if !all_ok {
                    return Err(
                        AlreadyHandledError::new("One or more memories were not found").into(),
                    );
                }
            } else {
                anyhow::bail!(
                    "Provide memory ID(s), --tag, --type, or pass '--all' to delete memories."
                );
            }
            Ok(true)
        }

        Commands::Clear {
            hard,
            soft,
            no_backup: _,
            yes,
        } => {
            let effective_hard = *hard && !*soft;
            if !*yes {
                if !fmt.is_machine()
                    && std::io::stdin().is_terminal()
                    && std::io::stderr().is_terminal()
                {
                    let action = if effective_hard {
                        "permanently clear"
                    } else {
                        "soft-delete"
                    };
                    eprint!(
                        "Are you sure you want to {} all memories on remote server '{}'? [y/N]: ",
                        action, client.base_url
                    );
                    std::io::stderr().flush()?;
                    let mut input = String::new();
                    std::io::stdin().read_line(&mut input)?;
                    if !matches!(input.trim().to_lowercase().as_str(), "y" | "yes") {
                        eprintln!("Operation cancelled.");
                        return Ok(true);
                    }
                } else {
                    anyhow::bail!("Refusing to clear remote vault without confirmation. Pass --yes (or -y) to proceed non-interactively.");
                }
            }
            let removed = client.clear(!effective_hard)?;
            if fmt.is_md() {
                MdView::render_clear(removed, effective_hard, Path::new(&client.base_url), None)?;
            } else {
                CliView::render_clear(
                    removed,
                    effective_hard,
                    Path::new(&client.base_url),
                    fmt.is_json(),
                )?;
            }
            Ok(true)
        }

        Commands::Stats => {
            let stats = client.stats()?;
            if fmt.is_md() {
                MdView::render_stats(&stats, Path::new(&client.base_url))?;
            } else {
                CliView::render_stats(&stats, Path::new(&client.base_url), fmt.is_json())?;
            }
            Ok(true)
        }

        Commands::Link {
            source,
            target,
            relation,
            weight,
        } => {
            let link = client.link(source, target, Some(relation), Some(*weight))?;
            if fmt.is_md() {
                MdView::render_link(
                    &link.source_id,
                    &link.target_id,
                    &link.relation,
                    link.weight,
                )?;
            } else {
                CliView::render_link(
                    &link.source_id,
                    &link.target_id,
                    &link.relation,
                    link.weight,
                    fmt.is_json(),
                )?;
            }
            Ok(true)
        }

        Commands::Unlink {
            source,
            target,
            relation,
        } => {
            let unlinked = client.unlink(source, target, relation.as_deref())?;
            if fmt.is_md() {
                MdView::render_unlink(source, target, relation.as_deref(), unlinked)?;
            } else {
                CliView::render_unlink(
                    source,
                    target,
                    relation.as_deref(),
                    unlinked,
                    fmt.is_json(),
                )?;
            }
            Ok(true)
        }

        Commands::Links { id } => {
            let links = client.links(id)?;
            if fmt.is_md() {
                MdView::render_links_list(id, &links)?;
            } else {
                CliView::render_links_list(id, &links, fmt.is_json())?;
            }
            Ok(true)
        }

        Commands::Tags { query } => {
            let tags = client.tags(Some(query.as_str()))?;
            if fmt.is_md() {
                MdView::render_tags(&tags)?;
            } else {
                CliView::render_tags(&tags, fmt.is_json())?;
            }
            Ok(true)
        }

        Commands::Entities {
            name,
            val,
            memories,
        } => {
            let (parsed_name, parsed_val) = match (name.clone(), val.clone()) {
                (Some(raw), explicit_val) => {
                    if let Some(v) = explicit_val {
                        (Some(raw), Some(v))
                    } else if let Some((k, v)) = raw.split_once('=') {
                        (Some(k.trim().to_string()), Some(v.trim().to_string()))
                    } else {
                        (Some(raw), None)
                    }
                }
                (None, Some(v)) => {
                    anyhow::bail!("--val '{}' requires an entity name argument", v);
                }
                (None, None) => (None, None),
            };
            if parsed_val.is_some() || *memories {
                let target_name = parsed_name
                    .as_deref()
                    .context("Provide an entity name when using --memories or --val")?;
                let records = client.find_by_entity(target_name, parsed_val.as_deref())?;
                let total = records.len();
                let paginated = PaginatedMemories {
                    items: records,
                    total,
                    limit: total.max(1),
                    offset: 0,
                    page: 1,
                    total_pages: 1,
                    has_more: false,
                };
                if fmt.is_md() {
                    MdView::render_paginated_list(&paginated, Path::new(&client.base_url), None)?;
                } else {
                    CliView::render_paginated_list(
                        &paginated,
                        Path::new(&client.base_url),
                        fmt.is_json(),
                    )?;
                }
            } else {
                let list = client.entities(parsed_name.as_deref())?;
                if fmt.is_md() {
                    MdView::render_entities(&list)?;
                } else {
                    CliView::render_entities(&list, fmt.is_json())?;
                }
            }
            Ok(true)
        }

        Commands::Related { id, hops } => {
            let results = client.related(id, *hops)?;
            if fmt.is_md() {
                MdView::render_related(id, &results)?;
            } else {
                CliView::render_related(id, &results, fmt.is_json())?;
            }
            Ok(true)
        }

        Commands::Graph { focus, hops } => {
            let snapshot = client.graph(focus.as_deref(), Some(*hops))?;
            if fmt.is_md() {
                MdView::render_graph(&snapshot)?;
            } else {
                CliView::render_graph(&snapshot, fmt.is_json())?;
            }
            Ok(true)
        }

        Commands::Autolink { min_similarity } => {
            let (new_links, nodes, edges) = client.autolink(Some(*min_similarity))?;
            if fmt.is_md() {
                MdView::render_autolink(new_links, nodes, edges)?;
            } else {
                CliView::render_autolink(new_links, nodes, edges, fmt.is_json())?;
            }
            Ok(true)
        }

        Commands::Conflicts {
            yes,
            reranker,
            min_similarity,
        } => {
            let conflicts = client.conflicts(*yes, *min_similarity, reranker.as_deref())?;
            if fmt.is_md() {
                MdView::render_conflicts(&conflicts, *yes, Path::new(&client.base_url))?;
            } else {
                CliView::render_conflicts(
                    &conflicts,
                    *yes,
                    Path::new(&client.base_url),
                    fmt.is_json(),
                )?;
            }
            Ok(true)
        }

        Commands::Observe {
            input,
            file,
            yes,
            dry_run,
            category,
            tags,
            confidence,
            reranker,
        } => {
            let raw_text = if let Some(ref path) = file {
                std::fs::read_to_string(path).with_context(|| {
                    format!("Failed to read conversation file: {}", path.display())
                })?
            } else if let Some(ref arg) = input {
                if arg == "-" {
                    let mut buf = String::new();
                    io::stdin().read_to_string(&mut buf)?;
                    buf
                } else if Path::new(arg).is_file() {
                    std::fs::read_to_string(arg)
                        .with_context(|| format!("Failed to read file: {}", arg))?
                } else {
                    arg.clone()
                }
            } else if !io::stdin().is_terminal() {
                let mut buf = String::new();
                io::stdin().read_to_string(&mut buf)?;
                buf
            } else {
                anyhow::bail!(
                    "Provide conversation text, a file path, or pipe via stdin: `lmem observe \"User: ...\"`"
                );
            };
            let should_save = *yes && !*dry_run;
            let req = lightmem::ObserveRequest {
                text: raw_text,
                category: *category,
                tags: tags
                    .as_ref()
                    .map(|t| parse_tag_list(std::slice::from_ref(t))),
                confidence: Some(*confidence),
                reranker: reranker.clone(),
                dry_run: !should_save,
            };
            let (candidates, saved) = client.observe(&req)?;
            if should_save {
                if fmt.is_json() {
                    println!("{}", serde_json::to_string_pretty(&saved)?);
                } else if fmt.is_md() {
                    MdView::render_saved_observed(&saved, Path::new(&client.base_url))?;
                } else {
                    CliView::render_observed_candidates(&candidates, false, false)?;
                    CliView::render_observed_summary(saved.len(), 0, false, false)?;
                }
            } else if fmt.is_md() {
                MdView::render_observed_candidates(&candidates, true)?;
            } else {
                CliView::render_observed_candidates(&candidates, true, fmt.is_json())?;
            }
            Ok(true)
        }

        Commands::Context => {
            let stats_res = client.stats();
            let health_res = client.health();
            let is_online = health_res.is_ok();
            let info = serde_json::json!({
                "mode": "remote",
                "remote_url": client.base_url,
                "status": if is_online { "online" } else { "unreachable" },
                "api_key_configured": client.api_key.is_some(),
                "total_memories": stats_res.as_ref().map(|s| s.total_memories).unwrap_or(0),
                "active_memories": stats_res.as_ref().map(|s| s.active_memories).unwrap_or(0),
            });
            if fmt.is_json() {
                println!("{}", serde_json::to_string_pretty(&info)?);
            } else if fmt.is_md() {
                MdView::render_context(&info)?;
            } else {
                println!();
                println!(
                    "  {} {}",
                    "❖".red().bold(),
                    "LightMem Remote Context".white().bold()
                );
                println!(
                    "  {}",
                    "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━".red()
                );
                println!(
                    "  {} {:<20} {}",
                    "├─".dimmed(),
                    "Remote Endpoint",
                    client.base_url.blue()
                );
                println!(
                    "  {} {:<20} {}",
                    "├─".dimmed(),
                    "Server Status",
                    if is_online {
                        "● Online".green().bold()
                    } else {
                        "○ Unreachable".red().bold()
                    }
                );
                println!(
                    "  {} {:<20} {}",
                    "├─".dimmed(),
                    "Authentication",
                    if client.api_key.is_some() {
                        "Bearer Token (Configured)".yellow()
                    } else {
                        "None".dimmed()
                    }
                );
                if let Ok(st) = stats_res {
                    println!(
                        "  {} {:<20} {} active ({} total)",
                        "└─".dimmed(),
                        "Remote Vault",
                        st.active_memories.to_string().bold(),
                        st.total_memories
                    );
                } else {
                    println!(
                        "  {} {:<20} {}",
                        "└─".dimmed(),
                        "Remote Vault",
                        "Could not fetch remote stats".red()
                    );
                }
                println!();
            }
            Ok(true)
        }

        Commands::Skill { action } => {
            match action {
                SkillCommand::Search {
                    query,
                    limit,
                    min_similarity,
                    full,
                } => {
                    let hits = client.skills_search(&lightmem::SkillSearchRequest {
                        query: query.clone(),
                        limit: *limit,
                        min_similarity: *min_similarity,
                        include_body: *full,
                    })?;
                    if fmt.is_md() {
                        MdView::render_skill_search(&hits, query, *full)?;
                    } else {
                        CliView::render_skill_search(&hits, query, *full, fmt.is_json())?;
                    }
                }
                SkillCommand::List => {
                    let list = client.skills_list()?;
                    if fmt.is_md() {
                        MdView::render_skill_list(&list.skills, &list.meta)?;
                    } else {
                        CliView::render_skill_list(&list.skills, &list.meta, fmt.is_json())?;
                    }
                }
                SkillCommand::Get { name, file } => {
                    let res = client.skills_get(name, file.as_deref())?;
                    if fmt.is_md() {
                        MdView::render_skill_get(
                            &res.skill,
                            &res.content,
                            &res.extra_files,
                            file.as_deref(),
                        )?;
                    } else {
                        CliView::render_skill_get(
                            &res.skill,
                            &res.content,
                            &res.extra_files,
                            file.as_deref(),
                            fmt.is_json(),
                        )?;
                    }
                }
                SkillCommand::Add {
                    path,
                    name,
                    link,
                    skip_files,
                } => {
                    let (rec, extractor, db) = client.skills_add(&lightmem::SkillAddRequest {
                        path: path.display().to_string(),
                        name: name.clone(),
                        symlink: *link,
                        skip_files: *skip_files,
                    })?;
                    if fmt.is_md() {
                        MdView::render_skill_added(&rec, &extractor, Path::new(&db))?;
                    } else {
                        CliView::render_skill_added(
                            &rec,
                            &extractor,
                            Path::new(&db),
                            fmt.is_json(),
                        )?;
                    }
                }
                SkillCommand::Sync { skip_files } => {
                    let report = client.skills_sync(*skip_files)?;
                    if fmt.is_md() {
                        MdView::render_skill_sync(&report)?;
                    } else {
                        CliView::render_skill_sync(&report, fmt.is_json())?;
                    }
                }
                SkillCommand::Remove { name, purge_files } => {
                    let removed = client.skills_remove(name, *purge_files)?;
                    if fmt.is_md() {
                        MdView::render_skill_removed(name, removed, *purge_files)?;
                    } else {
                        CliView::render_skill_removed(name, removed, *purge_files, fmt.is_json())?;
                    }
                }
                SkillCommand::Reindex { skip_files } => {
                    let (count, extractor) = client.skills_reindex(*skip_files)?;
                    if fmt.is_md() {
                        MdView::render_skill_reindexed(count, &extractor)?;
                    } else {
                        CliView::render_skill_reindexed(count, &extractor, fmt.is_json())?;
                    }
                }
            }
            Ok(true)
        }

        Commands::Config { .. }
        | Commands::Model { .. }
        | Commands::Setup { .. }
        | Commands::Bundle {
            action: BundleCommand::Info { .. },
            ..
        }
        | Commands::Serve { .. }
        | Commands::Version
        | Commands::Completions { .. }
        | Commands::Connect { mcp: false, .. }
        | Commands::Uninstall { .. }
        | Commands::History { .. }
        | Commands::Local
        | Commands::Remote { .. } => Ok(false),
        cmd => {
            let cmd_name = match cmd {
                Commands::Bundle {
                    action: BundleCommand::Export { .. },
                    ..
                } => "bundle export",
                Commands::Bundle {
                    action: BundleCommand::Import { .. },
                    ..
                } => "bundle import",
                Commands::Restore { .. } => "restore",
                Commands::Backup { .. } => "backup",
                Commands::Import { .. } => "import",
                Commands::Export { .. } => "export",
                Commands::Reindex { .. } => "reindex",
                Commands::Connect { mcp: true, .. } => "connect --mcp",
                #[cfg(feature = "mcp")]
                Commands::Mcp => "mcp",
                _ => "this command",
            };
            let reason_msg = format!(
                "This command ('{cmd_name}') is not supported in remote mode. No local vault was opened."
            );
            if fmt.is_json() {
                eprintln!(
                    "{}",
                    serde_json::json!({
                        "status": "error",
                        "error": "unsupported_remote_command",
                        "command": cmd_name,
                        "remote_url": client.base_url,
                        "message": reason_msg,
                        "hint": "Use --db PATH to explicitly select a local vault, or switch to local mode with 'lmem local'."
                    })
                );
            } else if fmt.is_md() {
                MdView::render_error(&CliErrorCard {
                    title: "Command Not Supported in Remote Mode",
                    reason: &reason_msg,
                    details: &[
                        ("Command", cmd_name),
                        ("Active Mode", &format!("Remote ({})", client.base_url)),
                    ],
                    suggestions: &[
                        ("Switch to local:", "lmem local"),
                        (
                            "Explicit local vault:",
                            &format!("lmem --db ~/.lightmem/memories.db {cmd_name}"),
                        ),
                    ],
                });
            } else {
                CliView::render_error(
                    &CliErrorCard {
                        title: "Command Not Supported in Remote Mode",
                        reason: &reason_msg,
                        details: &[
                            ("Command", cmd_name),
                            ("Active Mode", &format!("Remote ({})", client.base_url)),
                        ],
                        suggestions: &[
                            ("Switch to local:", "lmem local"),
                            (
                                "Explicit local vault:",
                                &format!("lmem --db ~/.lightmem/memories.db {cmd_name}"),
                            ),
                        ],
                    },
                    false,
                );
            }
            Err(AlreadyHandledError::new(reason_msg).into())
        }
    }
}
