"""Regression tests for database fail-closed reads, schema validation, and Redis durability."""

import asyncio
import collections
import contextlib
import copy
import enum
import functools
import hashlib
import json
import logging
import os
import re
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock, patch

import orjson

from test_runtime_performance import is_serializable, load_definition


class FakePipeline:
    def __init__(self, redis_client):
        self._redis = redis_client
        self._ops = []

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, tb):
        return False

    def set(self, key, value):
        self._ops.append(("set", key, value))
        return self

    def execute(self):
        self._redis.execute_calls += 1
        if self._redis.execute_errors:
            err = self._redis.execute_errors.pop(0)
            if err is not None:
                raise err
        for op, key, value in self._ops:
            if op == "set":
                self._redis.store[key] = (
                    value.encode("utf-8") if isinstance(value, str) else value
                )
        return [True] * len(self._ops)


class FakeRedis:
    def __init__(self, initial=None, *, get_error=None, execute_errors=None):
        self.store = dict(initial or {})
        self.get_error = get_error
        self.execute_errors = list(execute_errors or [])
        self.pipeline_calls = 0
        self.execute_calls = 0

    def get(self, key):
        if self.get_error is not None:
            raise self.get_error
        return self.store.get(key)

    def pipeline(self):
        self.pipeline_calls += 1
        return FakePipeline(self)


def _load_secret_helpers():
    import base64
    import html
    from urllib.parse import quote

    ns = {"base64": base64, "html": html, "quote": quote, "re": re}
    for name in (
        "_secrets",
        "_secrets_sorted",
        "_SECRET_NAMES_PATTERN",
        "_secret_names",
        "_SECRET_RAW_SUBSTRINGS",
        "_JSON_ASCII_LETTER_ESCAPE_RE",
        "key_name_is_secret",
        "raw_json_may_contain_secrets",
        "register_secret",
        "register_secrets",
    ):
        load_definition("heroku/_internal.py", name, ns)
    return ns


def make_database_factory(extra_namespace=None):
    atomic_write_text = load_definition(
        "heroku/main.py",
        "_atomic_write_text",
        {"os": os, "Path": Path, "tempfile": tempfile},
    )
    run_sync = load_definition(
        "heroku/utils/other.py",
        "run_sync",
        {"asyncio": asyncio, "functools": functools},
    )
    secret_ns = _load_secret_helpers()
    logger = Mock()
    namespace = {
        "asyncio": asyncio,
        "collections": collections,
        "contextlib": contextlib,
        "copy": copy,
        "hashlib": hashlib,
        "json": json,
        "logging": logging,
        "orjson": orjson,
        "os": os,
        "re": re,
        "sqlite3": sqlite3,
        "stat": stat,
        "threading": threading,
        "time": time,
        "Path": Path,
        "logger": logger,
        "main": SimpleNamespace(_atomic_write_text=atomic_write_text),
        "utils": SimpleNamespace(
            is_serializable=is_serializable,
            run_sync=run_sync,
        ),
        "key_name_is_secret": secret_ns["key_name_is_secret"],
        "raw_json_may_contain_secrets": secret_ns["raw_json_may_contain_secrets"],
        "register_exit_flusher": Mock(),
        "register_secrets": Mock(),
        "register_secret_if_named": Mock(),
    }
    if extra_namespace:
        namespace.update(extra_namespace)
    for name in ("PointerList", "PointerDict"):
        load_definition("heroku/pointers.py", name, namespace)
    database_cls = load_definition("heroku/database.py", "Database", namespace)
    return database_cls, namespace, logger


def read_sqlite_kv(path: Path) -> dict:
    conn = sqlite3.connect(str(path))
    try:
        result: dict = {}
        has_owners = (
            conn.execute(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='owners'"
            ).fetchone()
            is not None
        )
        if has_owners:
            for (owner,) in conn.execute("SELECT owner FROM owners").fetchall():
                result.setdefault(owner, {})
        rows = conn.execute("SELECT owner, key, value FROM kv").fetchall()
    finally:
        conn.close()
    for owner, key, raw_value in rows:
        result.setdefault(owner, {})[key] = orjson.loads(raw_value)
    return result


class LocalDatabaseDurabilityTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.tmpdir = Path(tempfile.mkdtemp(prefix="ratko-db-durability-"))
        self.addCleanup(shutil.rmtree, self.tmpdir, True)
        self.db_cls, self.ns, self.logger = make_database_factory()

    def make_db(self, tg_id=42):
        db = self.db_cls(SimpleNamespace(tg_id=tg_id))
        db._db_file = self.tmpdir / f"config-{tg_id}.db"
        self.addCleanup(db.close)
        return db

    async def test_numeric_collisions_do_not_replace_stored_values(self):
        db = self.make_db()
        db.set(1, "k", "first")
        db.set("module", "-2", "second")
        db.set("module", "01", "leading zero")
        db.set("module", 1, "integer")
        self.assertTrue(db.save())
        with self.assertRaises(ValueError):
            db.set("1", "k", "other")
        with self.assertRaises(ValueError):
            db.set("module", -2, "other")
        db["module"][-2] = "direct edit"
        self.assertFalse(db.save())
        self.assertEqual(read_sqlite_kv(db._db_file)["module"]["-2"], "second")
        self.assertEqual(read_sqlite_kv(db._db_file)["module"]["01"], "leading zero")

    async def test_numeric_key_collision_persists_unrelated_modules_on_save_and_flush_pending(self):
        db = self.make_db()
        db.set("module", "-2", "second")
        db.set("module", "01", "leading zero")
        self.assertTrue(db.save())

        # Direct dict mutation introduces a numeric key collision inside "module"
        db["module"][-2] = "direct edit"
        db.set("OtherMod", "k", "saved")
        db.set("Updater", "selfupdatemsg", "1:2")

        self.assertFalse(db.save())
        self.assertTrue(db._full_sync_needed)
        saved = read_sqlite_kv(db._db_file)
        self.assertEqual(saved["module"]["-2"], "second")
        self.assertEqual(saved["module"]["01"], "leading zero")
        self.assertEqual(saved["OtherMod"]["k"], "saved")
        self.assertEqual(saved["Updater"]["selfupdatemsg"], "1:2")

        # Subsequent updates + shutdown _flush_pending() still persist unrelated modules
        # and non-colliding siblings without overwriting the colliding key.
        db.set("OtherMod", "k", "saved-before-restart")
        db.set("Updater", "selfupdatemsg", "3:4")
        db["module"]["01"] = "updated-sibling"
        db._flush_pending()

        saved_after_flush = read_sqlite_kv(db._db_file)
        self.assertEqual(saved_after_flush["module"]["-2"], "second")
        self.assertEqual(saved_after_flush["module"]["01"], "updated-sibling")
        self.assertEqual(saved_after_flush["OtherMod"]["k"], "saved-before-restart")
        self.assertEqual(saved_after_flush["Updater"]["selfupdatemsg"], "3:4")

        # Once the collision is cleared, normal full sync succeeds again.
        del db["module"][-2]
        self.assertTrue(db.save())
        self.assertFalse(db._full_sync_needed)

    async def test_owner_collision_preserves_saved_owner_and_persists_other_modules(self):
        db = self.make_db()
        db.set(1, "k", "first")
        self.assertTrue(db.save())

        db["1"] = {"k": "hijacked", "extra": 99}
        db.set("OtherMod", "ok", True)
        self.assertFalse(db.save())
        self.assertTrue(db._full_sync_needed)

        saved = read_sqlite_kv(db._db_file)
        self.assertEqual(saved["1"], {"k": "first"})
        self.assertEqual(saved["OtherMod"], {"ok": True})

    def test_check_numeric_key_handles_int_subclasses_and_ignores_bool(self):
        class CustomInt(int):
            pass

        with self.assertRaises(ValueError):
            self.db_cls._check_numeric_key({"5": "v"}, CustomInt(5))
        with self.assertRaises(ValueError):
            self.db_cls._check_numeric_key({CustomInt(5): "v"}, "5")
        # Bool keys in a mapping must not falsely reject string "0"/"1",
        # and bool keys themselves are excluded from numeric collision checks.
        self.db_cls._check_numeric_key({True: "v", False: "v"}, "1")
        self.db_cls._check_numeric_key({True: "v", False: "v"}, "0")
        self.db_cls._check_numeric_key({"1": "v", "0": "v"}, True)
        self.db_cls._check_numeric_key({"1": "v", "0": "v"}, False)

    async def test_force_save_is_strictly_all_or_nothing_on_numeric_collision(self):
        db = self.make_db()
        db.set("Keep", "v", "old")
        db.set("Broken", "-2", "saved")
        self.assertTrue(db.save())
        prev_saved_cells = dict(db._saved_cells)
        prev_saved_owners = set(db._saved_owners)

        db["Broken"][-2] = "collision"
        db["Keep"]["v"] = "new"
        self.assertFalse(db.save(force=True))

        # force=True must not commit any partial write to SQLite
        self.assertEqual(
            read_sqlite_kv(db._db_file),
            {"Keep": {"v": "old"}, "Broken": {"-2": "saved"}},
        )
        self.assertEqual(db._saved_cells, prev_saved_cells)
        self.assertEqual(db._saved_owners, prev_saved_owners)

    async def test_int_enum_and_custom_str_subclass_canonical_keys_and_collisions(self):
        class E(enum.IntEnum):
            FIVE = 5

        class CustomStr(str):
            def __str__(self):
                return "WRONG_STR"

        # IntEnum collision in both orders (including on Python 3.10 where str(E.FIVE) == "E.FIVE")
        db1 = self.make_db(tg_id=201)
        db1.set("m", "5", "a")
        with self.assertRaises(ValueError):
            db1.set("m", E.FIVE, "b")

        db2 = self.make_db(tg_id=202)
        db2.set("m", E.FIVE, "b")
        with self.assertRaises(ValueError):
            db2.set("m", "5", "a")
        with self.assertRaises(ValueError):
            db2.set("m", CustomStr("5"), "c")
        self.assertTrue(db2.save())
        self.assertEqual(read_sqlite_kv(db2._db_file), {"m": {"5": "b"}})

        # Custom str subclass overriding __str__ stores str.__str__(k) and collides with int/IntEnum
        db3 = self.make_db(tg_id=203)
        db3.set("m", CustomStr("real_key"), "val")
        db3.set("m", CustomStr("5"), "five_str")
        with self.assertRaises(ValueError):
            db3.set("m", 5, "five_int")
        with self.assertRaises(ValueError):
            db3.set("m", E.FIVE, "five_enum")
        self.assertTrue(db3.save())
        self.assertEqual(
            read_sqlite_kv(db3._db_file),
            {"m": {"real_key": "val", "5": "five_str"}},
        )

        # Direct dict IntEnum collision still detected during serialization & skipped on partial save
        db2["m"]["5"] = "direct-str-collision"
        db2.set("Other", "ok", 1)
        self.assertFalse(db2.save())
        self.assertEqual(
            read_sqlite_kv(db2._db_file),
            {"m": {"5": "b"}, "Other": {"ok": 1}},
        )

    async def test_corrupt_local_db_backs_up_with_sidecars_and_0600_and_blocks_writes(self):
        db = self.make_db()
        original = b"{not a valid sqlite database"
        wal_bytes = b"fake-wal-content"
        shm_bytes = b"fake-shm-content"
        db._db_file.write_bytes(original)
        Path(f"{db._db_file}-wal").write_bytes(wal_bytes)
        Path(f"{db._db_file}-shm").write_bytes(shm_bytes)

        db.read()

        self.assertEqual(dict(db), {})
        self.assertTrue(db._writes_blocked)
        self.assertIsNone(db._conn)

        backups = sorted(
            p
            for p in self.tmpdir.glob("config-42.db.corrupt-*")
            if not p.name.endswith(("-wal", "-shm", "-journal"))
        )
        self.assertEqual(len(backups), 1)
        backup = backups[0]
        self.assertEqual(backup.read_bytes(), original)
        self.assertEqual(stat.S_IMODE(backup.stat().st_mode), 0o600)

        wal_backup = Path(f"{backup}-wal")
        shm_backup = Path(f"{backup}-shm")
        self.assertTrue(wal_backup.exists())
        self.assertTrue(shm_backup.exists())
        self.assertEqual(wal_backup.read_bytes(), wal_bytes)
        self.assertEqual(shm_backup.read_bytes(), shm_bytes)
        self.assertEqual(stat.S_IMODE(wal_backup.stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(shm_backup.stat().st_mode), 0o600)

        # Both debounced set() (inside running loop), direct save(), and exit flush refuse writes
        self.assertFalse(db.set("Mod", "key", "value"))
        self.assertFalse(db.save())
        self.assertFalse(db._save_scheduled)
        db._flush_pending()

        self.assertEqual(db._db_file.read_bytes(), original)
        self.assertTrue(db._writes_blocked)
        self.logger.warning.assert_called_once()

    def test_zero_byte_local_db_backs_up_and_blocks_writes(self):
        db = self.make_db()
        db._db_file.write_bytes(b"")

        db.read()

        self.assertEqual(dict(db), {})
        self.assertTrue(db._writes_blocked)
        self.assertIsNone(db._conn)
        backups = sorted(self.tmpdir.glob("config-42.db.corrupt-*"))
        self.assertEqual(len(backups), 1)
        self.assertEqual(backups[0].read_bytes(), b"")
        self.assertEqual(stat.S_IMODE(backups[0].stat().st_mode), 0o600)
        self.assertFalse(db.save())
        self.assertEqual(db._db_file.read_bytes(), b"")

    def test_corrupt_local_db_blocks_sync_set_without_event_loop(self):
        db = self.make_db()
        original = b"{broken"
        db._db_file.write_bytes(original)

        db.read()

        self.assertTrue(db._writes_blocked)
        self.assertFalse(db.set("Mod", "key", "value"))
        self.assertFalse(db.save())
        db._flush_pending()
        self.assertEqual(db._db_file.read_bytes(), original)
        self.logger.warning.assert_called_once()

    def test_sqlite_db_missing_kv_table_backs_up_and_blocks_writes(self):
        db = self.make_db()
        conn = sqlite3.connect(str(db._db_file))
        try:
            conn.execute("CREATE TABLE other (id INTEGER PRIMARY KEY)")
            conn.execute("INSERT INTO other VALUES (1)")
            conn.commit()
        finally:
            conn.close()
        original = db._db_file.read_bytes()

        db.read()

        self.assertEqual(dict(db), {})
        self.assertTrue(db._writes_blocked)
        self.assertIsNone(db._conn)
        backups = sorted(self.tmpdir.glob("config-42.db.corrupt-*"))
        self.assertEqual(len(backups), 1)
        self.assertEqual(backups[0].read_bytes(), original)
        self.assertEqual(stat.S_IMODE(backups[0].stat().st_mode), 0o600)
        self.assertFalse(db.save())
        self.assertEqual(db._db_file.read_bytes(), original)

    def test_corrupt_kv_cell_payload_in_sqlite_db_backs_up_and_blocks_writes(self):
        db = self.make_db()
        self.db_cls.write_sqlite_snapshot(db._db_file, {"GoodMod": {"ok": True}})
        conn = sqlite3.connect(str(db._db_file))
        try:
            conn.execute(
                "INSERT INTO kv (owner, key, value) VALUES (?, ?, ?)",
                ("BadMod", "broken", b"\xff\xfe{not json"),
            )
            conn.commit()
            conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        finally:
            conn.close()
        original = db._db_file.read_bytes()

        db.read()

        self.assertEqual(dict(db), {})
        self.assertTrue(db._writes_blocked)
        self.assertIsNone(db._conn)
        backups = sorted(
            p
            for p in self.tmpdir.glob("config-42.db.corrupt-*")
            if not p.name.endswith(("-wal", "-shm", "-journal"))
        )
        self.assertEqual(len(backups), 1)
        self.assertEqual(backups[0].read_bytes(), original)
        self.assertFalse(db.save())

    def test_sqlite_quick_check_failure_backs_up_and_blocks_writes(self):
        db = self.make_db()
        self.db_cls.write_sqlite_snapshot(
            db._db_file,
            {"Mod": {f"k{i}": "x" * 200 for i in range(40)}},
        )
        raw = bytearray(db._db_file.read_bytes())
        # Corrupt bytes inside the last B-tree page while keeping the SQLite header intact
        self.assertGreater(len(raw), 4096)
        raw[-256:-64] = b"\xff" * 192
        db._db_file.write_bytes(bytes(raw))

        db.read()

        self.assertEqual(dict(db), {})
        self.assertTrue(db._writes_blocked)
        self.assertIsNone(db._conn)
        backups = sorted(
            p
            for p in self.tmpdir.glob("config-42.db.corrupt-*")
            if not p.name.endswith(("-wal", "-shm", "-journal"))
        )
        self.assertEqual(len(backups), 1)
        self.assertEqual(backups[0].read_bytes(), bytes(raw))
        self.assertFalse(db.save())

    def test_repeated_corrupt_reads_do_not_clobber_existing_backups(self):
        fixed_time = SimpleNamespace(
            time=time.time,
            strftime=lambda fmt: "20261225-120000",
        )
        db_cls, _, _ = make_database_factory({"time": fixed_time})

        db1 = db_cls(SimpleNamespace(tg_id=42))
        db1._db_file = self.tmpdir / "config-42.db"
        db1._db_file.write_bytes(b"{first")
        db1.read()

        db2 = db_cls(SimpleNamespace(tg_id=42))
        db2._db_file = self.tmpdir / "config-42.db"
        db2._db_file.write_bytes(b"{second")
        db2.read()

        first_backup = self.tmpdir / "config-42.db.corrupt-20261225-120000"
        second_backup = self.tmpdir / "config-42.db.corrupt-20261225-120000-1"
        self.assertTrue(first_backup.exists())
        self.assertTrue(second_backup.exists())
        self.assertEqual(first_backup.read_bytes(), b"{first")
        self.assertEqual(second_backup.read_bytes(), b"{second")

    def test_unreadable_local_path_blocks_writes_without_crashing(self):
        db = self.make_db()
        # A directory triggers OSError even under root
        db._db_file.mkdir()

        db.read()

        self.assertEqual(dict(db), {})
        self.assertTrue(db._writes_blocked)
        self.assertFalse(db.save())
        self.assertEqual(list(self.tmpdir.glob("config-42.db.corrupt-*")), [])
        # Single exception log (no redundant second traceback from _backup_corrupt_file)
        self.logger.exception.assert_called_once()

    def test_symlink_local_db_and_sidecar_refuse_open_and_block_writes(self):
        db = self.make_db()
        target = self.tmpdir / "outside-secret.db"
        target.write_bytes(b"{not valid")
        db._db_file.symlink_to(target)

        db.read()

        self.assertEqual(dict(db), {})
        self.assertTrue(db._writes_blocked)
        self.assertEqual(list(self.tmpdir.glob("config-42.db.corrupt-*")), [])
        self.assertFalse(db.save())
        self.assertEqual(target.read_bytes(), b"{not valid")

        # Also refuse symlinked -wal sidecar
        db2 = self.make_db(tg_id=43)
        self.db_cls.write_sqlite_snapshot(db2._db_file, {"Mod": {"k": "v"}})
        outside_wal = self.tmpdir / "outside-wal"
        outside_wal.write_bytes(b"secret")
        Path(f"{db2._db_file}-wal").symlink_to(outside_wal)

        db2.read()
        self.assertEqual(dict(db2), {})
        self.assertTrue(db2._writes_blocked)
        self.assertFalse(db2.save())

    def test_backup_corrupt_file_unlinks_partial_file_on_write_or_fsync_error(self):
        db = self.make_db()
        db._db_file.write_bytes(b"{bad db")

        with patch.object(self.ns["os"], "fsync", side_effect=OSError("disk full")):
            backup = db._backup_corrupt_file()

        self.assertIsNone(backup)
        self.assertEqual(list(self.tmpdir.glob("config-42.db.corrupt-*")), [])

    def test_missing_local_file_starts_clean_and_allows_writes(self):
        db = self.make_db()
        self.assertFalse(db._db_file.exists())

        db.read()

        self.assertEqual(dict(db), {})
        self.assertFalse(db._writes_blocked)
        self.assertTrue(db.set("Mod", "key", "value"))
        self.assertTrue(db.save())
        self.assertEqual(read_sqlite_kv(db._db_file), {"Mod": {"key": "value"}})
        self.assertEqual(stat.S_IMODE(db._db_file.stat().st_mode), 0o600)
        self.assertEqual(list(self.tmpdir.glob("config-42.db.corrupt-*")), [])

    def test_valid_local_db_loads_and_saves_normally(self):
        db = self.make_db()
        valid = {"ModA": {"num": 1, "arr": [1, 2], "nested": {"x": True}}}
        self.db_cls.write_sqlite_snapshot(db._db_file, valid)

        db.read()

        self.assertFalse(db._writes_blocked)
        self.assertEqual(dict(db), valid)
        self.assertTrue(db.set("ModA", "num", 2))
        self.assertTrue(db.save())
        self.assertEqual(read_sqlite_kv(db._db_file)["ModA"]["num"], 2)

    def test_validate_db_schema_rejects_non_str_keys_and_non_dict_sections(self):
        validate = self.db_cls._validate_db_schema
        self.assertTrue(validate({}))
        self.assertTrue(validate({"Mod": {"k": [1, 2, {"nested": True}]}}))
        self.assertFalse(validate([]))
        self.assertFalse(validate("str"))
        self.assertFalse(validate({1: {"k": "v"}}))
        self.assertFalse(validate({"Mod": [1, 2]}))
        self.assertFalse(validate({"Mod": {1: "v"}}))

    def test_unblock_writes_allows_explicit_local_recovery_save(self):
        db = self.make_db()
        db._db_file.write_bytes(b"{corrupt")
        db.read()
        self.assertTrue(db._writes_blocked)
        self.assertFalse(db.save())

        db.unblock_writes()
        db.clear()
        db.update({"RestoredMod": {"ok": True}})
        self.assertFalse(db._writes_blocked)
        self.assertTrue(db.save())
        self.assertEqual(
            read_sqlite_kv(db._db_file),
            {"RestoredMod": {"ok": True}},
        )

    def test_legacy_json_auto_migrates_to_sqlite_and_preserves_migrated_file(self):
        db = self.make_db()
        legacy = self.tmpdir / "config-42.json"
        payload = {
            "ModA": {"num": 1, "arr": [1, 2], "nested": {"x": True}},
            "ModB": {"flag": False},
        }
        legacy.write_text(json.dumps(payload), encoding="utf-8")

        db.read()

        self.assertFalse(db._writes_blocked)
        self.assertEqual(dict(db), payload)
        self.assertTrue(db._db_file.exists())
        self.assertEqual(stat.S_IMODE(db._db_file.stat().st_mode), 0o600)
        self.assertEqual(read_sqlite_kv(db._db_file), payload)

        # Legacy JSON renamed to .migrated with 0o600 and untouched original contents
        self.assertFalse(legacy.exists())
        migrated = self.tmpdir / "config-42.json.migrated"
        self.assertTrue(migrated.exists())
        self.assertEqual(json.loads(migrated.read_text(encoding="utf-8")), payload)
        self.assertEqual(stat.S_IMODE(migrated.stat().st_mode), 0o600)

        # Subsequent writes persist to SQLite cleanly
        self.assertTrue(db.set("ModA", "num", 99))
        self.assertTrue(db.save())
        self.assertEqual(read_sqlite_kv(db._db_file)["ModA"]["num"], 99)

    def test_legacy_json_migration_does_not_clobber_existing_migrated_sibling(self):
        db = self.make_db()
        legacy = self.tmpdir / "config-42.json"
        existing_migrated = self.tmpdir / "config-42.json.migrated"
        existing_migrated.write_text('{"Old": {"k": 1}}', encoding="utf-8")
        legacy.write_text('{"New": {"k": 2}}', encoding="utf-8")

        db.read()

        self.assertFalse(db._writes_blocked)
        self.assertEqual(dict(db), {"New": {"k": 2}})
        self.assertEqual(existing_migrated.read_text(encoding="utf-8"), '{"Old": {"k": 1}}')
        extra_migrated = sorted(self.tmpdir.glob("config-42.json.migrated-*"))
        self.assertEqual(len(extra_migrated), 1)
        self.assertEqual(json.loads(extra_migrated[0].read_text(encoding="utf-8")), {"New": {"k": 2}})

    def test_legacy_json_migration_converts_hikka_and_legacy_prefixes(self):
        db = self.make_db()
        legacy = self.tmpdir / "config-42.json"
        legacy.write_text(
            '{"hikka.main": {"prefix": "."}, "legacy.inline": {"enabled": true}}',
            encoding="utf-8",
        )

        db.read()

        expected = {
            "heroku.main": {"prefix": "."},
            "heroku.inline": {"enabled": True},
        }
        self.assertFalse(db._writes_blocked)
        self.assertEqual(dict(db), expected)
        self.assertEqual(read_sqlite_kv(db._db_file), expected)

    def test_corrupt_or_invalid_legacy_json_fails_closed_without_creating_db(self):
        depth = sys.getrecursionlimit() + 200
        cases = [
            ("corrupt_json", b"{bad json"),
            ("invalid_utf8", b"\xff\xfe{not utf8"),
            ("recursion_error", (b"[" * depth) + (b"]" * depth)),
            ("root_list", b"[]"),
            ("root_string", b'"x"'),
            ("root_int", b"123"),
            ("root_null", b"null"),
            ("section_list", b'{"BadMod": [1, 2]}'),
            ("section_string_with_valid_sibling", b'{"GoodMod": {"a": 1}, "BadMod": "oops"}'),
            ("section_null", b'{"BadMod": null}'),
        ]
        for idx, (label, payload) in enumerate(cases, start=100):
            with self.subTest(case=label):
                db = self.make_db(tg_id=idx)
                legacy = self.tmpdir / f"config-{idx}.json"
                legacy.write_bytes(payload)

                db.read()

                self.assertEqual(dict(db), {})
                self.assertTrue(db._writes_blocked)
                self.assertFalse(db._db_file.exists())
                backups = sorted(self.tmpdir.glob(f"config-{idx}.json.corrupt-*"))
                self.assertEqual(len(backups), 1)
                self.assertEqual(backups[0].read_bytes(), payload)
                self.assertEqual(stat.S_IMODE(backups[0].stat().st_mode), 0o600)
                self.assertFalse(db.save())
                db._flush_pending()
                self.assertFalse(db._db_file.exists())
                self.assertEqual(legacy.read_bytes(), payload)

    def test_symlink_legacy_json_refuses_migration_without_creating_db(self):
        db = self.make_db()
        target = self.tmpdir / "outside.json"
        target.write_text('{"Mod": {"k": "v"}}', encoding="utf-8")
        legacy = self.tmpdir / "config-42.json"
        legacy.symlink_to(target)

        db.read()

        self.assertEqual(dict(db), {})
        self.assertTrue(db._writes_blocked)
        self.assertFalse(db._db_file.exists())
        self.assertEqual(list(self.tmpdir.glob("config-42.json.corrupt-*")), [])
        self.assertFalse(db.save())

    def test_write_sqlite_snapshot_refuses_symlink_and_cleans_up_on_error(self):
        target = self.tmpdir / "outside.db"
        target.write_bytes(b"keep")
        sym = self.tmpdir / "link.db"
        sym.symlink_to(target)

        with self.assertRaises(ValueError):
            self.db_cls.write_sqlite_snapshot(sym, {"Mod": {"k": "v"}})
        self.assertEqual(target.read_bytes(), b"keep")

        # Partial temp files cleaned up if commit/checkpoint fails, leaving target untouched
        dest = self.tmpdir / "partial.db"
        real_open = self.db_cls._open_sqlite

        def failing_open(path, *, create_schema=True):
            conn = real_open(path, create_schema=create_schema)

            class BrokenConn:
                @property
                def in_transaction(self):
                    return conn.in_transaction

                def execute(self, sql, *args):
                    if sql == "COMMIT":
                        raise sqlite3.OperationalError("disk full")
                    return conn.execute(sql, *args)

                def executemany(self, sql, seq):
                    return conn.executemany(sql, seq)

                def close(self):
                    return conn.close()

            return BrokenConn()

        with patch.object(self.db_cls, "_open_sqlite", side_effect=failing_open):
            with self.assertRaises(sqlite3.OperationalError):
                self.db_cls.write_sqlite_snapshot(dest, {"Mod": {"k": "v"}})

        for suffix in ("", "-wal", "-shm", "-journal"):
            self.assertFalse(Path(f"{dest}{suffix}").exists())
        self.assertEqual(list(self.tmpdir.glob(".partial.db*.tmp*")), [])

    def test_write_sqlite_snapshot_cleans_stale_sidecars_and_refuses_symlinked_sidecar(self):
        dest = self.tmpdir / "replace.db"
        self.db_cls.write_sqlite_snapshot(dest, {"Old": {"k": 1}})
        stale_wal = Path(f"{dest}-wal")
        stale_shm = Path(f"{dest}-shm")
        stale_wal.write_bytes(b"stale-wal")
        stale_shm.write_bytes(b"stale-shm")

        self.db_cls.write_sqlite_snapshot(dest, {"New": {"k": 2}})
        self.assertEqual(read_sqlite_kv(dest), {"New": {"k": 2}})
        self.assertFalse(stale_wal.exists())
        self.assertFalse(stale_shm.exists())

        # Symlinked sidecar must fail closed without unlinking symlink or touching target
        outside = self.tmpdir / "outside-wal"
        outside.write_bytes(b"keep-me")
        stale_wal.symlink_to(outside)
        with self.assertRaises(ValueError):
            self.db_cls.write_sqlite_snapshot(dest, {"Blocked": {"k": 3}})
        self.assertTrue(stale_wal.is_symlink())
        self.assertEqual(outside.read_bytes(), b"keep-me")
        stale_wal.unlink()
        self.assertEqual(read_sqlite_kv(dest), {"New": {"k": 2}})

    def test_write_sqlite_snapshot_rejects_incomplete_wal_checkpoint(self):
        dest = self.tmpdir / "ckpt-fail.db"
        real_open = self.db_cls._open_sqlite

        def busy_checkpoint_open(path, *, create_schema=True):
            conn = real_open(path, create_schema=create_schema)

            class BusyCheckpointConn:
                @property
                def in_transaction(self):
                    return conn.in_transaction

                def execute(self, sql, *args):
                    if sql == "PRAGMA wal_checkpoint(TRUNCATE)":
                        return SimpleNamespace(fetchone=lambda: (1, 5, 2))
                    return conn.execute(sql, *args)

                def executemany(self, sql, seq):
                    return conn.executemany(sql, seq)

                def close(self):
                    return conn.close()

            return BusyCheckpointConn()

        with patch.object(self.db_cls, "_open_sqlite", side_effect=busy_checkpoint_open):
            with self.assertRaises(RuntimeError):
                self.db_cls.write_sqlite_snapshot(dest, {"Mod": {"k": "v"}})

        self.assertFalse(dest.exists())
        self.assertEqual(list(self.tmpdir.glob(".ckpt-fail.db*.tmp*")), [])

    def test_mid_migration_failure_before_replace_leaves_no_db_and_preserves_json(self):
        db = self.make_db()
        legacy = self.tmpdir / "config-42.json"
        payload = {"Mod": {"k": "precious"}}
        legacy.write_text(json.dumps(payload), encoding="utf-8")

        with patch.object(self.ns["os"], "replace", side_effect=OSError("simulated crash")):
            db.read()

        self.assertTrue(db._writes_blocked)
        self.assertEqual(dict(db), {})
        self.assertFalse(db._db_file.exists())
        self.assertEqual(list(self.tmpdir.glob(".config-42.db*.tmp*")), [])
        self.assertTrue(legacy.exists())
        self.assertEqual(json.loads(legacy.read_text(encoding="utf-8")), payload)

    def test_legacy_migration_refuses_symlinked_target_sidecar_without_unlinking(self):
        db = self.make_db()
        legacy = self.tmpdir / "config-42.json"
        legacy.write_text('{"Mod": {"k": "v"}}', encoding="utf-8")
        outside = self.tmpdir / "outside-target"
        outside.write_bytes(b"untouched")
        sidecar_link = Path(f"{db._db_file}-wal")
        sidecar_link.symlink_to(outside)

        db.read()

        self.assertTrue(db._writes_blocked)
        self.assertEqual(dict(db), {})
        self.assertFalse(db._db_file.exists())
        self.assertTrue(sidecar_link.is_symlink())
        self.assertEqual(outside.read_bytes(), b"untouched")
        self.assertTrue(legacy.exists())

    def test_empty_owner_sections_round_trip_losslessly_and_delete_cleanly(self):
        db = self.make_db()
        initial = {"ModA": {"num": 1}, "EmptyMod": {}}
        db.update(copy.deepcopy(initial))
        self.assertTrue(db.save())
        db.close()

        reloaded = self.make_db()
        reloaded.read()
        self.assertFalse(reloaded._writes_blocked)
        self.assertEqual(dict(reloaded), initial)

        del reloaded["EmptyMod"]
        self.assertTrue(reloaded.save())
        reloaded.close()

        reloaded2 = self.make_db()
        reloaded2.read()
        self.assertEqual(dict(reloaded2), {"ModA": {"num": 1}})

    def test_legacy_kv_only_sqlite_db_without_owners_table_loads_and_upgrades(self):
        db = self.make_db()
        conn = sqlite3.connect(str(db._db_file))
        try:
            conn.execute(
                "CREATE TABLE kv (owner TEXT NOT NULL, key TEXT NOT NULL, "
                "value BLOB NOT NULL, PRIMARY KEY (owner, key)) WITHOUT ROWID"
            )
            conn.execute(
                "INSERT INTO kv VALUES (?, ?, ?)",
                ("OldMod", "a", orjson.dumps(1)),
            )
            conn.commit()
        finally:
            conn.close()

        db.read()
        self.assertFalse(db._writes_blocked)
        self.assertEqual(dict(db), {"OldMod": {"a": 1}})
        self.assertTrue(db.set("NewMod", "b", 2))
        self.assertTrue(db.save(_incremental=True))
        self.assertEqual(
            read_sqlite_kv(db._db_file),
            {"OldMod": {"a": 1}, "NewMod": {"b": 2}},
        )

    def test_external_db_deletion_with_orphan_wal_recovers_cleanly_on_save(self):
        db = self.make_db()
        db.update({"Mod": {"k": "v"}})
        self.assertTrue(db.save())

        db._db_file.unlink()
        orphan_wal = Path(f"{db._db_file}-wal")
        orphan_wal.write_bytes(b"corrupt-orphan-wal")

        self.assertTrue(db.save())
        self.assertTrue(db._db_file.exists())
        self.assertEqual(read_sqlite_kv(db._db_file), {"Mod": {"k": "v"}})

    def test_bool_keys_are_rejected_and_autofixed(self):
        db = self.make_db()
        db.update({"Valid": {"ok": 1, True: "bad"}, False: {"nope": 2}})
        self.assertTrue(db.save())
        self.assertEqual(dict(db), {"Valid": {"ok": 1}})
        self.assertEqual(read_sqlite_kv(db._db_file), {"Valid": {"ok": 1}})

    def test_gitignore_matches_sqlite_temp_files(self):
        repo_root = Path(__file__).resolve().parent.parent
        for sample in (
            ".config-42.db.recovery-1-2.tmp",
            ".config-42.db.123-456-789-0.tmp-wal",
            "config-42.db.corrupt-20261226-000000",
            "config-42.json.migrated",
        ):
            with self.subTest(sample=sample):
                proc = subprocess.run(
                    ["git", "check-ignore", "-q", sample],
                    cwd=repo_root,
                    check=False,
                )
                self.assertEqual(proc.returncode, 0)

    def test_cross_thread_save_and_flush_succeed_in_both_directions(self):
        # Direction 1: worker thread opens _conn first, main thread writes/saves/flushes
        db1 = self.make_db(tg_id=101)
        errors = []
        results = []

        def worker_first():
            try:
                results.append(db1.set("WorkerMod", "from_worker", 1))
                results.append(db1.save())
            except BaseException as exc:
                errors.append(exc)

        t1 = threading.Thread(target=worker_first)
        t1.start()
        t1.join(timeout=5)
        self.assertFalse(t1.is_alive())
        self.assertEqual(errors, [])
        self.assertEqual(results, [True, True])
        self.assertIsNotNone(db1._conn)

        self.assertTrue(db1.set("MainMod", "from_main", 2))
        db1["MainMod"]["extra"] = 3
        self.assertTrue(db1.save())
        db1._flush_pending()
        self.assertIsNone(db1._conn)

        reloaded1 = self.make_db(tg_id=101)
        reloaded1.read()
        self.assertFalse(reloaded1._writes_blocked)
        self.assertEqual(
            dict(reloaded1),
            {
                "WorkerMod": {"from_worker": 1},
                "MainMod": {"from_main": 2, "extra": 3},
            },
        )

        # Direction 2: main thread opens _conn first, worker thread writes/saves
        db2 = self.make_db(tg_id=102)
        self.assertTrue(db2.set("MainInit", "v", 10))
        self.assertTrue(db2.save())
        self.assertIsNotNone(db2._conn)

        errors2 = []
        results2 = []

        def worker_second():
            try:
                results2.append(db2.set("WorkerAfter", "v", 20))
                results2.append(db2.set("MainInit", "v", 11))
                results2.append(db2.save())
            except BaseException as exc:
                errors2.append(exc)

        t2 = threading.Thread(target=worker_second)
        t2.start()
        t2.join(timeout=5)
        self.assertFalse(t2.is_alive())
        self.assertEqual(errors2, [])
        self.assertEqual(results2, [True, True, True])

        db2._flush_pending()
        self.assertIsNone(db2._conn)

        reloaded2 = self.make_db(tg_id=102)
        reloaded2.read()
        self.assertFalse(reloaded2._writes_blocked)
        self.assertEqual(
            dict(reloaded2),
            {"MainInit": {"v": 11}, "WorkerAfter": {"v": 20}},
        )

        # Bare Database.__new__ instance (without __init__) still safely initializes _sqlite_lock lazily
        bare = self.db_cls.__new__(self.db_cls)
        bare._conn = None
        bare.close()
        self.assertIsNotNone(getattr(bare, "_sqlite_lock", None))

    def test_write_sqlite_cells_atomic_cleans_tmp_when_conn_closed_before_error(self):
        dest = self.tmpdir / "closed-on-error.db"
        real_open = self.db_cls._open_sqlite

        def closing_open(path, *, create_schema=True):
            conn = real_open(path, create_schema=create_schema)

            class ClosedMidFlightConn:
                @property
                def in_transaction(self):
                    return conn.in_transaction

                def execute(self, sql, *args):
                    if sql == "COMMIT":
                        conn.close()
                        raise sqlite3.OperationalError("connection lost on commit")
                    return conn.execute(sql, *args)

                def executemany(self, sql, seq):
                    return conn.executemany(sql, seq)

                def close(self):
                    return conn.close()

            return ClosedMidFlightConn()

        cells, owners = self.db_cls._serialize_snapshot_cells({"Mod": {"k": "v"}})
        with self.assertRaisesRegex(sqlite3.OperationalError, "connection lost on commit"):
            self.db_cls._write_sqlite_cells_atomic(
                dest, cells, owners, open_sqlite=closing_open
            )

        for suffix in ("", "-wal", "-shm", "-journal"):
            self.assertFalse(Path(f"{dest}{suffix}").exists())
        self.assertEqual(list(self.tmpdir.glob(".closed-on-error.db*.tmp*")), [])

    def test_empty_owners_table_backfills_from_kv_and_preserves_emptied_owner(self):
        db = self.make_db(tg_id=103)
        conn = sqlite3.connect(str(db._db_file))
        try:
            conn.execute(
                "CREATE TABLE kv (owner TEXT NOT NULL, key TEXT NOT NULL, "
                "value BLOB NOT NULL, PRIMARY KEY (owner, key)) WITHOUT ROWID"
            )
            conn.execute(
                "CREATE TABLE owners (owner TEXT PRIMARY KEY) WITHOUT ROWID"
            )
            conn.execute(
                "INSERT INTO kv VALUES (?, ?, ?)",
                ("SoloMod", "only", orjson.dumps("val")),
            )
            conn.commit()
        finally:
            conn.close()

        db.read()
        self.assertFalse(db._writes_blocked)
        self.assertEqual(dict(db), {"SoloMod": {"only": "val"}})

        # owners table on disk must now be backfilled with SoloMod
        self.assertEqual(
            db._conn.execute("SELECT owner FROM owners").fetchall(),
            [("SoloMod",)],
        )

        # Deleting the last key of SoloMod must preserve {"SoloMod": {}} across reload
        del db["SoloMod"]["only"]
        self.assertTrue(db.save())
        db.close()

        reloaded = self.make_db(tg_id=103)
        reloaded.read()
        self.assertFalse(reloaded._writes_blocked)
        self.assertEqual(dict(reloaded), {"SoloMod": {}})

    def test_owners_upgrade_failure_rolls_back_table_creation_atomically(self):
        db = self.make_db(tg_id=104)
        conn = sqlite3.connect(str(db._db_file))
        try:
            conn.execute(
                "CREATE TABLE kv (owner TEXT NOT NULL, key TEXT NOT NULL, "
                "value BLOB NOT NULL, PRIMARY KEY (owner, key)) WITHOUT ROWID"
            )
            conn.execute(
                "INSERT INTO kv VALUES (?, ?, ?)",
                ("ModA", "k", orjson.dumps(1)),
            )
            conn.commit()
        finally:
            conn.close()

        real_open = self.db_cls._open_sqlite

        def failing_upgrade_open(path, *, create_schema=True):
            real_conn = real_open(path, create_schema=create_schema)

            class FailingUpgradeConn:
                @property
                def in_transaction(self):
                    return real_conn.in_transaction

                def execute(self, sql, *args):
                    return real_conn.execute(sql, *args)

                def executemany(self, sql, seq):
                    if "INTO owners" in sql:
                        raise sqlite3.OperationalError("simulated crash during owners backfill")
                    return real_conn.executemany(sql, seq)

                def close(self):
                    return real_conn.close()

            return FailingUpgradeConn()

        with patch.object(db, "_open_sqlite", side_effect=failing_upgrade_open):
            db.read()

        self.assertTrue(db._writes_blocked)
        self.assertIsNone(db._conn)
        self.assertEqual(dict(db), {})

        # Both CREATE TABLE owners and inserts must have rolled back atomically
        verify = sqlite3.connect(str(db._db_file))
        try:
            owners_table = verify.execute(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='owners'"
            ).fetchone()
            kv_rows = verify.execute("SELECT owner, key, value FROM kv").fetchall()
        finally:
            verify.close()
        self.assertIsNone(owners_table)
        self.assertEqual(kv_rows, [("ModA", "k", orjson.dumps(1))])

    def test_replace_sqlite_atomically_succeeds_when_eager_reopen_fails_and_reopens_lazily(self):
        db = self.make_db(tg_id=105)
        db._db_file.write_bytes(b"{corrupt")
        db.read()
        self.assertTrue(db._writes_blocked)

        db.unblock_writes()
        self.assertTrue(db._replace_corrupt_on_save)
        db.update({"Recovered": {"step": 1}})

        real_open = self.db_cls._open_sqlite
        reopen_failures = [True]

        def flaky_reopen(path, *, create_schema=True):
            if Path(path) == db._db_file and reopen_failures:
                reopen_failures.pop()
                raise OSError("transient reopen error")
            return real_open(path, create_schema=create_schema)

        db._open_sqlite = flaky_reopen

        self.assertTrue(db.save())
        self.assertFalse(db._replace_corrupt_on_save)
        self.assertIsNone(db._conn)
        self.assertTrue(db._last_saved_data)
        self.logger.warning.assert_called()
        self.assertEqual(read_sqlite_kv(db._db_file), {"Recovered": {"step": 1}})

        # Next save lazily reopens _conn cleanly and persists new changes
        self.assertTrue(db.set("Recovered", "step", 2))
        self.assertIsNotNone(db._conn)
        self.assertEqual(read_sqlite_kv(db._db_file), {"Recovered": {"step": 2}})

    def test_legacy_json_migration_serializes_each_cell_only_once(self):
        db = self.make_db(tg_id=106)
        legacy = self.tmpdir / "config-106.json"
        payload = {
            "ModA": {"k1": 1, "k2": [2, 3]},
            "ModB": {"flag": True},
            "EmptyMod": {},
        }
        legacy.write_text(json.dumps(payload), encoding="utf-8")

        real_dumps = orjson.dumps
        dumps_calls = []

        def spy_dumps(obj, **kwargs):
            dumps_calls.append(obj)
            return real_dumps(obj, **kwargs)

        self.ns["orjson"] = SimpleNamespace(
            dumps=spy_dumps,
            loads=orjson.loads,
            JSONDecodeError=orjson.JSONDecodeError,
            OPT_NON_STR_KEYS=orjson.OPT_NON_STR_KEYS,
        )

        db.read()

        self.assertFalse(db._writes_blocked)
        self.assertEqual(dict(db), payload)
        self.assertEqual(read_sqlite_kv(db._db_file), payload)
        self.assertEqual(len(dumps_calls), 3)

    def test_saved_cells_store_32_byte_sha256_digests_across_saves_and_reads(self):
        db = self.make_db(tg_id=107)
        large_blob = "x" * 16384
        db.set("BigMod", "payload", large_blob)
        db.set("BigMod", "count", 1)
        self.assertTrue(db.save())

        expected_payload_digest = hashlib.sha256(
            orjson.dumps(large_blob, option=orjson.OPT_NON_STR_KEYS)
        ).digest()
        expected_count_digest = hashlib.sha256(
            orjson.dumps(1, option=orjson.OPT_NON_STR_KEYS)
        ).digest()
        self.assertEqual(
            db._saved_cells,
            {
                ("BigMod", "payload"): expected_payload_digest,
                ("BigMod", "count"): expected_count_digest,
            },
        )
        for digest in db._saved_cells.values():
            self.assertIsInstance(digest, bytes)
            self.assertEqual(len(digest), 32)

        # Incremental save updates digest and persists actual JSON value
        db._dirty_keys.add(("BigMod", "count"))
        db["BigMod"]["count"] = 2
        self.assertTrue(db.save(_incremental=True))
        self.assertEqual(
            db._saved_cells[("BigMod", "count")],
            hashlib.sha256(orjson.dumps(2, option=orjson.OPT_NON_STR_KEYS)).digest(),
        )
        self.assertEqual(read_sqlite_kv(db._db_file)["BigMod"]["count"], 2)

        # Full diff save detects direct nested/dict edits and deletions
        db["BigMod"]["payload"] = "y" * 8192
        del db["BigMod"]["count"]
        self.assertTrue(db.save())
        self.assertEqual(list(db._saved_cells.keys()), [("BigMod", "payload")])
        self.assertEqual(len(db._saved_cells[("BigMod", "payload")]), 32)
        self.assertEqual(
            read_sqlite_kv(db._db_file),
            {"BigMod": {"payload": "y" * 8192}},
        )

        # Fresh read() from SQLite populates 32-byte digests
        reloaded = self.make_db(tg_id=107)
        reloaded.read()
        self.assertEqual(reloaded._saved_cells, db._saved_cells)
        self.assertEqual(len(reloaded._saved_cells[("BigMod", "payload")]), 32)

        # Legacy JSON migration also stores 32-byte digests (never full raw blobs)
        migrated = self.make_db(tg_id=108)
        legacy = self.tmpdir / "config-108.json"
        legacy.write_text(json.dumps({"BigMod": {"payload": large_blob}}), encoding="utf-8")
        migrated.read()
        self.assertEqual(
            migrated._saved_cells,
            {("BigMod", "payload"): expected_payload_digest},
        )
        self.assertEqual(read_sqlite_kv(migrated._db_file)["BigMod"]["payload"], large_blob)

    def test_partial_collision_save_preserves_disk_rows_without_writing_digests(self):
        db = self.make_db(tg_id=109)
        db.set("Mod", "-2", "orig_key")
        db.set("Mod", "01", "sibling_v1")
        db.set(7, "k", "orig_owner")
        db.set("Keep", "x", 1)
        db.set("Drop", "y", 2)
        self.assertTrue(db.save())
        orig_mod_digest = db._saved_cells[("Mod", "-2")]
        orig_owner_digest = db._saved_cells[("7", "k")]

        # Introduce both a key collision and an owner collision + brand-new colliding owner
        db["Mod"][-2] = "bad_collision"
        db["Mod"]["01"] = "sibling_v2"
        db["7"] = {"k": "hijacked_owner"}
        db[99] = {"a": 1}
        db["99"] = {"a": 2}
        db["Keep"]["x"] = 10
        del db["Drop"]

        self.assertFalse(db.save())
        # Disk rows for colliding entries stay valid JSON (never overwritten with 32-byte digests)
        on_disk = read_sqlite_kv(db._db_file)
        self.assertEqual(
            on_disk,
            {
                "Mod": {"-2": "orig_key", "01": "sibling_v2"},
                "7": {"k": "orig_owner"},
                "Keep": {"x": 10},
            },
        )
        self.assertNotIn("99", on_disk)
        self.assertNotIn("Drop", on_disk)
        # All cached digests remain 32 bytes and colliding digests are preserved
        self.assertEqual(db._saved_cells[("Mod", "-2")], orig_mod_digest)
        self.assertEqual(db._saved_cells[("7", "k")], orig_owner_digest)
        self.assertNotIn(("Drop", "y"), db._saved_cells)
        self.assertNotIn("99", db._saved_owners)
        for digest in db._saved_cells.values():
            self.assertEqual(len(digest), 32)

        # Resolving all collisions restores full sync cleanly
        del db["Mod"][-2]
        del db["7"]
        del db[99]
        del db["99"]
        self.assertTrue(db.save())
        self.assertFalse(db._full_sync_needed)
        self.assertEqual(read_sqlite_kv(db._db_file), on_disk)

    def test_restore_revision_reloads_from_sqlite_and_handles_missing_file(self):
        db = self.make_db(tg_id=110)
        db.set("ModA", "key", {"nested": [1, 2]})
        db["EmptyOwner"] = {}
        self.assertTrue(db.save())

        db["ModA"]["key"] = object()
        db["Transient"] = {"temp": True}
        del db["EmptyOwner"]

        with self.assertRaisesRegex(RuntimeError, "Rewriting database to the last revision"):
            db.save()

        self.assertEqual(dict(db), {"ModA": {"key": {"nested": [1, 2]}}, "EmptyOwner": {}})
        self.assertIn("EmptyOwner", db._saved_owners)
        self.assertEqual(len(db._saved_cells[("ModA", "key")]), 32)
        self.assertTrue(db.save())

        # Unsaved DB without a SQLite file on disk must fail cleanly without creating one
        unsaved = self.make_db(tg_id=111)
        unsaved["Bad"] = {"v": 1}
        unsaved["Bad"]["v"] = object()
        with self.assertRaisesRegex(RuntimeError, "Can't find revision"):
            unsaved.save()
        self.assertFalse(unsaved._db_file.exists())

    def test_corrupt_backup_path_and_write_block_reason_lifecycle(self):
        # Corrupt SQLite file records both reason and backup path
        db = self.make_db(tg_id=112)
        db._db_file.write_bytes(b"not-sqlite-header")
        db.read()
        self.assertTrue(db._writes_blocked)
        self.assertEqual(db._write_block_reason, "corrupt SQLite database")
        self.assertIsNotNone(db._corrupt_backup_path)
        self.assertTrue(db._corrupt_backup_path.exists())

        # unblock_writes clears both metadata fields
        db.unblock_writes()
        self.assertFalse(db._writes_blocked)
        self.assertIsNone(db._write_block_reason)
        self.assertIsNone(db._corrupt_backup_path)

        # Symlink path records unsafe reason and no backup path
        sym_db = self.make_db(tg_id=113)
        target = self.tmpdir / "outside.db"
        target.write_bytes(b"outside")
        sym_db._db_file.symlink_to(target)
        sym_db.read()
        self.assertTrue(sym_db._writes_blocked)
        self.assertEqual(sym_db._write_block_reason, "unsafe symlink database path")
        self.assertIsNone(sym_db._corrupt_backup_path)

        # Clean read clears any prior reason/backup metadata
        clean_db = self.make_db(tg_id=114)
        clean_db._write_block_reason = "stale"
        clean_db._corrupt_backup_path = target
        clean_db.read()
        self.assertFalse(clean_db._writes_blocked)
        self.assertIsNone(clean_db._write_block_reason)
        self.assertIsNone(clean_db._corrupt_backup_path)

    def test_restore_revision_is_non_mutating_on_corrupt_or_foreign_sqlite_files(self):
        # 1. 0-byte corrupt DB after read() + unblock_writes() -> must NOT mutate file,
        #    must NOT assign _conn, and must NOT wipe self to {}
        db0 = self.make_db(tg_id=115)
        db0._db_file.write_bytes(b"")
        db0.read()
        self.assertTrue(db0._writes_blocked)
        db0.unblock_writes()
        self.assertTrue(db0._replace_corrupt_on_save)
        dict.__setitem__(db0, "KeepInMem", {"k": "v"})

        with self.assertRaisesRegex(RuntimeError, "Can't find revision"):
            db0._restore_revision()

        self.assertEqual(db0._db_file.read_bytes(), b"")
        self.assertIsNone(db0._conn)
        self.assertEqual(dict(db0), {"KeepInMem": {"k": "v"}})

        # 2. Foreign valid SQLite DB without a 'kv' table -> must NOT create tables,
        #    must NOT mutate file, must NOT assign _conn, and must NOT wipe self
        db_foreign = self.make_db(tg_id=116)
        fconn = sqlite3.connect(str(db_foreign._db_file))
        try:
            fconn.execute("CREATE TABLE unrelated (id INTEGER PRIMARY KEY)")
            fconn.execute("INSERT INTO unrelated VALUES (1)")
            fconn.commit()
        finally:
            fconn.close()
        before_bytes = db_foreign._db_file.read_bytes()
        db_foreign._last_saved_data = True
        dict.__setitem__(db_foreign, "KeepInMem", {"k": "v"})

        with self.assertRaisesRegex(RuntimeError, "Can't find revision"):
            db_foreign._restore_revision()

        self.assertEqual(db_foreign._db_file.read_bytes(), before_bytes)
        self.assertIsNone(db_foreign._conn)
        self.assertEqual(dict(db_foreign), {"KeepInMem": {"k": "v"}})
        # Confirm no kv/owners table was created on the foreign DB
        check_conn = sqlite3.connect(str(db_foreign._db_file))
        try:
            tables = {
                row[0]
                for row in check_conn.execute(
                    "SELECT name FROM sqlite_master WHERE type='table'"
                ).fetchall()
            }
        finally:
            check_conn.close()
        self.assertEqual(tables, {"unrelated"})

    def test_restore_revision_reads_last_committed_snapshot_ignoring_uncommitted_tx(self):
        db = self.make_db(tg_id=117)
        db.set("Mod", "val", "committed")
        self.assertTrue(db.save())
        self.assertIsNotNone(db._conn)

        # Start an uncommitted write transaction on self._conn
        db._conn.execute("BEGIN IMMEDIATE")
        db._conn.execute(
            "INSERT OR REPLACE INTO kv (owner, key, value) VALUES (?, ?, ?)",
            ("Mod", "val", orjson.dumps("uncommitted_leak")),
        )
        db._conn.execute(
            "INSERT OR REPLACE INTO kv (owner, key, value) VALUES (?, ?, ?)",
            ("GhostMod", "x", orjson.dumps(999)),
        )
        try:
            db["Mod"]["val"] = object()
            with self.assertRaisesRegex(
                RuntimeError, "Rewriting database to the last revision"
            ):
                db._restore_revision()
            self.assertEqual(dict(db), {"Mod": {"val": "committed"}})
            self.assertNotIn("GhostMod", db)
        finally:
            db._conn.execute("ROLLBACK")

    def test_sqlite_read_secret_prefilter_matches_full_tree_register_secrets(self):
        # 1. Parity between SQLite pre-filtered scan and full-tree register_secrets(parsed)
        prefilter_secrets_ns = _load_secret_helpers()
        scan_calls = []

        def spy_register_secrets(data):
            scan_calls.append(data)
            prefilter_secrets_ns["register_secrets"](data)

        db_cls, _, _ = make_database_factory(
            {
                "key_name_is_secret": prefilter_secrets_ns["key_name_is_secret"],
                "raw_json_may_contain_secrets": prefilter_secrets_ns[
                    "raw_json_may_contain_secrets"
                ],
                "register_secrets": spy_register_secrets,
            }
        )
        db_path = self.tmpdir / "config-301.db"
        payload = {
            "TokenVault": {
                "plain_field": "owner-level-secret-1111",
                "nested": ["owner-list-secret-2222"],
            },
            "NormalMod": {
                "bot_token": "key-level-secret-3333",
                "plain_scalar": "not-a-secret-4444",
                "benign_blob": {
                    "items": [{"id": i, "text": "hello\nмир"} for i in range(10)],
                },
                "deep_container": [
                    {"metadata": {"API_KEY": "nested-container-secret-5555"}},
                    {"extra": {"credentials": ["cred-user:cred-pass-6666"]}},
                ],
            },
            "EmptyOwner": {},
        }
        db_cls.write_sqlite_snapshot(db_path, payload)

        # Also insert raw JSON rows containing JSON unicode escapes directly into SQLite:
        # - escaped secret key (\u0074oken -> "token") MUST be caught by pre-filter
        # - benign control (\u000a) and Cyrillic (\u0430) escapes MUST be skipped
        conn = sqlite3.connect(str(db_path))
        try:
            conn.execute(
                "INSERT INTO kv (owner, key, value) VALUES (?, ?, ?)",
                ("NormalMod", "escaped_payload_blob", rb'{"\u0074oken": "escaped-secret-7777"}'),
            )
            conn.execute(
                "INSERT INTO kv (owner, key, value) VALUES (?, ?, ?)",
                ("NormalMod", "escaped_benign_blob", rb'{"text": "a\u000ab\u0430"}'),
            )
            conn.commit()
        finally:
            conn.close()

        db = db_cls(SimpleNamespace(tg_id=301))
        db._db_file = db_path
        self.addCleanup(db.close)
        db.read()

        self.assertEqual(len(scan_calls), 1)
        # Benign containers & plain scalars must have been filtered out before scanning
        self.assertNotIn("benign_blob", scan_calls[0].get("NormalMod", {}))
        self.assertNotIn("plain_scalar", scan_calls[0].get("NormalMod", {}))
        self.assertNotIn("escaped_benign_blob", scan_calls[0].get("NormalMod", {}))
        self.assertIn("escaped_payload_blob", scan_calls[0].get("NormalMod", {}))

        full_secrets_ns = _load_secret_helpers()
        full_secrets_ns["register_secrets"](dict(db))
        self.assertEqual(prefilter_secrets_ns["_secrets"], full_secrets_ns["_secrets"])
        for expected_secret in (
            "owner-level-secret-1111",
            "owner-list-secret-2222",
            "key-level-secret-3333",
            "nested-container-secret-5555",
            "cred-user:cred-pass-6666",
            "escaped-secret-7777",
        ):
            self.assertIn(expected_secret, prefilter_secrets_ns["_secrets"])
        self.assertNotIn("not-a-secret-4444", prefilter_secrets_ns["_secrets"])

        # 2. Clean DB with zero secret candidates skips register_secrets() completely
        clean_spy = Mock()
        clean_cls, _, _ = make_database_factory({"register_secrets": clean_spy})
        clean_path = self.tmpdir / "config-302.db"
        clean_cls.write_sqlite_snapshot(
            clean_path,
            {"BenignMod": {"count": 1, "items": [{"a": 1, "b": "plain"}]}},
        )
        clean_db = clean_cls(SimpleNamespace(tg_id=302))
        clean_db._db_file = clean_path
        self.addCleanup(clean_db.close)
        clean_db.read()
        clean_spy.assert_not_called()

        # Direct _update_from_read(parsed) without secret_scan_data still scans full tree
        clean_db._update_from_read({"BenignMod": {"count": 2}})
        clean_spy.assert_called_once_with({"BenignMod": {"count": 2}})

        # 3. Graceful fallback when pre-filter helpers are absent from namespace
        fallback_spy = Mock()
        fallback_cls, fallback_ns, _ = make_database_factory({"register_secrets": fallback_spy})
        fallback_ns.pop("key_name_is_secret", None)
        fallback_ns.pop("raw_json_may_contain_secrets", None)
        fallback_db = fallback_cls(SimpleNamespace(tg_id=302))
        fallback_db._db_file = clean_path
        self.addCleanup(fallback_db.close)
        fallback_db.read()
        fallback_spy.assert_called_once_with(
            {"BenignMod": {"count": 1, "items": [{"a": 1, "b": "plain"}]}}
        )


class RedisDatabaseDurabilityTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.db_cls, self.ns, self.logger = make_database_factory()

    def make_redis_db(self, fake_redis, tg_id=77):
        db = self.db_cls(SimpleNamespace(tg_id=tg_id))
        db._redis = fake_redis
        return db

    async def test_redis_missing_key_starts_clean_and_allows_writes(self):
        fake = FakeRedis()
        db = self.make_redis_db(fake)

        db.read()

        self.assertEqual(dict(db), {})
        self.assertFalse(db._writes_blocked)
        db["Mod"] = {"k": "v"}
        self.assertTrue(await db.remote_force_save())
        self.assertEqual(json.loads(fake.store["77"]), {"Mod": {"k": "v"}})

    def test_redis_valid_bytes_bytearray_and_str_load_normally(self):
        expected = {"Mod": {"flag": True, "items": [1, 2]}}
        encoded = json.dumps(expected)
        for label, raw in (
            ("bytes", encoded.encode("utf-8")),
            ("bytearray", bytearray(encoded.encode("utf-8"))),
            ("str", encoded),
        ):
            with self.subTest(kind=label):
                fake = FakeRedis({"77": raw})
                db = self.make_redis_db(fake)
                db.read()
                self.assertFalse(db._writes_blocked)
                self.assertEqual(dict(db), expected)

    async def test_redis_connection_error_blocks_all_writes(self):
        fake = FakeRedis(get_error=ConnectionError("redis unreachable"))
        db = self.make_redis_db(fake)

        db.read()

        self.assertEqual(dict(db), {})
        self.assertTrue(db._writes_blocked)
        self.assertFalse(db.set("Mod", "k", "v"))
        self.assertFalse(db.save())
        self.assertFalse(await db.remote_force_save())
        db._flush_pending()
        self.assertEqual(fake.pipeline_calls, 0)

    async def test_redis_corrupt_payload_blocks_all_writes(self):
        for label, raw in (
            ("corrupt_json", b"{bad json"),
            ("empty_bytes", b""),
            ("invalid_utf8", b"\xff\xfe"),
            ("unexpected_type", 12345),
        ):
            with self.subTest(case=label):
                fake = FakeRedis({"77": raw})
                db = self.make_redis_db(fake)

                db.read()

                self.assertEqual(dict(db), {})
                self.assertTrue(db._writes_blocked)
                self.assertFalse(db.set("Mod", "k", "v"))
                self.assertFalse(db.save())
                self.assertFalse(await db.remote_force_save())
                db._flush_pending()
                self.assertEqual(fake.pipeline_calls, 0)
                self.assertEqual(fake.store["77"], raw)

    async def test_redis_invalid_schema_blocks_all_writes(self):
        for label, raw in (
            ("root_list", b"[]"),
            ("root_string", b'"x"'),
            ("section_list", b'{"BadMod": [1, 2]}'),
            ("partial_valid", b'{"GoodMod": {"a": 1}, "BadMod": "bad"}'),
        ):
            with self.subTest(case=label):
                fake = FakeRedis({"77": raw})
                db = self.make_redis_db(fake)

                db.read()

                self.assertEqual(dict(db), {})
                self.assertTrue(db._writes_blocked)
                self.assertFalse(db.save())
                self.assertFalse(await db.remote_force_save())
                db._flush_pending()
                self.assertEqual(fake.pipeline_calls, 0)
                self.assertEqual(fake.store["77"], raw)

    async def test_unblock_writes_allows_explicit_redis_recovery_save(self):
        fake = FakeRedis({"77": b"{corrupt"})
        db = self.make_redis_db(fake)
        db.read()
        self.assertTrue(db._writes_blocked)
        self.assertFalse(await db.remote_force_save())
        self.assertEqual(fake.pipeline_calls, 0)

        db.unblock_writes()
        db["Restored"] = {"v": 1}
        self.assertTrue(await db.remote_force_save())
        self.assertEqual(json.loads(fake.store["77"]), {"Restored": {"v": 1}})
        self.assertFalse(db._redis_dirty)

    async def test_redis_save_failure_clears_saving_task_and_retries_on_next_save(self):
        fast_asyncio = SimpleNamespace(
            sleep=AsyncMock(return_value=None),
            ensure_future=asyncio.ensure_future,
            get_running_loop=asyncio.get_running_loop,
            current_task=asyncio.current_task,
            Future=asyncio.Future,
        )
        db_cls, _, logger = make_database_factory({"asyncio": fast_asyncio})
        fake = FakeRedis(execute_errors=[ConnectionError("transient failure"), None])
        db = db_cls(SimpleNamespace(tg_id=77))
        db._redis = fake
        db["Mod"] = {"attempt": 1}

        # First save schedules _redis_save(), which fails transiently
        self.assertTrue(db.save())
        first_task = db._saving_task
        self.assertIsNotNone(first_task)
        self.assertTrue(db._redis_dirty)
        self.assertFalse(await first_task)

        # finally: must have cleared _saving_task while keeping _redis_dirty = True
        self.assertIsNone(db._saving_task)
        self.assertTrue(db._redis_dirty)
        logger.exception.assert_called_once()
        self.assertNotIn("77", fake.store)

        # Second save schedules a fresh task and succeeds
        db["Mod"]["attempt"] = 2
        self.assertTrue(db.save())
        second_task = db._saving_task
        self.assertIsNotNone(second_task)
        self.assertIsNot(second_task, first_task)
        self.assertTrue(await second_task)

        self.assertIsNone(db._saving_task)
        self.assertFalse(db._redis_dirty)
        self.assertEqual(json.loads(fake.store["77"]), {"Mod": {"attempt": 2}})

    async def test_redis_save_cancellation_clears_saving_task_in_finally(self):
        fake = FakeRedis()
        db = self.make_redis_db(fake)
        db["Mod"] = {"k": "v"}

        self.assertTrue(db.save())
        task = db._saving_task
        self.assertIsNotNone(task)
        await asyncio.sleep(0)

        task.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await task

        self.assertIsNone(db._saving_task)
        self.assertTrue(db._redis_dirty)
        self.assertEqual(fake.pipeline_calls, 0)

    async def test_exit_flush_writes_pending_redis_synchronously_and_cancels_sleep(self):
        fake = FakeRedis()
        db = self.make_redis_db(fake)
        db["Mod"] = {"k": "latest"}

        # Uses real 5-second sleep inside _redis_save()
        self.assertTrue(db.save())
        pending_task = db._saving_task
        self.assertIsNotNone(pending_task)
        await asyncio.sleep(0)
        self.assertFalse(pending_task.done())
        self.assertNotIn("77", fake.store)

        # Exit flush must write synchronously without waiting 5s and cancel the task
        db._flush_pending()

        self.assertEqual(json.loads(fake.store["77"]), {"Mod": {"k": "latest"}})
        self.assertIsNone(db._saving_task)
        self.assertFalse(db._redis_dirty)
        with self.assertRaises(asyncio.CancelledError):
            await pending_task

    async def test_exit_flush_writes_debounced_redis_set_immediately(self):
        fake = FakeRedis()
        db = self.make_redis_db(fake)

        self.assertTrue(db.set("Mod", "k", "debounced"))
        self.assertTrue(db._save_scheduled)
        self.assertIsNone(db._saving_task)

        db._flush_pending()

        self.assertEqual(json.loads(fake.store["77"]), {"Mod": {"k": "debounced"}})
        self.assertFalse(db._save_scheduled)
        self.assertFalse(db._redis_dirty)
        self.assertIsNone(db._saving_task)

    def test_exit_flush_retries_dirty_redis_after_prior_failure(self):
        fake = FakeRedis()
        db = self.make_redis_db(fake)
        db["Mod"] = {"k": "retry"}
        db._redis_dirty = True

        db._flush_pending()

        self.assertEqual(json.loads(fake.store["77"]), {"Mod": {"k": "retry"}})
        self.assertFalse(db._redis_dirty)

    def test_exit_flush_logs_redis_error_without_raising(self):
        fake = FakeRedis(execute_errors=[OSError("redis down on exit")])
        db = self.make_redis_db(fake)
        db["Mod"] = {"k": "v"}
        db._redis_dirty = True

        db._flush_pending()

        self.assertTrue(db._redis_dirty)
        self.logger.exception.assert_called_once()

    async def test_exit_flush_when_writes_blocked_cancels_task_and_skips_redis(self):
        fake = FakeRedis()
        db = self.make_redis_db(fake)
        db["Mod"] = {"k": "v"}
        self.assertTrue(db.save())
        pending_task = db._saving_task
        await asyncio.sleep(0)

        db._writes_blocked = True
        db._save_scheduled = True
        db._flush_pending()

        self.assertFalse(db._save_scheduled)
        self.assertIsNone(db._saving_task)
        self.assertEqual(fake.pipeline_calls, 0)
        with self.assertRaises(asyncio.CancelledError):
            await pending_task

    async def test_mid_flight_save_during_redis_write_triggers_second_flush(self):
        fast_asyncio = SimpleNamespace(
            sleep=AsyncMock(return_value=None),
            ensure_future=asyncio.ensure_future,
            get_running_loop=asyncio.get_running_loop,
            current_task=asyncio.current_task,
            Future=asyncio.Future,
        )
        db_cls, ns, _ = make_database_factory({"asyncio": fast_asyncio})
        fake = FakeRedis()
        db = db_cls(SimpleNamespace(tg_id=77))
        db._redis = fake
        db["Mod"] = {"version": "v1"}

        real_run_sync = ns["utils"].run_sync
        calls = 0

        async def intercepting_run_sync(func, *args, **kwargs):
            nonlocal calls
            calls += 1
            if calls == 1:
                # Simulate another save() arriving while v1 is being written
                db["Mod"]["version"] = "v2"
                db.save()
            return await real_run_sync(func, *args, **kwargs)

        ns["utils"].run_sync = intercepting_run_sync

        self.assertTrue(db.save())
        task = db._saving_task
        self.assertIsNotNone(task)
        self.assertTrue(await task)

        self.assertEqual(calls, 2)
        self.assertEqual(json.loads(fake.store["77"]), {"Mod": {"version": "v2"}})
        self.assertFalse(db._redis_dirty)
        self.assertIsNone(db._saving_task)

    def test_exit_flush_after_event_loop_closed_does_not_raise_and_flushes_redis(self):
        fake = FakeRedis()
        db = self.make_redis_db(fake)
        db["Mod"] = {"k": "after-close"}

        loop = asyncio.new_event_loop()
        pending_task = None
        try:
            async def start_save():
                nonlocal pending_task
                self.assertTrue(db.save())
                pending_task = db._saving_task
                await asyncio.sleep(0)

            loop.run_until_complete(start_save())
        finally:
            if pending_task is not None:
                pending_task._log_destroy_pending = False
            loop.close()

        self.assertIsNotNone(pending_task)
        self.assertFalse(pending_task.done())
        self.assertNotIn("77", fake.store)

        # Must NOT raise RuntimeError('Event loop is closed') and must flush synchronously
        db._flush_pending()

        self.assertIsNone(db._saving_task)
        self.assertFalse(db._redis_dirty)
        self.assertEqual(json.loads(fake.store["77"]), {"Mod": {"k": "after-close"}})

    def test_closing_pending_redis_save_coroutine_outside_loop_does_not_raise(self):
        class SuspendOnce:
            def __await__(self):
                yield None

        stub_asyncio = SimpleNamespace(
            sleep=lambda delay: SuspendOnce(),
            current_task=asyncio.current_task,
            Future=asyncio.Future,
        )
        db_cls, _, _ = make_database_factory({"asyncio": stub_asyncio})
        fake = FakeRedis()
        db = db_cls(SimpleNamespace(tg_id=77))
        db._redis = fake
        db["Mod"] = {"k": "v"}

        coro = db._redis_save()
        sentinel = object()
        db._saving_task = sentinel
        # Advance coroutine until it suspends inside `await asyncio.sleep(5)`
        self.assertIsNone(coro.send(None))
        self.assertIs(db._saving_task, sentinel)

        # Closing outside any running loop triggers `finally:` without RuntimeError
        coro.close()
        self.assertIsNone(db._saving_task)

    async def test_exit_flush_cancels_debounced_timer_handle(self):
        fake = FakeRedis()
        db = self.make_redis_db(fake)

        self.assertTrue(db.set("Mod", "k", "debounced"))
        handle = db._save_handle
        self.assertIsNotNone(handle)
        self.assertFalse(handle.cancelled())

        db._flush_pending()

        self.assertTrue(handle.cancelled())
        self.assertIsNone(db._save_handle)
        self.assertEqual(json.loads(fake.store["77"]), {"Mod": {"k": "debounced"}})
        self.assertEqual(fake.execute_calls, 1)
        self.assertIsNone(db._saving_task)

        # Wait past the 0.5s debounce interval to confirm no stray _flush/_redis_save fires
        await asyncio.sleep(0.6)
        self.assertEqual(fake.execute_calls, 1)
        self.assertIsNone(db._saving_task)

    def test_stale_worker_payload_does_not_overwrite_newer_shutdown_flush(self):
        fake = FakeRedis()
        db = self.make_redis_db(fake)
        db["Mod"] = {"version": "v1"}
        stale_payload = json.dumps(db, ensure_ascii=True)
        stale_seq = 1
        db._redis_save_seq = stale_seq

        # Newer shutdown flush writes v2 with seq=2
        db["Mod"] = {"version": "v2"}
        db._redis_dirty = True
        db._flush_pending()
        self.assertEqual(json.loads(fake.store["77"]), {"Mod": {"version": "v2"}})
        self.assertEqual(db._redis_written_seq, 2)

        # Delayed worker thread arrives with stale_payload (seq=1) -> must be skipped
        written = db._redis_save_sync(stale_payload, stale_seq)
        self.assertFalse(written)
        self.assertEqual(json.loads(fake.store["77"]), {"Mod": {"version": "v2"}})

    def test_redis_save_outside_running_loop_flushes_synchronously(self):
        fake = FakeRedis()
        db = self.make_redis_db(fake)
        db["Mod"] = {"sync": True}

        self.assertTrue(db.save())
        self.assertEqual(json.loads(fake.store["77"]), {"Mod": {"sync": True}})
        self.assertFalse(db._redis_dirty)
        self.assertIsNone(db._saving_task)

        # Failed synchronous fallback returns False and keeps _redis_dirty = True
        fake.execute_errors.append(ConnectionError("offline"))
        db["Mod"]["sync"] = False
        self.assertFalse(db.save())
        self.assertTrue(db._redis_dirty)


class HerokuWebSwitchSqliteTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.tmpdir = Path(tempfile.mkdtemp(prefix="ratko-web-switch-"))
        self.addCleanup(shutil.rmtree, self.tmpdir, True)
        self.sessions_dir = self.tmpdir / "sessions"
        self.sessions_dir.mkdir()
        self.loaded_dir = self.tmpdir / "loaded_modules"
        self.loaded_dir.mkdir()

        self.db_cls, self.db_ns, _ = make_database_factory()
        loader_ns = SimpleNamespace(
            Module=object,
            tds=lambda cls: cls,
            command=lambda *a, **kw: (lambda fn: fn),
        )
        web_ns = {
            "asyncio": asyncio,
            "json": json,
            "logging": logging,
            "os": os,
            "string": __import__("string"),
            "time": time,
            "Path": Path,
            "Database": self.db_cls,
            "loader": loader_ns,
            "main": SimpleNamespace(
                BASE_PATH=self.tmpdir,
                SESSIONS_DIR=str(self.sessions_dir),
                generate_inline_bot_username=lambda: "new_inline_bot",
            ),
            "security": SimpleNamespace(__name__="heroku.security"),
            "utils": self.db_ns["utils"],
            "LOADED_MODULES_PATH": self.loaded_dir,
            "logger": Mock(),
            "Message": object,
            "User": object,
            "InlineCall": object,
            "CustomTelegramClient": object,
        }
        self.web_cls = load_definition(
            "heroku/modules/heroku_web.py", "HerokuWebMod", web_ns
        )

    def _make_mod(self, old_id: int = 111, *, redis_client=None):
        db = self.db_cls(SimpleNamespace(tg_id=old_id))
        db._db_file = self.tmpdir / f"config-{old_id}.db"
        if redis_client is not None:
            db._redis = redis_client
        self.addCleanup(db.close)

        old_session = self.sessions_dir / f"ratko-{old_id}.session"
        old_session.write_bytes(b"old-session")

        mod = self.web_cls()
        mod.tg_id = old_id
        mod._db = db
        mod._client = SimpleNamespace(
            session=SimpleNamespace(filename=str(old_session))
        )
        mod._save_switch_session = AsyncMock()
        return mod, db, old_session

    async def test_copy_switch_db_writes_sqlite_snapshot_and_redis(self):
        fake_redis = FakeRedis()
        fake_redis.set = lambda k, v: fake_redis.store.__setitem__(k, v)
        mod, _, _ = self._make_mod(old_id=111, redis_client=fake_redis)

        data = {"heroku.main": {"prefix": "!"}, "Mod": {"x": 42}}
        await mod._copy_switch_db(222, data)

        new_db = self.tmpdir / "config-222.db"
        self.assertTrue(new_db.exists())
        self.assertFalse((self.tmpdir / "config-222.json").exists())
        self.assertEqual(read_sqlite_kv(new_db), data)
        self.assertEqual(stat.S_IMODE(new_db.stat().st_mode), 0o600)
        self.assertEqual(json.loads(fake_redis.store["222"]), data)

    async def test_switch_account_flushes_closes_archives_sqlite_and_legacy_json(self):
        mod, db, _ = self._make_mod(old_id=111)
        db.update(
            {
                "heroku.main": {"k": "v"},
                "heroku.inline": {"bot_token": "secret-tok", "bot_id": 99},
                "heroku.security": {"owner": [111], "all_users": [111]},
            }
        )
        self.assertTrue(db.save())
        # Pending debounced change in memory (unflushed until _switch_account flushes)
        db.set("heroku.main", "pending", "yes")
        # Legacy JSON files for old & new accounts
        old_legacy_json = self.tmpdir / "config-111.json"
        old_legacy_json.write_text('{"legacy": {"old": 1}}', encoding="utf-8")
        new_legacy_json = self.tmpdir / "config-222.json"
        new_legacy_json.write_text('{"legacy": {"new": 2}}', encoding="utf-8")

        new_client = SimpleNamespace(get_me=AsyncMock(return_value=SimpleNamespace(id=222)))
        await mod._switch_account(new_client)

        # Old DB connection was flushed, closed, and write-blocked; exit flusher must NOT recreate it
        self.assertIsNone(db._conn)
        self.assertTrue(db._writes_blocked)
        db._flush_pending()
        self.assertFalse((self.tmpdir / "config-111.db").exists())
        self.assertFalse(old_legacy_json.exists())
        self.assertFalse(new_legacy_json.exists())
        self.assertEqual(len(list(self.tmpdir.glob("config-111.db.bak-switch-*"))), 1)
        self.assertEqual(len(list(self.tmpdir.glob("config-111.json.bak-switch-*"))), 1)
        self.assertEqual(len(list(self.tmpdir.glob("config-222.json.bak-switch-*"))), 1)

        # New SQLite DB contains flushed + sanitized data
        new_db_path = self.tmpdir / "config-222.db"
        self.assertTrue(new_db_path.exists())
        migrated = read_sqlite_kv(new_db_path)
        self.assertEqual(migrated["heroku.main"]["pending"], "yes")
        self.assertIsNone(migrated["heroku.inline"]["bot_token"])
        self.assertNotIn("bot_id", migrated["heroku.inline"])
        self.assertEqual(migrated["heroku.inline"]["custom_bot"], "new_inline_bot")
        self.assertEqual(migrated["heroku.security"]["owner"], [222])

    async def test_switch_account_rollback_restores_old_db_and_removes_new_db(self):
        mod, db, _ = self._make_mod(old_id=111)
        db.update({"heroku.main": {"stay": True}})
        self.assertTrue(db.save())
        old_legacy = self.tmpdir / "config-111.json"
        old_legacy.write_text('{"old": {"a": 1}}', encoding="utf-8")
        # Also create an existing target DB + sidecar for new_id to confirm restoration
        existing_new_db = self.tmpdir / "config-222.db"
        self.db_cls.write_sqlite_snapshot(existing_new_db, {"Prior": {"keep": 1}})

        mod._save_switch_session = AsyncMock(side_effect=RuntimeError("session save boom"))
        new_client = SimpleNamespace(get_me=AsyncMock(return_value=SimpleNamespace(id=222)))

        with self.assertRaises(RuntimeError):
            await mod._switch_account(new_client)

        self.assertFalse(db._writes_blocked)
        self.assertTrue((self.tmpdir / "config-111.db").exists())
        self.assertEqual(read_sqlite_kv(self.tmpdir / "config-111.db"), {"heroku.main": {"stay": True}})
        self.assertTrue(old_legacy.exists())
        self.assertTrue(existing_new_db.exists())
        self.assertEqual(read_sqlite_kv(existing_new_db), {"Prior": {"keep": 1}})
        self.assertEqual(list(self.tmpdir.glob("*.bak-switch-*")), [])

        # Subsequent writes on rolled-back old DB still succeed
        db["heroku.main"]["after_rollback"] = True
        self.assertTrue(db.save())
        self.assertTrue(read_sqlite_kv(self.tmpdir / "config-111.db")["heroku.main"]["after_rollback"])


if __name__ == "__main__":
    unittest.main()
