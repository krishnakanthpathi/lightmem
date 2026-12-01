use chrono::{DateTime, Duration, Utc};
use lightmem::models::{LightMemConfig, MemoryConflict, MemoryRecord, MemoryStatus, MemoryType};
use lightmem::services::embeddings::MultimodalInput;
use lightmem::services::{Reranker, Top1Reranker};
use lightmem::storage::Storage;
use lightmem::LightMem;

fn record(content: &str, category: MemoryType, at: DateTime<Utc>) -> MemoryRecord {
    let mut memory = MemoryRecord::new(category, content.into(), content.into(), vec![], 0.9, None);
    memory.created_at = at;
    memory.updated_at = at;
    memory
}

fn open(path: &std::path::Path) -> LightMem {
    LightMem::open_at(
        path,
        LightMemConfig {
            backend: "hash".into(),
            reranker: "top1".into(),
            ..LightMemConfig::default()
        },
    )
    .unwrap()
}

#[test]
fn day_recall_exhausts_candidates_beyond_global_prefix_for_text_and_multimodal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("day.db");
    let now = Utc::now();
    let day = now - Duration::days(3);
    let target = record("quartz", MemoryType::Fact, day);
    let storage = Storage::open(&path).unwrap();
    for i in 0..270 {
        storage
            .insert_memory(
                &record(&format!("quartz signal sample {i}"), MemoryType::Fact, now),
                None,
            )
            .unwrap();
    }
    storage.insert_memory(&target, None).unwrap();
    drop(storage);
    let mem = open(&path);
    mem.reindex(|_, _| {}).unwrap();
    let global = mem.recall("quartz signal", None, None, 250, None).unwrap();
    assert_eq!(global.len(), 250);
    assert!(
        !global.iter().any(|h| h.memory.id == target.id),
        "fixture target must be outside global prefix"
    );
    let text = mem
        .recall_with_date("quartz", None, None, Some(day.date_naive()), 1, None)
        .unwrap();
    assert_eq!(
        text.len(),
        1,
        "day recall must not inspect only the global top 250"
    );
    assert_eq!(text[0].memory.id, target.id);
    let media = mem
        .recall_multimodal_expanded(
            &MultimodalInput::text_only("quartz"),
            None,
            None,
            Some(day.date_naive()),
            1,
            None,
            false,
        )
        .unwrap();
    assert_eq!(media.len(), 1);
    assert_eq!(media[0].memory.id, target.id);
}

#[test]
fn local_conflict_merge_allows_supersede_preserving_independent_claims() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("merge.db");
    let now = Utc::now();
    let older = record(
        "Postgres runs on port 5432; backups are enabled.",
        MemoryType::Fact,
        now - Duration::days(1),
    );
    let newer = record("Postgres runs on port 6432.", MemoryType::Fact, now);
    // Local fallback merges: newer wins, preserving older attachments
    let merged = Top1Reranker.merge_conflict(&older, &newer).unwrap();
    assert_eq!(merged.content, "Postgres runs on port 6432.");
    let storage = Storage::open(&path).unwrap();
    storage.insert_memory(&older, None).unwrap();
    storage.insert_memory(&newer, None).unwrap();
    drop(storage);
    let mem = open(&path);
    mem.reindex(|_, _| {}).unwrap();
    let pair = MemoryConflict {
        older_memory: older.clone(),
        newer_memory: newer.clone(),
        similarity: 0.9,
        overlap_ratio: 0.8,
    };
    assert!(mem.merge_conflict_pair(&pair, Some("top1")).is_ok());
    let reloaded = mem.get(&older.id).unwrap();
    // Older should be soft-retired after merge
    assert!(reloaded.is_none() || reloaded.unwrap().status == MemoryStatus::Expired);
    assert_eq!(mem.get(&newer.id).unwrap().unwrap().content, newer.content);
    let same = record(&older.content, MemoryType::Fact, now);
    assert_eq!(
        Top1Reranker.merge_conflict(&older, &same).unwrap().content,
        older.content
    );
}

#[test]
fn multi_hop_boosts_linked_hits_without_evicting_direct_matches_via_unrelated_neighbors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("multihop.db");
    let mem = open(&path);

    let seed = mem
        .remember(
            "Primary pilgrim group anchor with Aadhaar records.",
            Some(MemoryType::Fact),
            Some("TTD Pilgrim Group".to_string()),
            vec!["ttd".to_string(), "family".to_string()],
            Some(1.0),
        )
        .unwrap();

    // Direct query match that is also linked to seed
    let direct_linked = mem
        .remember(
            "Relative S Prasad Rao for ttd trip with Aadhaar.",
            Some(MemoryType::Fact),
            Some("Family Relative Prasad".to_string()),
            vec!["ttd".to_string(), "relatives".to_string()],
            Some(1.0),
        )
        .unwrap();

    // Unrelated 1-hop neighbors linked to seed
    let noisy1 = mem
        .remember(
            "Unrelated checklist alpha notes.",
            Some(MemoryType::Fact),
            Some("Alpha Note".to_string()),
            vec!["misc".to_string()],
            Some(0.9),
        )
        .unwrap();
    let noisy2 = mem
        .remember(
            "Unrelated checklist beta notes.",
            Some(MemoryType::Fact),
            Some("Beta Note".to_string()),
            vec!["misc".to_string()],
            Some(0.9),
        )
        .unwrap();

    mem.link(
        &seed.id,
        &direct_linked.id,
        Some("ttd_pilgrim_group"),
        Some(1.0),
    )
    .unwrap();
    mem.link(&seed.id, &noisy1.id, Some("relates_to"), Some(1.0))
        .unwrap();
    mem.link(&seed.id, &noisy2.id, Some("relates_to"), Some(1.0))
        .unwrap();

    // Limit = 2: seed + direct_linked must remain the top 2, never evicted by noisy1/noisy2
    let hits = mem
        .recall_expanded("ttd", None, None, None, 2, None, true)
        .unwrap();
    assert_eq!(hits.len(), 2);
    let ids: Vec<&str> = hits.iter().map(|h| h.memory.id.as_str()).collect();
    assert!(ids.contains(&seed.id.as_str()));
    assert!(
        ids.contains(&direct_linked.id.as_str()),
        "Multi-hop must preserve/boost directly relevant linked hits instead of evicting them for unrelated neighbors: got {ids:?}"
    );
}

#[test]
fn synthesis_answer_expands_graph_links_and_forwards_tags_to_llm() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured_req = Arc::new(Mutex::new(String::new()));
    let captured_clone = Arc::clone(&captured_req);

    let handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut reader = BufReader::new(&stream);
            let mut headers = String::new();
            let mut content_len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                headers.push_str(&line);
            }
            let mut body = vec![0u8; content_len];
            if content_len > 0 {
                let _ = reader.read_exact(&mut body);
            }
            *captured_clone.lock().unwrap() =
                format!("{}{}", headers, String::from_utf8_lossy(&body));
            let resp_body = r#"{"choices":[{"message":{"content":"{\"answer\":\"- Krishna\\n- Suresh Mavayya\",\"memory_index\":[0,1],\"confidence\":0.95}"}}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("syn_answer.db");
    let mem = LightMem::open_at(
        &path,
        LightMemConfig {
            backend: "hash".into(),
            reranker: "ollama:mock".into(),
            ollama_url: format!("http://127.0.0.1:{port}"),
            ..LightMemConfig::default()
        },
    )
    .unwrap();

    let primary = mem
        .remember(
            "Krishna is going to Tirumala.",
            Some(MemoryType::Fact),
            Some("TTD Trip Anchor".to_string()),
            vec!["ttd".to_string()],
            Some(1.0),
        )
        .unwrap();
    let linked_relative = mem
        .remember(
            "Suresh Mavayya Aadhaar 589385988894.",
            Some(MemoryType::Fact),
            Some("Maternal Uncle".to_string()),
            vec!["family".to_string(), "relatives".to_string()],
            Some(1.0),
        )
        .unwrap();
    mem.link(
        &primary.id,
        &linked_relative.id,
        Some("ttd_group"),
        Some(1.0),
    )
    .unwrap();

    // Even with limit=1, synthesis query "all pilgrims for ttd" must expand 1-hop neighbor and expose tags
    let ans = mem
        .answer_with_filters(
            "all pilgrims for ttd",
            None,
            None,
            None,
            &[],
            None,
            None,
            1,
            None,
        )
        .unwrap();
    let _ = handle.join();

    let req = captured_req.lock().unwrap();
    assert!(
        req.contains("Suresh Mavayya"),
        "Synthesis answer must pull 1-hop linked neighbor into prompt: {req}"
    );
    assert!(
        req.contains("[tags: ttd]"),
        "Synthesis prompt must expose tags to LLM: {req}"
    );
    assert!(ans.answer.contains("Suresh Mavayya"));
}
