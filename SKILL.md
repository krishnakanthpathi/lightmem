---
name: lightmem
description: Ultra-fast local AI agent persistent memory engine (`lmem`). Use this skill to store, search, answer questions from, attach/retrieve multimodal files (images, audio, video, documents) with `--path`/`--paths`, update in-place, manage tags and links, deduplicate/merge conflicts, and export/import persistent memories across sessions using SQLite WAL + FTS5 BM25 + ONNX/Ollama vector embeddings and Extractive QA reranking.
---

# LightMem (`lmem`) Skill

Operational reference for using the `lmem` CLI to persist, retrieve, query, update, attach media/files, and maintain agent memories across sessions.

---

## Quick Installation

```bash
# macOS & Linux
curl -fsSL https://raw.githubusercontent.com/krishnakanthpathi/lightmem/main/install.sh | sh

# Python pip
pip install -U lmem
```

---

## 1. Core CLI Commands

Execute `lmem` via shell commands. Never simulate memory storage.

```bash
# 1. Store a memory (or pass `-` to read content from stdin)
lmem remember "PostgreSQL primary runs on port 5432 with WAL archiving enabled" \
  -t fact \
  --title "PostgreSQL Primary Config" \
  --tags "postgres,database,port,production" \
  --confidence 0.95 \
  --provenance validated \
  --supersede
echo "piped note" | lmem remember -

# 2. Store Files, Images, Audio & Documents (0600 BLOB vault)
lmem remember "Kubernetes ingress diagram" -f ./ingress.png
lmem remember -f ./standup_note.wav -f ./spec.pdf
lmem inspect <MEMORY_ID> --path                                 # Print absolute path of attachment
lmem inspect <ID1> <ID2> --paths                                # Print absolute paths across memories
lmem inspect <MEMORY_ID> --open                                 # Open attachment in default OS app

# 3. Hybrid Search & Similarity Filtering
lmem recall "postgres port" -l 5
lmem recall "postgres" --tag database --tag production          # Filter search by repeatable tags
lmem recall "service" --entity port=5432 --session chat-123     # Filter by entity and session ID
lmem recall "ingress.png" --media image                         # Filter by media kind (image|audio|video|document|code|archive|binary|any)
lmem recall "diagram" -m image -l 1 --path                      # Print file path of top match
lmem recall "service gateway" -l 20 --multi-hop                 # Expand hits with 1-hop graph neighbors (use -l 20 for full groups)

# 4. List, Sort & Paginate Memories
lmem list                                                       # List active memories chronologically
lmem list --limit 10 --page 1 --sort confidence --json          # Sort (newest|oldest|updated|confidence) + JSON
lmem list --tag postgres --entity port --session chat-123       # Filter memories by tag, entity, and session
lmem list -t decision                                           # Filter memories by category
lmem list --status all                                          # View active, expired, or all memories

# 5. In-Place Update
lmem update <MEMORY_ID> --content "New text"                    # Update content and auto-re-embed
lmem update <MEMORY_ID> --title "Updated Title" -t fact --add-tag db --remove-tag tmp --clear-ttl
lmem update <MEMORY_ID> --ttl 7d --provenance validated -f ./notes.txt --refresh-entities

# 6. Knowledge Graph & Multi-Hop Traversal
lmem remember "API Gateway routes to [[PostgreSQL DB]]"         # Auto-links via [[wikilinks]]
lmem link <SRC_ID> <DST_ID> -r "depends_on" -w 1.0              # Explicit directional relation
lmem links <MEMORY_ID>                                          # View direct incoming/outgoing edges
lmem unlink <SRC_ID> <DST_ID>                                   # Remove link
lmem related <MEMORY_ID> --hops 2                               # Multi-hop graph traversal
lmem graph --focus <MEMORY_ID> --hops 2                         # Visual subgraph view in terminal

# 7. Tags & Entities Management
lmem tags                                                       # List all distinct tags and memory counts
lmem tags "post"                                                # Search tags matching substring
lmem entities                                                   # List extracted entity names, values & counts
lmem entities port --memories                                   # Show memories referencing an entity

# 8. Neural Extractive QA & Grounded Answers
lmem answer "what port does postgresql use" --tag database      # Filtered pinpoint extraction
lmem answer "list all postgres nodes" -l 20                     # Expand pool + 1-hop links for multi-record lists
lmem answer "what is my pincode" --entity pincode --precision --json

# 9. Conflict & Duplicate Resolution
lmem deduplicate                                                # Exact hash-based deterministic deduplication
lmem conflicts                                                  # Interactive semantic conflict review
lmem conflicts --yes                                            # Auto-merge detected conflicts via model
lmem conflicts --min-similarity 0.80 --json

# 10. Lifecycle, Delete, Backup & Restore
lmem inspect <MEMORY_ID> --json                                 # Deep inspection (aliases: get, show)
lmem delete <ID1> <ID2>                                         # Soft-delete one or more memories (aliases: forget, rm, del)
lmem delete --tag <TAG> --yes                                   # Soft-delete memories matching tag or --type
lmem delete <MEMORY_ID> --hard                                  # Permanently purge row + vector + FTS
lmem delete --all --yes                                         # Soft-delete all memories (requires --yes)
lmem restore <MEMORY_ID_OR_EXACT_TITLE>                         # Restore deleted memory and clear TTL
lmem clear --yes                                                # Soft-delete entire database (use --hard for permanent wipe)
lmem backup                                                     # Save portable ZIP backup to <vault_dir>/backups/
lmem backup --list                                              # List backups (newest first)
lmem restore --latest --yes                                     # Restore vault from latest backup (--merge to keep current)

# 11. Conversational Observation & Ingestion
lmem observe "User prefers dark mode and JetBrains Mono" --yes  # Ingest conversation and extract facts
lmem observe -f ./transcript.jsonl --dry-run                    # Preview extracted candidates

# 12. Import / Export & DB Transfer Bundles
lmem export --json --tag postgres --status all -o ./subset.json # Filtered JSON or OKF export
lmem bundle export -o ./vault_backup.zip                        # Full vault backup (.zip with DB & all media)
lmem bundle info ./vault_backup.zip                             # Inspect bundle manifest and media counts
lmem bundle import ./vault_backup.zip                           # Restore entire vault
lmem bundle import ./vault_backup.zip --merge                   # Merge into existing vault

# 13. Context, Identity & Multi-Vault Management
lmem context                                                    # View active connection, scope, and DB path
lmem status                                                     # View all managed vaults and connections
lmem identity list connections                                  # List registered connections
lmem identity connection-update <ID> --memory-scope project     # Update connection project or scope
lmem identity connection-remove <ID>                            # Remove registered connection (also user-remove/agent-remove/harness-remove)

# 14. Command History & Audit Trail
lmem history                                                    # View recent command execution history
lmem history "answer"                                           # Search history for commands matching query
lmem history --status error -n 10                               # Filter by status (success|error) with limit
lmem history --clear                                            # Clear command execution history

# 15. Engine Configuration
lmem setup                                                      # Interactive setup wizard
lmem model groq:qwen/qwen3.8-27b --api-key <key>                # Switch answer provider/model in one command
lmem config --preset local                                      # Apply preset (local|ollama|openai|gemini|groq|openrouter|deepseek|mistral|custom|demo)
lmem config                                                     # View active settings
lmem config path                                                # Print active config file path
lmem config get reranker                                        # Read a single config field (validates key)
lmem config set entity_extraction on                            # Set a single validated config field
lmem config --backend onnx|ollama|hash                          # Set embedding backend
lmem config --embedding-model <model>                           # Set vector embedding model (do NOT use --model)
lmem config --answer-model <model>                              # Set chat/QA model (e.g. gpt-4o-mini)
lmem config --entity-extraction on|off                          # Toggle entity extraction
lmem config --endpoint <url>                                    # Set OpenAI/LLM endpoint URL
lmem config --model-api-key <key>                               # Set LLM/model API key (--api-key sets remote server auth)
lmem config reload                                              # Reload settings from disk
lmem config reset --yes                                         # Reset config.json to defaults
lmem reindex --yes                                              # Rebuild embeddings after model change
lmem doctor                                                     # Run system diagnostics

# 16. Remote Server & Client Routing
lmem serve --host 127.0.0.1 --port 8080 --api-key "secret"      # Run server locally (pass --host 0.0.0.0 for LAN access)
lmem serve -d --host 0.0.0.0 --port 8080 --api-key "secret"     # Run as background daemon
lmem serve --status --json                                      # Check background daemon status (human or JSON)
lmem serve --stop                                               # Stop background daemon
lmem remote http://server:8080 --api-key "secret"               # Connect to remote LightMem
lmem local                                                      # Disconnect and return to local mode
```

---

## 2. Accuracy & Retrieval Rules

1. **Pair Tags with Graph Links**: For any group of related records, apply a shared `--tags` label and link them (`[[wikilinks]]` or `lmem link`). Hybrid search and `--multi-hop` back each other up if either a tag or a link is missing.
2. **Never Hardcode Closed Counts**: Do not write fixed totals like `"the three X"` inside summary notes. Keep wording open (`"Core X; see linked and tagged records"`) so `lmem answer` never stops early as new items are added.
3. **Bypass the Default `-l 10` Limit for Full Lists**: `lmem recall` and `lmem answer` default to 10 results. Pass `-l 20` (with `--multi-hop` on `recall`), or use `lmem list --tag <tag>` / `lmem related <ID> --hops 1` to retrieve every member of a group.
4. **Use `lmem update` and `--supersede`**: Update existing facts in place with `lmem update`, or pass `--supersede` on `lmem remember` when replacing outdated facts.
5. **Required Non-Interactive Flags**: Pass `--yes` with `lmem observe`, `lmem clear`, `lmem delete --all` / `--tag` / `--type`, and `lmem config --reset-db` (even with `--json`), and use `-g` when targeting the global vault from a project directory.
