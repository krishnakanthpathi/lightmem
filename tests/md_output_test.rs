use lightmem::LightMemConfig;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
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

#[test]
fn test_md_output_memories_links_structure_and_answer() {
    use std::io::{Read, Write};

    // Mock OpenAI chat completion endpoint for `lmem answer --md`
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
            let body_json = serde_json::json!({
                "choices": [{
                    "message": {
                        "content": "{\"answer\": \"We chose PostgreSQL 16 with WAL archiving.\", \"confidence\": 0.92, \"citations\": []}"
                    }
                }]
            });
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
    let cfg_dir = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("config.json"),
        serde_json::to_string_pretty(&LightMemConfig {
            backend: "hash".to_string(),
            reranker: "ollama:mock-llm".to_string(),
            ollama_url: format!("http://{}", addr),
            entity_extraction: "off".to_string(),
            ..Default::default()
        })
        .unwrap(),
    )
    .unwrap();

    let db_path = dir.path().join("memories.db");

    // 1. Remember two memories via --md
    let r1 = run_lmem(
        &cfg_dir,
        &db_path,
        &[
            "remember",
            "Database decision: use PostgreSQL 16 for relational billing.",
            "-t",
            "decision",
            "--tags",
            "db,postgres",
            "--md",
        ],
    );
    assert!(
        r1.status.success(),
        "{}",
        String::from_utf8_lossy(&r1.stderr)
    );
    let r1_md = String::from_utf8_lossy(&r1.stdout);
    assert!(r1_md.contains("# Stored Memory"));
    assert!(r1_md.contains("PostgreSQL 16"));
    assert!(!r1_md.contains('\x1b'));

    let r2 = run_lmem(
        &cfg_dir,
        &db_path,
        &[
            "remember",
            "Backup rule: enable continuous WAL archiving to S3.",
            "-t",
            "fact",
            "--tags",
            "db,backup",
            "--md",
        ],
    );
    assert!(r2.status.success());

    // Fetch IDs cleanly using `list -l 20 --md`
    let list_md = run_lmem(&cfg_dir, &db_path, &["list", "-l", "20", "--md"]);
    assert!(list_md.status.success());
    let list_md_str = String::from_utf8_lossy(&list_md.stdout);
    assert!(list_md_str.contains("# Memories"));
    assert!(list_md_str.contains("## Structure"));
    assert!(!list_md_str.contains('\x1b'));
    assert!(!list_md_str.trim_start().starts_with('{'));

    // Link via `link` using exact IDs extracted from list --md (`- **ID:** `<id>``)
    let ids: Vec<String> = list_md_str
        .lines()
        .filter_map(|line| {
            line.strip_prefix("- **ID:** `")
                .and_then(|rest| rest.strip_suffix('`'))
                .map(ToString::to_string)
        })
        .collect();
    assert_eq!(
        ids.len(),
        2,
        "Expected 2 IDs in list --md:\n{}",
        list_md_str
    );

    let link_md = run_lmem(
        &cfg_dir,
        &db_path,
        &["link", &ids[0], &ids[1], "-r", "depends_on", "--md"],
    );
    assert!(link_md.status.success());
    let link_md_str = String::from_utf8_lossy(&link_md.stdout);
    assert!(link_md_str.contains("# Link Created"));
    assert!(link_md_str.contains("depends_on"));

    // Check inspect, links, related, graph, recall, stats, and answer with --md
    let inspect_md = run_lmem(&cfg_dir, &db_path, &["inspect", &ids[0], "--md"]);
    assert!(inspect_md.status.success());
    let inspect_str = String::from_utf8_lossy(&inspect_md.stdout);
    assert!(inspect_str.contains("# Memory Inspection"));
    assert!(inspect_str.contains("## Structure"));
    assert!(inspect_str.contains("Links"));
    assert!(!inspect_str.contains('\x1b'));

    let related_md = run_lmem(&cfg_dir, &db_path, &["related", &ids[0], "--md"]);
    assert!(related_md.status.success());
    let related_str = String::from_utf8_lossy(&related_md.stdout);
    assert!(related_str.contains("## Structure"));
    assert!(related_str.contains("## Memories & Links"));

    let graph_md = run_lmem(&cfg_dir, &db_path, &["graph", "--md"]);
    assert!(graph_md.status.success());
    let graph_str = String::from_utf8_lossy(&graph_md.stdout);
    assert!(graph_str.contains("# Knowledge Graph"));
    assert!(graph_str.contains("depends_on"));

    let recall_md = run_lmem(
        &cfg_dir,
        &db_path,
        &["recall", "PostgreSQL billing", "--md"],
    );
    assert!(recall_md.status.success());
    let recall_str = String::from_utf8_lossy(&recall_md.stdout);
    assert!(recall_str.contains("# Recall:"));
    assert!(recall_str.contains("## Memories"));

    let stats_md = run_lmem(&cfg_dir, &db_path, &["stats", "--md"]);
    assert!(stats_md.status.success());
    let stats_str = String::from_utf8_lossy(&stats_md.stdout);
    assert!(stats_str.contains("# Vault Stats"));
    assert!(stats_str.contains("## Structure"));

    let ans_md = run_lmem(
        &cfg_dir,
        &db_path,
        &["answer", "Which database did we choose?", "--md"],
    );
    assert!(
        ans_md.status.success(),
        "{}",
        String::from_utf8_lossy(&ans_md.stderr)
    );
    let ans_str = String::from_utf8_lossy(&ans_md.stdout);
    assert!(ans_str.contains("# Answer"));
    assert!(ans_str.contains("## Structure"));
}
