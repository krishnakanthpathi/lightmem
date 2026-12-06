use lightmem::{
    LightMem, LightMemConfig, MemoryType, RemoteClient, SkillAddOptions, SkillAddRequest,
    SkillController, SkillSearchRequest,
};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tempfile::tempdir;

fn lmem_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_lmem"))
}

fn run_lmem(cfg_dir: &Path, db_path: &Path, args: &[&str]) -> std::process::Output {
    Command::new(lmem_bin())
        .env("LIGHTMEM_CONFIG_DIR", cfg_dir)
        .env("LIGHTMEM_DB", db_path)
        .arg("--db")
        .arg(db_path)
        .args(args)
        .output()
        .expect("failed to execute lmem binary")
}

fn create_sample_skill(dir: &Path, name: &str, desc: &str, body: &str, extras: &[(&str, &str)]) {
    std::fs::create_dir_all(dir).unwrap();
    let md = format!(
        "---\nname: {}\ndescription: {}\ntags: [test, {}]\n---\n\n{}",
        name, desc, name, body
    );
    std::fs::write(dir.join("SKILL.md"), md).unwrap();
    for (rel, content) in extras {
        let target = dir.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(target, content).unwrap();
    }
}

#[test]
fn test_skill_controller_keyword_extraction_sync_search_and_isolation() {
    let dir = tempdir().unwrap();
    let mem_db = dir.path().join("memories.db");
    let skills_db = dir.path().join("skills.db");
    let skills_dir = dir.path().join("skills");
    let src_root = dir.path().join("incoming");

    let cfg = LightMemConfig {
        backend: "hash".to_string(),
        reranker: "top1".to_string(),
        entity_extraction: "off".to_string(),
        ..Default::default()
    };

    // 1. Add a conflicting memory to memories.db to ensure dedicated skills.db stays isolated
    let lm = LightMem::open_at(&mem_db, cfg.clone()).unwrap();
    lm.remember(
        "TTD Tirumala darshan personal booking reminder",
        None,
        None,
        vec![],
        None,
    )
    .unwrap();

    // 2. Open keyword-based SkillController (local deterministic fallback without active LLM)
    let sc = SkillController::open_at(&skills_db, &skills_dir, cfg.clone()).unwrap();

    // Create a large skill with deep body sections + extra files (and a .pyc ignored)
    let mut rea_body =
        String::from("# Overview\n\nAnalyze native binaries.\n\n## Deep Artifact Rules\n\n");
    for i in 0..120 {
        rea_body.push_str(&format!(
            "Step {}: Inspect ELF headers, PE resources, and bytecode layouts cleanly.\n",
            i
        ));
    }
    rea_body.push_str("\n## Erlang & Python Bytecode\n\nUse inspect_erlang_beam on .beam and inspect_python_pyc on .pyc files.\n");

    let rea_src = src_root.join("rea-demo");
    create_sample_skill(
        &rea_src,
        "rea-demo",
        "Reverse engineer shipped artifacts and binaries.",
        &rea_body,
        &[
            (
                "references/android.md",
                "# Android APK Analysis\n\nTrace JNI bindings and DEX class overloads inside APK files.\n",
            ),
            ("scripts/__pycache__/ignored.pyc", "binary"),
        ],
    );

    let geo_src = src_root.join("geo-demo");
    create_sample_skill(
        &geo_src,
        "geo-demo",
        "Post-round GeoGuessr coaching assistant.",
        "# Flow\n\nAudit rounds after completion.\n",
        &[(
            "references/hemisphere.md",
            "# Hemisphere Rules\n\nCheck compass sun direction and shadows to detect northern vs southern hemisphere.\n",
        )],
    );

    let rec1 = sc.add_folder(&rea_src, SkillAddOptions::default()).unwrap();
    let rec2 = sc.add_folder(&geo_src, SkillAddOptions::default()).unwrap();
    assert_eq!(rec1.name, "rea-demo");
    assert_eq!(rec1.file_count, 2); // SKILL.md + references/android.md (.pyc ignored)
    assert!(!rec1.keywords.is_empty());
    assert_eq!(rec1.keyword_source, "local");
    assert_eq!(rec2.name, "geo-demo");

    // 3. Verify deep body query matches rea-demo
    let hits_beam = sc
        .search(
            "Inspect Erlang beam bytecode and pyc header",
            3,
            Some(0.1),
            true,
        )
        .unwrap();
    assert!(!hits_beam.is_empty());
    assert_eq!(hits_beam[0].skill.name, "rea-demo");
    assert!(hits_beam[0]
        .skill_md
        .as_deref()
        .unwrap()
        .contains("inspect_erlang_beam"));

    // 4. Verify inside-file query matches geo-demo & lists matched file
    let hits_geo = sc
        .search(
            "Use sun compass direction to check hemisphere",
            3,
            Some(0.1),
            false,
        )
        .unwrap();
    assert!(!hits_geo.is_empty());
    assert_eq!(hits_geo[0].skill.name, "geo-demo");
    assert!(hits_geo[0]
        .matched_files
        .contains(&"references/hemisphere.md".to_string()));

    // 5. Verify unrelated query returns empty cleanly
    let hits_neg = sc
        .search(
            "Fix PostgreSQL foreign key constraint error",
            3,
            Some(0.85),
            false,
        )
        .unwrap();
    assert!(hits_neg.is_empty());

    // 6. Verify path traversal protection in SkillController::get
    assert!(sc.get("rea-demo", Some("../../etc/passwd")).is_err());
    let (_, android_txt, files) = sc.get("rea-demo", Some("references/android.md")).unwrap();
    assert!(android_txt.contains("Trace JNI bindings"));
    assert_eq!(files, vec!["references/android.md"]);

    // 7. Incremental sync: unchanged skips, modified file re-indexes, removed folder deletes
    let sync1 = sc.sync(SkillAddOptions::default()).unwrap();
    assert_eq!(sync1.unchanged.len(), 2);
    assert!(sync1.added.is_empty() && sync1.updated.is_empty() && sync1.removed.is_empty());

    std::fs::write(
        skills_dir.join("geo-demo/scripts_extra.py"),
        "print('new script inside geo-demo')\n",
    )
    .unwrap();
    let sync2 = sc.sync(SkillAddOptions::default()).unwrap();
    assert_eq!(sync2.updated, vec!["geo-demo"]);

    assert!(sc.remove("geo-demo", true).unwrap());
    assert!(!skills_dir.join("geo-demo").exists());
    let (remaining, _) = sc.list().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].name, "rea-demo");

    // 8. Reindex keeps keyword+FTS5 index healthy and populates metadata
    assert_eq!(sc.reindex(false).unwrap(), 1);
    let (_, meta) = sc.list().unwrap();
    assert_eq!(meta.mode, "keywords");
    assert_eq!(meta.skills_count, 1);
    assert!(meta.keywords_count > 0);
}

#[test]
fn test_answer_llm_keyword_extraction_and_legacy_db_migration() {
    use std::io::{Read, Write};

    // Mock OpenAI-compatible /v1/chat/completions server acting as Answer LLM
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut req_bytes = Vec::new();
            let mut buf = [0u8; 4096];
            let mut header_end = None;
            let mut expected_total = None;
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                req_bytes.extend_from_slice(&buf[..n]);
                if header_end.is_none() {
                    if let Some(pos) = req_bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let end = pos + 4;
                        header_end = Some(end);
                        let hdr = String::from_utf8_lossy(&req_bytes[..end]);
                        let content_len = hdr
                            .lines()
                            .find_map(|line| {
                                let (k, v) = line.split_once(':')?;
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    v.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        expected_total = Some(end + content_len);
                    }
                }
                if let Some(total) = expected_total {
                    if req_bytes.len() >= total {
                        break;
                    }
                }
            }
            let req = String::from_utf8_lossy(&req_bytes);
            let body_json = if req.contains("Skill:")
                || req.contains("postgresql")
                || req.contains("Postgres")
                || req.contains("WAL")
            {
                serde_json::json!({
                    "choices": [{
                        "message": {
                            "content": "{\"keywords\": [\"postgres\", \"backup\", \"pg_dump\", \"wal\", \"restore\"]}"
                        }
                    }]
                })
            } else {
                serde_json::json!({
                    "choices": [{
                        "message": {
                            "content": "{\"keywords\": [\"unknown\"]}"
                        }
                    }]
                })
            };
            let body_str = body_json.to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let dir = tempdir().unwrap();
    let skills_db = dir.path().join("skills.db");
    let skills_dir = dir.path().join("skills");
    std::fs::create_dir_all(&skills_dir).unwrap();

    // Seed legacy 0.14.0 skills.db schema with chunk_count, total_tokens, and skill_vectors
    {
        let conn = rusqlite::Connection::open(&skills_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE skills (
                id TEXT PRIMARY KEY,
                name TEXT UNIQUE NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                tags TEXT NOT NULL DEFAULT '[]',
                folder_path TEXT NOT NULL,
                skill_md_path TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                file_count INTEGER NOT NULL DEFAULT 1,
                chunk_count INTEGER NOT NULL DEFAULT 0,
                total_tokens INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE skill_vectors (id TEXT PRIMARY KEY, skill_id TEXT);
            CREATE TABLE skill_embedding_state (key TEXT PRIMARY KEY, value TEXT);",
        )
        .unwrap();
    }

    let cfg = LightMemConfig {
        backend: "hash".to_string(),
        reranker: "ollama:mock-llm".to_string(),
        ollama_url: format!("http://{}", addr),
        entity_extraction: "off".to_string(),
        ..Default::default()
    };

    let sc = SkillController::open_at(&skills_db, &skills_dir, cfg).unwrap();

    let pg_skill = dir.path().join("pg-backup");
    create_sample_skill(
        &pg_skill,
        "pg-backup",
        "Automated archival procedures for relational engines.",
        "# Procedure\n\nConfigure nightly pg_dump snapshots and point-in-time recovery.\n",
        &[],
    );

    let added = sc
        .add_folder(&pg_skill, SkillAddOptions::default())
        .unwrap();
    assert_eq!(added.keyword_source, "ollama:mock-llm");
    assert!(added.keywords.contains(&"postgres".to_string()));
    assert!(added.keywords.contains(&"wal".to_string()));

    let hits = sc
        .search(
            "Need to restore a Postgres database from WAL",
            3,
            None,
            false,
        )
        .unwrap();
    assert_eq!(hits[0].skill.name, "pg-backup");
    assert!(hits[0]
        .matched_keywords
        .iter()
        .any(|k| k == "postgres" || k == "wal" || k == "restore"));

    // Confirm legacy vector tables were dropped during schema migration
    let conn = rusqlite::Connection::open(&skills_db).unwrap();
    let vec_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='skill_vectors'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(vec_table, 0);
}

#[test]
fn test_rust_app_shared_embedder_http_api_and_cli_skills_lifecycle() {
    let dir = tempdir().unwrap();
    let cfg_dir = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("config.json"),
        serde_json::to_string_pretty(&LightMemConfig {
            backend: "hash".to_string(),
            reranker: "top1".to_string(),
            entity_extraction: "off".to_string(),
            ..Default::default()
        })
        .unwrap(),
    )
    .unwrap();

    let mem_db = dir.path().join("memories.db");
    let src_skill = dir.path().join("src_ttd");
    create_sample_skill(
        &src_skill,
        "ttd-autofill",
        "Autofill Tirumala Tirupati Devasthanams darshan booking forms in Chrome.",
        "# Flow\n\nUse React Main World script injection and isTrusted click bypass.\n",
        &[("scripts/fill.py", "print('fill tirumala darshan form')")],
    );

    // 1. CLI skill add, list, search, get, remove
    let add_out = run_lmem(
        &cfg_dir,
        &mem_db,
        &["skill", "add", src_skill.to_str().unwrap(), "--json"],
    );
    assert!(
        add_out.status.success(),
        "skill add failed: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );
    let add_json: serde_json::Value = serde_json::from_slice(&add_out.stdout).unwrap();
    assert_eq!(add_json["skill"]["name"], "ttd-autofill");

    let search_out = run_lmem(
        &cfg_dir,
        &mem_db,
        &[
            "skill",
            "search",
            "Tirumala darshan Chrome form",
            "--full",
            "--json",
        ],
    );
    assert!(search_out.status.success());
    let hits: serde_json::Value = serde_json::from_slice(&search_out.stdout).unwrap();
    assert_eq!(hits[0]["skill"]["name"], "ttd-autofill");
    assert!(hits[0]["skill_md"]
        .as_str()
        .unwrap()
        .contains("React Main World"));

    // Verify `--md` Markdown output for skill search & list
    let search_md = run_lmem(
        &cfg_dir,
        &mem_db,
        &[
            "skill",
            "search",
            "Tirumala darshan Chrome form",
            "--full",
            "--md",
        ],
    );
    assert!(search_md.status.success());
    let search_md_str = String::from_utf8_lossy(&search_md.stdout);
    assert!(search_md_str.contains("# Skill Search:"));
    assert!(search_md_str.contains("ttd-autofill"));
    assert!(search_md_str.contains("React Main World"));
    assert!(!search_md_str.contains('\x1b'));

    let list_md = run_lmem(&cfg_dir, &mem_db, &["skill", "list", "--md"]);
    assert!(list_md.status.success());
    let list_md_str = String::from_utf8_lossy(&list_md.stdout);
    assert!(list_md_str.contains("# Agent Skills Index"));
    assert!(list_md_str.contains("keywords"));

    // Verify `lmem connect --help` still works cleanly without alias collision
    let conn_help = run_lmem(&cfg_dir, &mem_db, &["connect", "--help"]);
    assert!(conn_help.status.success());

    // 2. Shared Rust SDK + HTTP API integration
    let cfg = LightMemConfig {
        backend: "hash".to_string(),
        ..Default::default()
    };
    let lm = Arc::new(LightMem::open_at(&mem_db, cfg).unwrap());
    lm.remember(
        "Remember Tirumala pilgrim details",
        Some(MemoryType::Fact),
        None,
        vec![],
        None,
    )
    .unwrap();
    // open_skills shares the embedder & opens sibling skills.db
    let sc = lm.open_skills().unwrap();
    assert_eq!(sc.list().unwrap().0.len(), 1);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let api_key = "skill_api_secret".to_string();
    let srv_lm = Arc::clone(&lm);
    let srv_key = api_key.clone();
    std::thread::spawn(move || {
        let _ = lightmem::services::api_server::serve_loop(listener, srv_lm, Some(srv_key));
    });

    let client = RemoteClient::new(&base_url, Some(api_key));
    let remote_hits = client
        .skills_search(&SkillSearchRequest {
            query: "Tirumala Chrome autofill".to_string(),
            limit: 3,
            min_similarity: None,
            include_body: true,
        })
        .unwrap();
    assert_eq!(remote_hits[0].skill.name, "ttd-autofill");

    let remote_list = client.skills_list().unwrap();
    assert_eq!(remote_list.skills.len(), 1);

    let remote_get = client
        .skills_get("ttd-autofill", Some("scripts/fill.py"))
        .unwrap();
    assert!(remote_get.content.contains("fill tirumala darshan form"));

    let src_skill2 = dir.path().join("src_udemy");
    create_sample_skill(
        &src_skill2,
        "udemy-captions",
        "Extract Udemy lecture transcripts.",
        "# Usage\n\nRun extract_lecture.py.\n",
        &[],
    );
    let (added2, _, _) = client
        .skills_add(&SkillAddRequest {
            path: src_skill2.display().to_string(),
            name: None,
            symlink: false,
            skip_files: false,
        })
        .unwrap();
    assert_eq!(added2.name, "udemy-captions");
    assert!(client.skills_remove("udemy-captions", true).unwrap());
}

#[cfg(feature = "mcp")]
#[test]
fn test_mcp_skills_tools_end_to_end() {
    use std::io::Write;
    use std::process::Stdio;

    let dir = tempdir().unwrap();
    let cfg_dir = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("config.json"),
        serde_json::to_string_pretty(&LightMemConfig {
            backend: "hash".to_string(),
            reranker: "top1".to_string(),
            entity_extraction: "off".to_string(),
            ..Default::default()
        })
        .unwrap(),
    )
    .unwrap();

    let mem_db = dir.path().join("memories.db");
    let src_skill = dir.path().join("mcp-skill");
    create_sample_skill(
        &src_skill,
        "mcp-skill",
        "Automated MCP diagnostic workflow.",
        "# Flow\n\nCheck MCP JSON-RPC tool handlers.\n",
        &[(
            "notes/guide.md",
            "# Guide\n\nInspect JSON-RPC notifications cleanly.\n",
        )],
    );

    let mut child = Command::new(lmem_bin())
        .env("LIGHTMEM_CONFIG_DIR", &cfg_dir)
        .env("LIGHTMEM_DB", &mem_db)
        .args(["--db", mem_db.to_str().unwrap(), "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        let reqs = [
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"skill_add","arguments":{"path":src_skill.to_str().unwrap()}}}),
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"skill_search","arguments":{"query":"JSON-RPC notifications","limit":3,"include_body":true}}}),
            serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"skill_read","arguments":{"name":"mcp-skill","file":"notes/guide.md"}}}),
            serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"skill_list","arguments":{}}}),
            serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"skill_remove","arguments":{"name":"mcp-skill","purge_files":true}}}),
        ];
        for r in reqs {
            writeln!(stdin, "{}", r).unwrap();
        }
    }

    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<serde_json::Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 5);
    assert!(lines[1]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("mcp-skill"));
    assert!(lines[2]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Inspect JSON-RPC notifications"));
    assert!(
        lines[4]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("\"removed\":true")
            || lines[4]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("\"removed\": true")
    );
}
