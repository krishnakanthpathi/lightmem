# ❖ Deleting, Clearing & Backup Guide (`lmem delete`, `lmem clear`, `lmem backup`, `lmem restore`)

Command-driven reference for soft-deleting, restoring, backing up, and permanently wiping memory records in LightMem.

---

## 1. Syntax

```bash
# Soft-delete (default) or permanently delete memories (aliases: forget, rm, del)
lmem delete [OPTIONS] [ID]...

# Soft-delete all memories by default, or permanently wipe with --hard (aliases: purge, reset)
lmem clear [OPTIONS]

# Create, list, or restore full portable vault backups (.zip)
lmem backup [OPTIONS]
lmem restore [OPTIONS] [TERM]
```

---

## 2. Soft-Deleting (Default Safe Behavior)

Omitting `--hard` marks the record as `expired` while keeping historical data and full-vault restoration available.

```bash
# Soft-delete by 8-character prefix, full UUID, or unique exact title
lmem delete 591b9c0f
lmem rm 591b9c0f-67f9-450a-b4f9-07daf1c20dae

# Soft-delete multiple memories in one call
lmem delete 591b9c0f abc9c38e

# Soft-delete by tag or category
lmem delete --tag temp --yes
lmem delete -t task --yes
```
* **Soft-Delete**: Sets `status = 'expired'` and stamps `expired_at` timestamp (idempotent if already soft-deleted).
* Excluded from default `recall` and `list` results.
* Easily recovered using `lmem restore <ID_OR_TITLE>`.

---

## 3. Hard Permanent Deletion (`--hard`)

Permanently removes SQLite row(s), vector index blobs, FTS5 tokens, graph links, and unreferenced materialized media files.

```bash
lmem delete 591b9c0f --hard
```
* Irreversible operation for individual records.

---

## 4. Deleting All Memories (`lmem delete --all`)

### Soft-Delete All Active Memories
```bash
lmem delete --all --yes
```
* Marks all active memories as expired (`status = 'expired'`).

### Permanently Delete All Memories
```bash
lmem delete --all --hard --yes
```
* Automatically saves a portable ZIP safety backup to `<vault_dir>/backups/` before wiping non-empty vaults (skip with `--no-backup`).
* Permanently wipes all memories, vectors, attachments, and links, then removes DB files cleanly.

---

## 5. Clearing the Vault (`lmem clear`)

### Safe Default: Soft-Delete All (`lmem clear`)
```bash
# Soft-delete all active memories (recoverable with lmem restore <ID>)
lmem clear --yes

# Alternative aliases
lmem purge --yes
lmem reset --yes
```

### Permanent Database Wipe (`--hard`)
```bash
lmem clear --hard --yes
```
* Automatically creates a safety backup in `<vault_dir>/backups/` before wiping non-empty vaults (pass `--no-backup` to skip).
* Removes SQLite database files and materialized attachment directory.

---

## 6. Easy Backups & Restoration (`lmem backup` & `lmem restore`)

```bash
# Create timestamped backup in <vault_dir>/backups/
lmem backup

# List available backups (newest first)
lmem backup --list

# Restore a soft-deleted memory (or clear a future TTL)
lmem restore 591b9c0f

# Restore the most recent full-vault backup
lmem restore --latest --yes
lmem backup restore --latest --merge
```

---

## 7. Multi-Vault & Custom Database Support

All deletion, clear, backup, and restore commands support connection scoping and custom databases.

```bash
# Delete memory inside a named connection vault
lmem --connection agy delete 4156db6c

# Soft-delete across global vault (~/.lightmem/memories.db)
lmem -g clear --yes

# Back up a custom database file
lmem --db /path/to/vault.db backup
```

---

## 8. Machine-Readable JSON Output (`--json`)

### Clear JSON Output (`lmem clear --hard --yes --json`)
```bash
lmem clear --hard --yes --json
```

JSON Response Payload:
```json
{
  "attachments_purged": true,
  "backup_path": "/Users/user/.lightmem/backups/lightmem_backup_20261201_140000_123.zip",
  "database": "/Users/user/.lightmem/memories.db",
  "hard_deleted": true,
  "removed": 8
}
```

---

## 9. Python SDK Support (`lmem`)

```python
from lmem import LightMem

lm = LightMem()

# 1. Soft-delete single memory (or filter by tag/category)
lm.delete("591b9c0f")
lm.delete(tags=["temp"], yes=True)

# 2. Hard permanent delete of single memory
lm.delete("591b9c0f", hard=True)

# 3. Soft-delete all active memories (safe default)
lm.clear(yes=True)

# 4. Permanently wipe database (use soft=False or hard=True)
lm.clear(hard=True, yes=True)

# 5. Backups
zip_path = lm.backup()
backups = lm.list_backups()
lm.restore_backup(latest=True, merge=True)
```
