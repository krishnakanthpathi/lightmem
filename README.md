# ❖ LightMem (`lmem`)

**Ultra-fast local-first persistent memory engine for AI agents: native Rust CLI, Python SDK, MCP server, and SQLite storage with zero mandatory cloud dependencies.**

[![GitHub Release](https://img.shields.io/github/v/release/krishnakanthpathi/lightmem?color=crimson&logo=github)](https://github.com/krishnakanthpathi/lightmem/releases)
[![PyPI version](https://img.shields.io/pypi/v/lmem.svg?color=blue&logo=pypi&logoColor=white)](https://pypi.org/project/lmem/)
[![Crates.io](https://img.shields.io/crates/v/lightmem.svg?color=orange&logo=rust)](https://crates.io/crates/lightmem)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey.svg)](https://github.com/krishnakanthpathi/lightmem)
[![Storage: Local-First](https://img.shields.io/badge/storage-local%20first-success.svg)](https://github.com/krishnakanthpathi/lightmem)

LightMem combines **SQLite WAL + FTS5 BM25** with **lazy-initialized ONNX vector embeddings** (`bge-small`), **local ONNX Extractive QA** (`minilm-squad2`) or **swappable OpenAI/Ollama LLM engines**, **secure `0600` SHA-256 multimodal file attachments** (images, audio, video, PDFs), **knowledge graph `[[wikilinks]]` with multi-hop traversal**, **nearest-neighbor conflict resolution**, and a **native Model Context Protocol (MCP) server** for AI agent IDEs.

---

## ◈ Table of Contents

- [Why LightMem?](#-why-lightmem)
- [Quick Installation](#-quick-installation)
- [Python SDK Quickstart](#-python-sdk-quickstart)
- [Core CLI Quickstart](#-core-cli-quickstart)
- [Engine Configuration & Backends](#-engine-configuration--backends)
- [Multimodal BLOB Vault](#-multimodal-blob-vault)
- [Knowledge Graph & Multi-Hop Traversal](#-knowledge-graph--multi-hop-traversal)
- [Extractive QA & Pinpoint Answers](#-extractive-qa--pinpoint-answers)
- [Single-File DB & Media Transfer Bundles](#-single-file-db--media-transfer-bundles)
- [Remote Server & Multi-Device Sync](#-remote-server--multi-device-sync)
- [Model Context Protocol (MCP) Server](#-model-context-protocol-mcp-server)
- [Memory Categories Reference](#-memory-categories-reference)
- [Development & Testing](#-development--testing)
- [License](#-license)

---

## ⚡ Why LightMem?

- **Zero Cloud Lock-in**: 100% offline by default. SQLite WAL database stays on your disk.
- **Sub-Millisecond Search**: Hybrid lexical (FTS5 BM25) + semantic vector cosine reciprocal rank fusion (RRF).
- **Neural Extractive QA**: Extracts exact fact spans directly from memory without filling LLM context windows.
- **Multimodal BLOB Storage**: Stores diagrams, photos, audio clips, and 4K videos in an isolated `0600` SQLite BLOB vault with instant path materialization (`--path`) and direct viewing (`--open`).
- **Markdown LLM Output (`--md`)**: Structured `# Memories`, `## Links`, and `## Structure` output designed for LLM context windows without JSON token overhead (`--json` remains available for scripts).
- **Graph Multi-Hop Traversal**: Connect memories with Obsidian-style `[[wikilinks]]` or explicit weighted edges.
- **Nearest-Neighbor Conflict Merging**: Automatically identifies overlapping or contradictory memories via vector similarity and token overlap.
- **Single-File Bundles**: Export and restore complete memory vaults (database + full embeddings + all attached physical files) in a single compressed `.zip` bundle.

---

## ◈ Quick Installation

### Universal Shell Installer (macOS & Linux)
```bash
curl -fsSL https://raw.githubusercontent.com/krishnakanthpathi/lightmem/main/install.sh | sh
```

### Python Package (with native precompiled binary)
```bash
pip install -U lmem
```

### Windows (PowerShell)
```powershell
irm https://raw.githubusercontent.com/krishnakanthpathi/lightmem/main/install.ps1 | iex
```

### Cargo / Build from Source
```bash
cargo install --path . --force
```

---

## 🐍 Python SDK Quickstart

```python
from lmem import LightMem

# Initialize local vault (defaults to ~/.lightmem/memories.db)
lm = LightMem()

# 1. Store a memory (category auto-infers across 14 types if omitted)
memory = lm.remember(
    "PostgreSQL primary runs on port 5432 with WAL archiving enabled",
    category="fact",
    title="PostgreSQL Primary Config",
    tags=["postgres", "database", "production"],
    confidence=0.95,
)
print(f"Stored memory ID: {memory.id}")

# 2. Hybrid Recall (FTS5 BM25 + Vector Cosine RRF)
results = lm.recall("postgres port", limit=5)
for r in results:
    print(f"[{r.score:.2f}] {r.memory.title}: {r.memory.content}")

# 3. Neural Extractive QA (extracts exact fact span)
answer = lm.answer("what port does postgresql use?")
print(f"Extracted Answer: {answer.answer}")      # e.g. "5432"

# 4. Attach and recall physical files
from pathlib import Path
notes = Path("ingress-diagram.png")
if notes.exists():
    lm.remember("Kubernetes ingress diagram", files=[notes])
    paths = lm.recall("ingress", media="image", limit=1, path=True)
    print(f"File path: {paths}")

# 5. Graph linking and multi-hop traversal
lm.remember("API Gateway routes to [[PostgreSQL Primary Config]]")
related = lm.related(memory.id, hops=2)

# 6. Single-file DB & media transfer bundle
lm.bundle_export("my-vault.zip")
lm.bundle_import("my-vault.zip", mode="replace")  # or mode="merge"
```

---

## ✦ Core CLI Quickstart

```bash
# 1. Store a memory (or pass `-` to read content from stdin)
lmem remember "PostgreSQL primary runs on port 5432 with WAL archiving enabled" \
  -t fact \
  --title "Postgres Port" \
  --tags "postgres,database,production" \
  --confidence 0.95 \
  --supersede

# 2. Recall memories (hybrid vector + full-text search)
lmem recall "postgres port" --limit 5
lmem recall "postgres" --tag database --entity port=5432  # Filter by tags & entities

# 3. List, sort, and paginate memories
lmem list --limit 10 --page 1 --sort confidence    # Sort: newest|oldest|updated|confidence
lmem list --tag postgres --session chat-123        # Filter by tag and session ID
lmem list --status all                             # active | expired | all

# 4. Neural Extractive QA
lmem answer "what port does postgres use?"

# 5. In-place memory update
lmem update <MEMORY_ID> --content "New text"       # Updates content and re-embeds
lmem update <MEMORY_ID> --title "Postgres 16" --add-tag v16 --ttl 30d

# 6. Inspect memory record, entities, and links
lmem inspect <MEMORY_ID>
lmem entities                                      # List extracted entities & counts

# 7. Knowledge graph and tags
lmem links <MEMORY_ID>                             # Direct incoming/outgoing links
lmem tags                                          # List all tags and memory counts

# 8. Interactive conflict & duplicate review
lmem deduplicate                                   # Exact hash deduplication
lmem conflicts                                     # Semantic conflict review
lmem conflicts --yes                               # Auto-merge detected duplicates

# 9. Lifecycle, soft-delete, backup & restore
lmem delete <ID1> <ID2>                            # Soft-delete one or more records (aliases: forget, rm, del)
lmem delete --tag <TAG> --yes                      # Soft-delete matching records
lmem delete <MEMORY_ID> --hard                     # Permanent purge (DB + vector + FTS)
lmem restore <MEMORY_ID>                           # Restore soft-deleted memory
lmem clear --yes                                   # Soft-delete all records (use --hard for permanent wipe)
lmem backup                                        # Save portable backup to <vault_dir>/backups/
lmem restore --latest --yes                        # Restore most recent backup
```

---

## ⚙ Engine Configuration & Backends

LightMem uses unified, straightforward configuration settings stored in `~/.lightmem/config.json`.

```bash
# View active settings or inspect/set individual fields
lmem config
lmem config path
lmem config get reranker
lmem config set entity_extraction on

# Quick Setup Presets
lmem config --preset local        # 100% offline local ONNX search + answers
lmem config --preset ollama       # Local ONNX embeddings + local Ollama LLM
lmem config --preset openai       # Local ONNX embeddings + OpenAI (gpt-4o-mini)
lmem config --preset gemini       # Also available: groq, openrouter, deepseek, mistral, custom
lmem config --preset demo         # Deterministic hash search (no model downloads)

# Custom Configuration
lmem config --backend onnx|ollama|hash        # Set search embedding backend
lmem config --embedding-model <model>         # Set vector embedding model (e.g. bge-small)
lmem config --answer-model <model>            # Set chat/QA model (e.g. gpt-4o-mini, ollama:qwen2.5:3b)
lmem config --entity-extraction on|off        # Toggle entity extraction
lmem config --endpoint <url>                  # Set OpenAI-compatible answer endpoint URL
lmem config --model-api-key <key>             # Set API key for model service (--api-key is remote server auth)
lmem config reload                            # Reload settings directly from config.json
lmem config reset --yes                       # Reset config.json to defaults
lmem doctor                                   # Run diagnostic health check
```

### Example `~/.lightmem/config.json`
```json
{
  "backend": "onnx",
  "onnx_model": "bge-small",
  "embedding_model": "nomic-embed-text",
  "ollama_url": "http://localhost:11434",
  "reranker": "ollama:qwen2.5:3b",
  "entity_extraction": "on"
}
```

---

## 📎 Multimodal BLOB Vault

LightMem includes an isolated `0600` SQLite BLOB vault for securely storing binary files with SHA-256 integrity verification:

```bash
# Store images, diagrams, audio, or video
lmem remember "Architecture overview diagram" -f ./arch.png
lmem remember "Team standup voice note" -f ./standup.wav
lmem remember "Product demo" -f ./demo.mp4 -f ./specs.pdf

# Materialize and print absolute path(s) on disk
lmem inspect <MEMORY_ID> --path
lmem inspect <ID1> <ID2> --paths

# Open attachment in default OS viewer
lmem inspect <MEMORY_ID> --open
lmem recall "architecture" -m image -l 1 --open
lmem list --media document -l 5 --open

# Filter recall by media kind
lmem recall "diagram" --media image      # image | audio | video | document | code | archive | binary | any
```

---

## 🕸 Knowledge Graph & Multi-Hop Traversal

```bash
# Obsidian-style wikilinks automatically link related memories
lmem remember "API Gateway routes to [[Postgres Port]]"

# Explicit directional edges with custom relationship & weight
lmem link <SRC_ID> <DST_ID> -r "depends_on" -w 1.0
lmem unlink <SRC_ID> <DST_ID>

# Multi-hop graph traversal
lmem related <MEMORY_ID> --hops 2

# ASCII/Unicode terminal graph visualization
lmem graph --focus <MEMORY_ID> --hops 2
```

---

## 🎯 Extractive QA & Pinpoint Answers

`lmem answer` returns exact fact spans rather than generating verbose hallucinations:

```bash
# Exact entity match from memory index
lmem answer "what is my pincode"

# Local ONNX extractive QA (minilm-squad2 by default)
lmem answer "what port does postgresql use"

# Swappable LLM QA (Ollama, OpenAI, Gemini, Groq, etc.)
lmem answer "summarize deployment steps" -m ollama:qwen2.5:0.5b
```

---

## 📦 Single-File DB & Media Transfer Bundles

Transfer or backup complete memory vaults between machines in a single compressed archive without re-embedding:

```bash
# Export complete vault (.zip with DB, vector embeddings & all physical media)
lmem bundle export -o my-vault.zip

# Inspect bundle manifest and file counts without extracting
lmem bundle info my-vault.zip

# Restore on another machine
lmem bundle import my-vault.zip               # Replace mode
lmem bundle import my-vault.zip --merge       # Merge into existing memories
```

---

## 🌐 Remote Server & Multi-Device Sync

Run LightMem as a centralized memory backend for all your workstations and agent runners:

```bash
# Start server locally in foreground (pass --host 0.0.0.0 for LAN/remote access)
lmem serve --host 127.0.0.1 --port 8080 --api-key "secret-token"

# Run as background daemon
lmem serve -d --host 0.0.0.0 --port 8080 --api-key "secret-token"
lmem serve --status --json
lmem serve --stop

# Connect client CLI to remote instance
lmem remote http://my-server:8080 --api-key "secret-token"
lmem recall "project decisions"

# Revert to local mode
lmem local
```

---

## 📜 Command History & Audit Trail

LightMem automatically tracks executed CLI commands in an isolated local SQLite database (`~/.lightmem/history.db`), recording timestamps, execution status, duration, and arguments with credentials securely redacted:

```bash
# View recent command execution history
lmem history

# Search history for specific terms
lmem history "answer"

# Filter by execution status with limit
lmem history --status error -n 10
lmem history --status success

# Output structured JSON (ideal for agent automation)
lmem history -n 5 --json

# Clear history database
lmem history --clear
```

---

## Agent Skills Engine (`lmem skill`)

Store skill folders under `~/.lightmem/skills/` and retrieve matching skills from `~/.lightmem/skills.db` using Answer LLM keyword extraction (with automatic local fallback when offline) plus SQLite FTS5 matching — no vector embeddings required for skills:

```bash
# Add a skill folder (copies into ~/.lightmem/skills/ and extracts keywords)
lmem skill add ./my-skill
lmem skill add ./my-skill --link         # Symlink instead of copying
lmem skill sync                          # Incrementally index added, changed, or deleted skills

# Retrieve only matching skills for a prompt in clean Markdown
lmem skill search "deploy postgres backup" -l 3 --full --md
lmem skill get my-skill --md             # Read SKILL.md
lmem skill get my-skill -f scripts/run.py
lmem skill list --md                     # View indexed skills & extracted keywords
lmem skill remove my-skill --purge-files
lmem skill reindex                       # Re-extract keywords after switching answer models
```

---

## 🔌 Model Context Protocol (MCP) Server

LightMem natively implements the **Model Context Protocol (MCP)** (JSON-RPC 2.0 stdio) for direct integration into AI agent environments:

### Automatic One-Click Configuration
```bash
lmem connect --mcp              # Configures Claude Desktop, Cursor, and Antigravity
lmem connect antigravity --mcp  # Configure Antigravity only
lmem connect claude --mcp       # Configure Claude Desktop only
lmem connect cursor --mcp       # Configure Cursor only
```

### Manual Configuration (`~/.gemini/config/mcp_config.json` / `claude_desktop_config.json` / `.cursor/mcp.json`)
```json
{
  "mcpServers": {
    "lightmem": {
      "command": "lmem",
      "args": ["mcp"]
    }
  }
}
```

### Exposed MCP Tools
| Tool | Description |
| :--- | :--- |
| `context` | Show active user, agent, harness, memory scope, and database path. |
| `remember` | Store persistent facts, preferences, decisions, or architectural notes with tags and files. |
| `recall` | Hybrid semantic + keyword retrieval with category, tag, entity, session, media, and multi-hop filters. |
| `list` | Chronological paginated memory listing with category, tag, entity, session, sort, and status filters. |
| `inspect` | Deep inspection of memory record, attachments, and knowledge graph links by ID or title. |
| `update` | In-place update of memory content, title, category, tags, TTL, provenance, confidence, or attachments. |
| `answer` | Neural Extractive QA: returns precise answer spans with optional category, tag, entity, and session filters. |
| `link` | Connect two memories in the knowledge graph with custom relations and weights. |
| `unlink` | Remove directional link between two memories. |
| `links` | List incoming and outgoing relationship links for a memory. |
| `graph` | Retrieve full or focused knowledge graph nodes and edges. |
| `graph_related` | Multi-hop relationship traversal around a given memory node. |
| `tags` | List all distinct tags in the active vault and their memory counts. |
| `entities` | List extracted entities or query memories matching an entity. |
| `deduplicate` | Merge identical or near-duplicate active memories and rebuild merged index cards. |
| `autolink` | Automatically discover and link related memories via mentions, shared tags, and similarity. |
| `conflicts` | Detect and review contradictory or duplicate memories. |
| `observe` | Extract atomic candidate memories from text or transcripts, optionally saving directly. |
| `forget` | Soft-delete or permanently delete one or more memories safely. |
| `restore` | Recover a soft-deleted memory by ID, prefix, or title. |
| `clear` | Soft-delete all memories by default, or permanently wipe (`soft: false` / `hard: true`, `yes: true`). |
| `export` | Export vault memories (optionally filtered) to lossless JSON backup or OKF Markdown. |
| `import` | Import memories from JSON, JSONL, Markdown/OKF file or directory. |
| `bundle_export` | Export database and media attachments into a compressed `.zip` transfer bundle. |
| `bundle_import` | Import a `.zip`/`.lmbundle` transfer bundle. |
| `bundle_info` | Inspect a transfer bundle manifest without unpacking. |
| `history` | Inspect recent CLI command execution history. |
| `config` | View or adjust active settings, models, entity extraction, and presets. |
| `stats` | Inspect total memory count, vector distribution, and vault disk footprint. |
| `skill_search` | Match user prompts against indexed skill folders (`~/.lightmem/skills.db`). |
| `skill_read` | Read a skill's `SKILL.md` or an extra script/doc file inside the skill folder. |
| `skill_list` | List indexed skills and extracted keyword metadata. |
| `skill_add` | Add and index a skill folder into `~/.lightmem/skills/`. |
| `skill_sync` | Incrementally sync added, modified, or deleted skill folders. |
| `skill_remove` | Remove a skill from `skills.db` (and optionally purge its folder). |

---

## 📋 Memory Categories Reference

| Category | When to Use | Recommended Confidence | Typical Provenance |
| :--- | :--- | :--- | :--- |
| `fact` | Verified system facts, ports, URLs, personal/identity details | `0.90 - 1.00` | `validated` / `explicit_statement` |
| `decision` | Architectural choices, stack selections, design trade-offs | `0.90 - 1.00` | `explicit_statement` |
| `instruction` | Standing user rules, coding conventions, mandatory constraints | `0.95 - 1.00` | `explicit_statement` |
| `preference` | User workflow, UI/UX, editor, or communication preferences | `0.85 - 1.00` | `explicit_statement` |
| `learning` | Post-debugging insights, workarounds, root causes | `0.85 - 0.95` | `validated` / `corrected` |
| `goal` | Project milestones, OKRs, long-term targets | `0.85 - 1.00` | `explicit_statement` |
| `commitment` | Action items, TODOs, deliverables | `0.90 - 1.00` | `explicit_statement` |
| `artifact` | File paths, schemas, build outputs | `0.90 - 1.00` | `validated` |
| `event` | Incidents, deployments, migrations | `0.85 - 0.95` | `validated` |
| `relationship` | Ownership, team mapping, service dependencies | `0.85 - 0.95` | `explicit_statement` |
| `observation` | Patterns, behavioral signals, recurring observed context | `0.85 - 0.95` | `observed` |
| `error` | Crash signatures, stack traces, regression postmortems | `0.90 - 1.00` | `validated` / `corrected` |
| `context` | Current workspace state, active branch, session notes | `0.80 - 0.95` | `validated` |
| `password` | Credentials, DSNs with embedded auth, secret references | `0.95 - 1.00` | `explicit_statement` |

---

## ⌖ Development & Testing

```bash
# Fast offline test suite
LIGHTMEM_QA_DISABLE=1 cargo test --locked

# Full test suite (including live ONNX QA inference)
cargo test --locked

# Strict formatting & clippy lint checks
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings

# Python SDK tests
python3 -m unittest discover -s python/tests -v
```

---

## 📄 License

LightMem is open source and released under the [MIT License](LICENSE).
