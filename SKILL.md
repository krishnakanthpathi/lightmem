---
name: lightmem
description: Local persistent memory and skill store using the `lmem` CLI with `--md` Markdown output. Use when saving, searching, linking, or updating durable facts, files, or agent skills across sessions.
---

# LightMem (`lmem`)

Persistent local memory (`~/.lightmem/memories.db`) and keyword-indexed skill store (`~/.lightmem/skills.db`).
Always pass `--md` when reading outputs so memories, links, and graph structure stay compact and clean.

## Quick Rules

- Ask the user before running `lmem remember`, `lmem update`, `lmem delete`, `lmem clear`, or `lmem observe --yes`.
- Save atomic, self-contained facts (one fact per memory, 1 to 3 sentences).
- Link related concepts explicitly instead of dumping everything into one note.

## Core Memory Flow

```bash
# 1. Check active vault context
lmem context --md

# 2. Search existing memories or ask a direct question
lmem recall "database architecture decisions" --md
lmem recall "auth config" -t decision --tag security -l 5 --md
lmem answer "Which database did we pick?" --md

# 3. Inspect or browse paginated lists
lmem list -l 20 --md
lmem inspect <id> --md

# 4. Save, update, or remove (only after user confirmation)
lmem remember "We use SQLite WAL with FTS5 for local storage." -t decision --tags db,sqlite --md
lmem remember "API diagram" -f ./diagram.png -t artifact --md
lmem update <id> -c "Updated note" --add-tag verified --md
lmem delete <id> --yes --md
```

Categories (`-t`): `fact`, `decision`, `instruction`, `preference`, `learning`, `goal`, `commitment`, `artifact`, `event`, `relationship`, `observation`, `error`, `context`.

## Graph & Links

Link memories with `[[wikilinks]]` inside content or explicit weighted edges:

```bash
lmem link <source-id> <target-id> -r depends_on --md
lmem links <id> --md
lmem related <id> --hops 2 --md
lmem graph --focus <id> --hops 2 --md
lmem unlink <source-id> <target-id> --md
```

Check contradictions or duplicates:

```bash
lmem conflicts --md
lmem deduplicate --md
```

## Observe & Export

```bash
# Extract candidate facts from text (dry-run first)
lmem observe ./notes.txt --dry-run --md

# Export or import vaults
lmem export -o backup.md
lmem bundle export -o vault.zip
lmem bundle import vault.zip --merge --md
```

## Agent Skills (`lmem skill`)

Store skill folders in `~/.lightmem/skills/`. LightMem extracts important keywords using the Answer LLM (or a local fallback when offline) and matches them via FTS5.

```bash
lmem skill add ./my-skill --md
lmem skill sync --md
lmem skill search "deploy postgres backup" -l 3 --full --md
lmem skill get my-skill --md
lmem skill get my-skill -f scripts/run.py
lmem skill list --md
lmem skill remove my-skill --purge-files --md
```
