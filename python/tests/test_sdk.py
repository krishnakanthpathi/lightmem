"""
Comprehensive Functionality & Integrity test suite for the lmem Python SDK.
Uses an isolated temporary database and local workspace binary to verify all operations.
"""
import os
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
PYTHON_SRC = REPO_ROOT / "python" / "src"
if str(PYTHON_SRC) not in sys.path:
    sys.path.insert(0, str(PYTHON_SRC))

DEBUG_BIN = REPO_ROOT / "target" / "debug" / ("lmem.exe" if os.name == "nt" else "lmem")
RELEASE_BIN = REPO_ROOT / "target" / "release" / ("lmem.exe" if os.name == "nt" else "lmem")
if "LMEM_BINARY_PATH" not in os.environ:
    if DEBUG_BIN.is_file():
        os.environ["LMEM_BINARY_PATH"] = str(DEBUG_BIN)
    elif RELEASE_BIN.is_file():
        os.environ["LMEM_BINARY_PATH"] = str(RELEASE_BIN)

import lmem
import lightmem
from lmem.binary import _is_native_binary


class TestLightMemSDK(unittest.TestCase):
    def setUp(self):
        self.temp_dir = tempfile.TemporaryDirectory()
        self.db_path = Path(self.temp_dir.name) / "test_vault.db"
        self.client = lmem.LightMem(db_path=self.db_path)

    def tearDown(self):
        self.temp_dir.cleanup()

    def test_package_exports(self):
        self.assertEqual(lmem.__version__, "0.14.1")
        self.assertEqual(lightmem.__version__, "0.14.1")
        self.assertTrue(callable(lmem.LightMem))
        self.assertTrue(callable(lightmem.LightMem))
        self.assertTrue(Path(self.client.binary_path).is_file())

    def test_stats_empty(self):
        stats = self.client.stats()
        self.assertEqual(stats.total_memories, 0)
        self.assertEqual(stats.active_memories, 0)

    def test_remember_get_and_list(self):
        # 1. Remember
        mem = self.client.remember(
            content="Redis sentinel cluster runs on port 26379",
            category="fact",
            title="Redis Sentinel Port",
            tags=["redis", "cache", "sentinel"],
            confidence=0.95,
            provenance="observed",
        )
        self.assertIsNotNone(mem.id)
        self.assertEqual(mem.category, "fact")
        self.assertEqual(mem.title, "Redis Sentinel Port")
        self.assertEqual(mem.provenance, "observed")
        self.assertIn("redis", mem.tags)

        # 2. Get
        fetched = self.client.get(mem.id)
        self.assertIsNotNone(fetched)
        self.assertEqual(fetched.id, mem.id)
        self.assertEqual(fetched.content, mem.content)
        self.assertEqual(fetched.provenance, "observed")

        # 3. List
        paginated = self.client.list(limit=10)
        self.assertEqual(len(paginated), 1)
        self.assertEqual(paginated.total, 1)
        self.assertEqual(paginated[0].id, mem.id)
        self.assertEqual(paginated[0].provenance, "observed")
        self.assertEqual(paginated.items[0].id, mem.id)

    def test_recall_and_answer(self):
        self.client.remember(
            content="PostgreSQL primary database operates on port 5432",
            category="fact",
            tags=["postgres", "database"],
        )
        self.client.remember(
            content="Redis caching server operates on port 6379",
            category="fact",
            tags=["redis", "cache"],
        )

        # Recall
        results = self.client.recall("postgres", limit=5)
        self.assertGreaterEqual(len(results), 1)
        self.assertIn("5432", results[0].memory.content)
        self.assertGreater(results[0].score, 0.0)

        # Answer
        ans = self.client.answer("What port does PostgreSQL operate on?", reranker="top1")
        self.assertIsNotNone(ans.answer)
        self.assertIn("5432", ans.answer)
        self.assertIsNotNone(ans.evidence)

    def test_linking_and_graph(self):
        m1 = self.client.remember(content="Auth Service runs on port 8000")
        m2 = self.client.remember(content="User DB Postgres runs on port 5432")

        # Link
        src_id, dst_id = self.client.link(m1.id, m2.id, relation="depends_on")
        self.assertTrue(src_id)
        self.assertTrue(dst_id)

        # Related
        related = self.client.related(m1.id, hops=1)
        self.assertEqual(len(related), 1)
        self.assertEqual(related[0].memory.id, m2.id)

        # Graph & Autolink
        graph = self.client.graph()
        self.assertIn("nodes", graph)
        self.assertIn("edges", graph)
        self.assertEqual(len(graph["nodes"]), 2)
        self.assertEqual(len(graph["edges"]), 1)

        autolink_res = self.client.autolink(min_similarity=0.75)
        self.assertIn("total_nodes", autolink_res)

        # Unlink
        unlinked = self.client.unlink(m1.id, m2.id, relation="depends_on")
        self.assertTrue(unlinked)

    def test_inspect_and_deduplicate(self):
        m1 = self.client.remember(content="Unique microservice endpoint", title="Microservice A")
        m2 = self.client.remember(content="Service dependency node", title="Service B")
        self.client.link(m1.id, m2.id, relation="calls")

        # Inspect
        inspection = self.client.inspect(m1.id)
        self.assertIsNotNone(inspection)
        self.assertEqual(inspection.memory.id, m1.id)
        self.assertEqual(len(inspection.links), 1)
        self.assertEqual(inspection.links[0]["relation"], "calls")

        # Deduplicate on clean vault
        merged = self.client.deduplicate()
        self.assertEqual(merged, 0)

    def test_forget_and_deduplicate(self):
        m = self.client.remember(content="Temporary staging token is secret123")
        self.assertEqual(self.client.stats().total_memories, 1)

        # Forget
        forgotten = self.client.forget(m.id, hard=True)
        self.assertTrue(forgotten)
        self.assertEqual(self.client.stats().total_memories, 0)

    def test_observe_conversational_ingestion(self):
        chat = "User: I prefer dark mode and JetBrains Mono.\nAssistant: Noted!"

        # 1. Dry run returns ObservedCandidate instances without saving
        candidates = self.client.observe(chat, dry_run=True, reranker="top1")
        self.assertGreaterEqual(len(candidates), 1)
        self.assertIsInstance(candidates[0], lmem.ObservedCandidate)
        self.assertIn("dark mode", candidates[0].content.lower())
        self.assertEqual(self.client.stats().total_memories, 0)

        # 2. Persisting with yes=True returns saved Memory instances
        saved = self.client.observe(chat, yes=True, reranker="top1")
        self.assertGreaterEqual(len(saved), 1)
        self.assertIsInstance(saved[0], lmem.Memory)
        self.assertEqual(saved[0].provenance, "observed")
        self.assertEqual(self.client.stats().total_memories, len(saved))

    def test_attachments_and_paths(self):
        import struct

        png_path = Path(self.temp_dir.name) / "diagram.png"
        png_bytes = (
            b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"
            + struct.pack(">II", 320, 240)
            + b"\x08\x06\x00\x00\x00"
            + b"X" * 32
        )
        png_path.write_bytes(png_bytes)

        # 1. File-only remember via SDK
        mem = self.client.remember(files=[png_path], tags=["diagram", "ui"])
        self.assertEqual(mem.provenance, "attachment_metadata")
        self.assertEqual(len(mem.attachments), 1)
        self.assertEqual(mem.attachments[0].filename, "diagram.png")
        self.assertEqual(mem.attachments[0].media_type, "image")
        self.assertEqual(mem.attachments[0].media_kind, "image")
        self.assertEqual(mem.attachments[0].dimensions, "320x240")

        # Verify stats() schema fields (vector_count, categories, storage_size_bytes, db_path)
        st = self.client.stats()
        self.assertEqual(st.total_memories, 1)
        self.assertEqual(st.vector_count, 1)
        self.assertEqual(st.total_vectors, 1)
        self.assertEqual(st.categories.get("artifact"), 1)
        self.assertGreater(st.storage_size_bytes, 0)
        self.assertTrue(st.db_path.endswith("test_vault.db"))

        # 2. Inspect with path=True returns materialized path list
        paths = self.client.inspect(mem.id, path=True)
        self.assertEqual(len(paths), 1)
        self.assertTrue(Path(paths[0]).exists())
        self.assertEqual(Path(paths[0]).read_bytes(), png_bytes)

        # 3. Recall with media filter and path=True
        rec_paths = self.client.recall("diagram", media="image", path=True)
        self.assertEqual(len(rec_paths), 1)
        self.assertEqual(Path(rec_paths[0]).read_bytes(), png_bytes)

        # 4. List with media filter and path=True
        list_paths = self.client.list(media="image", path=True)
        self.assertEqual(len(list_paths), 1)

    def test_func_connect_and_conflicts(self):
        skill_dir = Path(self.temp_dir.name) / "custom_skill"
        deployed = self.client.connect(path=str(skill_dir))
        self.assertEqual(len(deployed), 1)
        self.assertTrue((skill_dir / "lightmem" / "SKILL.md").is_file())

        conflicts = self.client.conflicts(min_similarity=0.8, reranker="top1")
        self.assertIsInstance(conflicts, list)

    def test_integrity_binary_validation_and_error_handling(self):
        # 1. _is_native_binary must reject shell scripts starting with #!
        fake_script = Path(self.temp_dir.name) / "fake_lmem.sh"
        fake_script.write_bytes(b"#!/bin/sh\necho 'fake'\n")
        fake_script.chmod(0o755)
        self.assertFalse(_is_native_binary(fake_script))
        self.assertTrue(_is_native_binary(self.client.binary_path))

        # 2. Blank remember without files raises RuntimeError
        with self.assertRaises(RuntimeError):
            self.client.remember(content="   ")

        # 3. Invalid confidence raises RuntimeError
        with self.assertRaises(RuntimeError):
            self.client.remember(content="Valid text", confidence=2.5)

        # 4. Missing ID returns None on get/inspect and [] on inspect(path=True)
        self.assertIsNone(self.client.get("nonexistent-id-0000"))
        self.assertIsNone(self.client.inspect("nonexistent-id-0000"))
        self.assertEqual(self.client.inspect("nonexistent-id-0000", path=True), [])

    def test_bundle_export_import_and_info(self):
        # 1. Create a memory with file attachment
        media_file = Path(self.temp_dir.name) / "sample_video.mp4"
        media_file.write_bytes(b"\x00\x00\x00\x14ftypisom\x00\x00\x02\x00isom\x00\x00\x00\x08moov\x00\x00\x00\x10mdatHELLO_VIDEO")
        self.client.remember("Memory with video", files=[str(media_file)])

        # 2. Export bundle
        bundle_file = Path(self.temp_dir.name) / "transfer.zip"
        res = self.client.bundle_export(bundle_file)
        self.assertEqual(res["status"], "ok")
        self.assertTrue(bundle_file.is_file())

        # 3. Info
        info = self.client.bundle_info(bundle_file)
        self.assertEqual(info["format"], "lightmem-bundle-v1")
        self.assertEqual(info["stats"]["total_memories"], 1)
        self.assertEqual(info["stats"]["total_attachments"], 1)

        # 4. Restore into fresh client
        fresh_db = Path(self.temp_dir.name) / "restored_vault.db"
        fresh_client = lmem.LightMem(db_path=fresh_db)
        import_res = fresh_client.bundle_import(bundle_file)
        self.assertEqual(import_res["mode"], "restore")
        self.assertEqual(import_res["memories_imported"], 1)

        # Verify memory exists
        mem = fresh_client.recall("video")
        self.assertTrue(len(mem) >= 1)

    def test_vault_status(self):
        vstatus = self.client.vault_status()
        self.assertIn("default_vault", vstatus)
        self.assertIn("connections", vstatus)
        self.assertIsInstance(vstatus["connections"], list)
        self.assertEqual(Path(vstatus["default_vault"]["db_path"]).resolve(), self.db_path.resolve())
        self.assertEqual(vstatus["default_vault"]["active_memories"], 0)

        self.client.remember("Vault telemetry check", category="fact")
        updated = self.client.vault_status()
        self.assertEqual(updated["default_vault"]["db_exists"], True)
        self.assertEqual(updated["default_vault"]["active_memories"], 1)

    def test_v0110_update_filters_export_config_history_and_identity(self):
        import json
        import os
        from unittest import mock

        cfg_dir = Path(self.temp_dir.name) / "isolated_cfg"
        cfg_dir.mkdir(parents=True, exist_ok=True)

        with mock.patch.dict(os.environ, {"LIGHTMEM_CONFIG_DIR": str(cfg_dir)}):
            self.client.config(preset="demo", yes=True)
            m1 = self.client.remember(
                "Primary DB port is 5432",
                category="fact",
                title="Primary DB",
                tags=["db", "postgres"],
                confidence=0.80,
                session="sess-alpha",
            )
            m2 = self.client.remember(
                "Secondary replica port is 5433",
                category="fact",
                title="Replica DB",
                tags=["db", "replica"],
                confidence=0.95,
                session="sess-beta",
            )

            # In-place update (add/remove tags, confidence, ttl/clear_ttl, provenance)
            insp = self.client.update(
                m1.id,
                title="Primary DB v2",
                add_tags=["critical"],
                remove_tags=["postgres"],
                confidence=0.99,
                ttl="24h",
                provenance="validated",
            )
            self.assertEqual(insp.memory.title, "Primary DB v2")
            self.assertIn("critical", insp.memory.tags)
            self.assertNotIn("postgres", insp.memory.tags)
            self.assertIsNotNone(insp.memory.expired_at)

            insp_cleared = self.client.update(m1.id, clear_ttl=True)
            self.assertIsNone(insp_cleared.memory.expired_at)

            # Link + links() inspection
            self.client.link(m1.id, m2.id, relation="replicates_to", weight=1.0)
            links = self.client.links(m1.id)
            self.assertEqual(len(links), 1)
            self.assertEqual(links[0]["relation"], "replicates_to")

            # Tags, entities, list sort & session filters, recall & answer filters
            tags = self.client.tags("crit")
            self.assertTrue(any(t["tag"] == "critical" for t in tags))
            self.assertIsInstance(self.client.entities(), list)

            listed_beta = self.client.list(session="sess-beta", tag="replica", sort="confidence")
            self.assertEqual([x.id for x in listed_beta.items], [m2.id])

            sorted_all = self.client.list(status="all", sort="confidence")
            self.assertGreaterEqual(sorted_all.items[0].confidence, sorted_all.items[-1].confidence)

            recalled_alpha = self.client.recall("DB port", session="sess-alpha", tag=["db", "critical"])
            self.assertEqual([x.memory.id for x in recalled_alpha], [m1.id])

            ans = self.client.answer("Which port?", session="sess-beta", reranker="top1")
            self.assertIn(m2.id, [ans.selected_memory.id] if ans.selected_memory else [])

            # Export & import_file round-trip + clear & restore
            out_json = Path(self.temp_dir.name) / "filtered.json"
            exp = self.client.export(output=out_json, fmt="json", tags=["critical"], session="sess-alpha")
            self.assertTrue(out_json.is_file())
            self.assertEqual(exp["status"], "ok")
            exported_payload = json.loads(out_json.read_text(encoding="utf-8"))
            self.assertEqual(len(exported_payload["memories"]), 1)
            self.assertEqual(exported_payload["memories"][0]["id"], m1.id)

            self.client.forget(m1.id)
            restored = self.client.restore(m1.id)
            self.assertEqual(restored.memory.status, "active")

            cleared = self.client.clear(soft=True, yes=True)
            self.assertFalse(cleared["hard_deleted"])
            self.assertEqual(cleared["removed"], 2)
            self.assertEqual(self.client.list(status="active").total, 0)
            self.assertEqual(self.client.list(status="all").total, 2)

            # New SDK helpers: default safe clear(), delete(tags=...), backup(), list_backups(), restore_backup()
            self.client.restore(m1.id)
            self.client.restore(m2.id)
            tag_del = self.client.delete(tags=["replica"], yes=True)
            self.assertEqual(tag_del["deleted"], 1)
            self.assertFalse(tag_del["hard_deleted"])
            self.assertEqual(self.client.list(status="active").total, 1)

            bkp = self.client.backup()
            self.assertTrue(Path(bkp["path"]).is_file())
            listed_bkps = self.client.list_backups()
            self.assertGreaterEqual(listed_bkps["count"], 1)

            default_clear = self.client.clear(yes=True)
            self.assertFalse(default_clear["hard_deleted"])
            self.assertEqual(self.client.list(status="active").total, 0)

            hard_clear = self.client.clear(hard=True, yes=True)
            self.assertTrue(hard_clear["hard_deleted"])
            self.assertTrue(Path(hard_clear["backup_path"]).is_file())
            self.assertEqual(self.client.list(status="all").total, 0)

            self.client.restore_backup(latest=True, yes=True)
            self.assertEqual(self.client.list(status="all").total, 2)

            with self.assertRaises(RuntimeError):
                self.client.import_file(out_json)
            imp = self.client.import_file(out_json, replace=True)
            self.assertGreaterEqual(imp.get("imported", 0) + imp.get("updated", 0) + imp.get("skipped", 0), 1)

            # Config get/set, doctor, model, history
            self.client.config(set_key="entity_extraction", set_value="on")
            got = self.client.config(get="entity_extraction")
            self.assertEqual(got["value"], "on")
            self.client.config(set_key="entity_extraction", set_value="off")

            doc = self.client.doctor()
            self.assertIsInstance(doc, dict)
            mod = self.client.model()
            self.assertIsInstance(mod, dict)
            hist = self.client.history(limit=5)
            self.assertIsInstance(hist, list)

            # Identity CRUD: add, update_connection, remove_*
            self.client.register_user("u_sdk", name="SDK User")
            self.client.register_agent("a_sdk", user_id="u_sdk")
            self.client.register_harness("h_sdk", name="SDK Harness")
            self.client.register_connection(
                "c_sdk",
                user_id="u_sdk",
                agent_id="a_sdk",
                harness_id="h_sdk",
                project_id="proj_a",
                scope="project",
            )
            upd_conn = self.client.update_connection("c_sdk", scope="agent", project_id="proj_b")
            self.assertEqual(upd_conn["scope"], "agent")
            self.assertEqual(upd_conn["project_id"], "proj_b")
            self.assertTrue(self.client.remove_connection("c_sdk")["removed"])
            self.assertTrue(self.client.remove_agent("a_sdk")["removed"])
            self.assertTrue(self.client.remove_harness("h_sdk")["removed"])
            self.assertTrue(self.client.remove_user("u_sdk")["removed"])


if __name__ == "__main__":
    unittest.main()
