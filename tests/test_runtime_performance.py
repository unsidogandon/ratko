"""Runtime regression tests without importing the application's startup code."""

import ast
import asyncio
import base64
import collections
import concurrent.futures
import contextlib
import copy
import enum
import functools
import hashlib
import html
import inspect
import json
import logging
import math
import os
import random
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
import weakref

import orjson
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock, mock_open, patch
from urllib.parse import quote


ROOT = Path(__file__).resolve().parent.parent


def _assign_target_id(item):
    """Return the target name of a module-level (annotated) assignment"""
    if isinstance(item, ast.Assign) and len(item.targets) == 1:
        target = item.targets[0]
    elif isinstance(item, ast.AnnAssign) and item.value is not None:
        target = item.target
    else:
        return None
    return target.id if isinstance(target, ast.Name) else None


def load_definition(path, name, namespace):
    """Execute actual source definitions, replacing only external dependencies."""
    node = ast.parse((ROOT / path).read_text())
    export_name = name.split(".")[-1]
    for part in name.split("."):
        node = next(
            item
            for item in node.body
            if getattr(item, "name", None) == part
            or _assign_target_id(item) == part
        )
    for item in ast.walk(node):
        if isinstance(item, (ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef)):
            item.decorator_list = [
                decorator
                for decorator in item.decorator_list
                if isinstance(decorator, ast.Name)
                and decorator.id in {"staticmethod", "classmethod", "property"}
                and item is not node
            ]
    tree = ast.Module(
        body=[
            ast.ImportFrom(
                module="__future__",
                names=[ast.alias(name="annotations")],
                level=0,
            ),
            node,
        ],
        type_ignores=[],
    )
    exec(compile(ast.fix_missing_locations(tree), str(ROOT / path), "exec"), namespace)
    return namespace[export_name]


def is_serializable(value):
    try:
        json.dumps(value)
    except (TypeError, ValueError):
        return False
    return True


class AtomicWriteTest(unittest.TestCase):
    def setUp(self):
        self.namespace = {"os": os, "tempfile": tempfile, "Path": Path}
        self.write = load_definition(
            "heroku/main.py", "_atomic_write_text", self.namespace
        )
        self.directory = Path(tempfile.mkdtemp(prefix="ratko-atomic-"))

    def tearDown(self):
        shutil.rmtree(self.directory, ignore_errors=True)

    def test_bytes_payloads_are_written_verbatim(self):
        target = self.directory / "db.json"
        self.write(target, b'{"a": 1}')
        self.assertEqual(target.read_bytes(), b'{"a": 1}')

    def test_text_payloads_keep_utf8_encoding(self):
        target = self.directory / "config.json"
        self.write(target, '{"тест": "ok"}')
        self.assertEqual(target.read_text(encoding="utf-8"), '{"тест": "ok"}')

    def test_replacement_leaves_no_temporary_files(self):
        target = self.directory / "db.json"
        self.write(target, b"first")
        self.write(target, b"second")
        self.assertEqual(target.read_bytes(), b"second")
        self.assertEqual(list(self.directory.iterdir()), [target])


class DatabasePersistenceTest(unittest.TestCase):
    def setUp(self):
        self.tmpdir = Path(tempfile.mkdtemp(prefix="ratko-db-perf-"))
        self.addCleanup(shutil.rmtree, self.tmpdir, True)
        self.namespace = {
            "asyncio": asyncio,
            "collections": collections,
            "contextlib": contextlib,
            "copy": copy,
            "hashlib": hashlib,
            "json": json,
            "orjson": orjson,
            "os": os,
            "Path": Path,
            "sqlite3": sqlite3,
            "stat": stat,
            "threading": threading,
            "time": time,
            "logger": Mock(),
            "main": SimpleNamespace(_atomic_write_text=Mock()),
            "utils": SimpleNamespace(is_serializable=is_serializable),
            "register_exit_flusher": Mock(),
            "register_secrets": Mock(),
            "register_secret_if_named": Mock(),
        }
        for name in ("PointerList", "PointerDict"):
            load_definition("heroku/pointers.py", name, self.namespace)
        database = load_definition("heroku/database.py", "Database", self.namespace)
        self.db = database(SimpleNamespace(tg_id=1))
        self.db._db_file = self.tmpdir / "config-1.db"
        self.addCleanup(self.db.close)
        self.db.update({"TestMod": {"value": 1, "nested": {"items": [1]}}})

    def _read_db(self) -> dict:
        conn = sqlite3.connect(str(self.db._db_file))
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
        for owner, key, raw in rows:
            result.setdefault(owner, {})[key] = orjson.loads(raw)
        return result

    def test_first_save_writes_sqlite_wal_snapshot(self):
        self.assertTrue(self.db.save())
        self.assertTrue(self.db._db_file.exists())
        self.assertEqual(stat.S_IMODE(self.db._db_file.stat().st_mode), 0o600)
        mode = self.db._conn.execute("PRAGMA journal_mode").fetchone()[0]
        self.assertEqual(mode.lower(), "wal")
        self.assertEqual(self._read_db(), dict(self.db))

    def test_snapshot_matches_stdlib_json_for_non_str_keys(self):
        self.db[12345] = {"inner": {678: "ok"}}
        self.assertTrue(self.db.save())
        written = self._read_db()
        self.assertEqual(written, json.loads(json.dumps(dict(self.db))))
        self.assertEqual(written["12345"]["inner"]["678"], "ok")

    def test_nan_values_are_saved_as_null(self):
        self.db["TestMod"]["value"] = float("nan")
        self.assertTrue(self.db.save())
        written = self._read_db()
        self.assertIsNone(written["TestMod"]["value"])

    def test_datetime_values_are_serialized_natively(self):
        import datetime

        self.db["TestMod"]["value"] = datetime.datetime(2026, 1, 1, 12, 0)
        self.assertTrue(self.db.save())
        written = self._read_db()
        self.assertEqual(written["TestMod"]["value"], "2026-01-01T12:00:00")

    def test_unserializable_values_trigger_revision_restore(self):
        self.assertTrue(self.db.save())
        self.db["TestMod"]["value"] = object()
        with self.assertRaises(RuntimeError):
            self.db.save()
        self.assertEqual(self.db["TestMod"]["value"], 1)

    def test_incremental_single_key_write_does_not_rewrite_untouched_keys(self):
        self.db["OtherMod"] = {"big": [1, 2, 3], "keep": "untouched"}
        self.assertTrue(self.db.save())

        # Track SQLite row writes via a temporary audit table + triggers
        self.db._conn.execute(
            "CREATE TEMP TABLE _write_log (owner TEXT, key TEXT)"
        )
        self.db._conn.execute(
            "CREATE TEMP TRIGGER _log_ins AFTER INSERT ON kv "
            "BEGIN INSERT INTO _write_log VALUES (NEW.owner, NEW.key); END"
        )
        self.db._conn.execute(
            "CREATE TEMP TRIGGER _log_upd AFTER UPDATE ON kv "
            "BEGIN INSERT INTO _write_log VALUES (NEW.owner, NEW.key); END"
        )

        # Also verify orjson.dumps is only called for the single dirty key
        real_dumps = orjson.dumps
        serialized_values = []

        def spy_dumps(obj, **kwargs):
            serialized_values.append(obj)
            return real_dumps(obj, **kwargs)

        self.namespace["orjson"] = SimpleNamespace(
            dumps=spy_dumps,
            loads=orjson.loads,
            JSONDecodeError=orjson.JSONDecodeError,
            OPT_NON_STR_KEYS=orjson.OPT_NON_STR_KEYS,
        )

        loop = Mock()
        self.namespace["asyncio"] = SimpleNamespace(get_running_loop=lambda: loop)
        self.assertTrue(self.db.set("TestMod", "value", 2))
        self.db._flush()

        written_rows = self.db._conn.execute(
            "SELECT owner, key FROM _write_log"
        ).fetchall()
        self.assertEqual(written_rows, [("TestMod", "value")])
        self.assertEqual(serialized_values, [2])
        self.assertEqual(self._read_db()["TestMod"]["value"], 2)
        self.assertEqual(self._read_db()["OtherMod"]["keep"], "untouched")

        # Sync no-loop set() fallback also uses the incremental fast path
        serialized_values.clear()
        self.db._conn.execute("DELETE FROM _write_log")
        self.namespace["asyncio"] = SimpleNamespace(
            get_running_loop=Mock(side_effect=RuntimeError("no loop"))
        )
        self.assertTrue(self.db.set("BrandNewMod", "flag", True))
        self.assertEqual(
            self.db._conn.execute("SELECT owner, key FROM _write_log").fetchall(),
            [("BrandNewMod", "flag")],
        )
        self.assertEqual(serialized_values, [True])
        self.assertEqual(self._read_db()["BrandNewMod"], {"flag": True})

    def test_explicit_save_catches_mixed_dirty_keys_and_nested_edits_and_cancels_timer(self):
        self.db["OtherMod"] = {"items": [1]}
        self.assertTrue(self.db.save())

        handle = Mock()
        loop = Mock()
        loop.call_later.return_value = handle
        self.namespace["asyncio"] = SimpleNamespace(get_running_loop=lambda: loop)

        # Mix a debounced set() with a direct nested mutation on another owner
        self.assertTrue(self.db.set("TestMod", "value", 2))
        self.db["OtherMod"]["items"].append("new")
        self.assertTrue(self.db._save_scheduled)
        self.assertIs(self.db._save_handle, handle)

        # Explicit save() must persist BOTH and cancel the scheduled debounce timer
        self.assertTrue(self.db.save())
        handle.cancel.assert_called_once()
        self.assertFalse(self.db._save_scheduled)
        self.assertIsNone(self.db._save_handle)

        persisted = self._read_db()
        self.assertEqual(persisted["TestMod"]["value"], 2)
        self.assertEqual(persisted["OtherMod"]["items"], [1, "new"])

    def test_base_exception_rolls_back_transaction_and_allows_subsequent_exit_flush(self):
        self.assertTrue(self.db.save())
        self.db["TestMod"]["value"] = 99
        real_conn = self.db._conn

        class InterruptingConn:
            @property
            def in_transaction(self):
                return real_conn.in_transaction

            def execute(self, sql, *args):
                return real_conn.execute(sql, *args)

            def executemany(self, sql, seq):
                raise KeyboardInterrupt("simulated SIGINT")

            def close(self):
                return real_conn.close()

        self.db._conn = InterruptingConn()
        with self.assertRaises(KeyboardInterrupt):
            self.db.save()

        self.assertFalse(real_conn.in_transaction)
        self.assertEqual(self._read_db()["TestMod"]["value"], 1)

        # Subsequent exit flush on the same connection succeeds cleanly
        self.db._conn = real_conn
        self.db._flush_pending()
        self.assertIsNone(self.db._conn)
        self.assertEqual(self._read_db()["TestMod"]["value"], 99)

    def test_failed_rollback_closes_wedged_connection_and_next_save_recovers(self):
        self.assertTrue(self.db.save())
        self.db["TestMod"]["value"] = 42
        real_conn = self.db._conn
        closed = []

        class WedgedConn:
            @property
            def in_transaction(self):
                return real_conn.in_transaction

            def execute(self, sql, *args):
                if sql in ("COMMIT", "ROLLBACK"):
                    raise sqlite3.OperationalError(f"{sql} failed")
                return real_conn.execute(sql, *args)

            def executemany(self, sql, seq):
                return real_conn.executemany(sql, seq)

            def close(self):
                closed.append(True)
                return real_conn.close()

        self.db._conn = WedgedConn()
        self.assertFalse(self.db.save())
        self.assertIsNone(self.db._conn)
        self.assertTrue(closed)
        self.assertEqual(self._read_db()["TestMod"]["value"], 1)

        # Next save opens a fresh connection and persists cleanly
        self.assertTrue(self.db.save())
        self.assertIsNotNone(self.db._conn)
        self.assertEqual(self._read_db()["TestMod"]["value"], 42)

    def test_externally_closed_conn_recovers_without_programming_error(self):
        self.assertTrue(self.db.save())
        self.assertIsNotNone(self.db._conn)

        # Full save path with externally closed connection
        self.db._conn.close()
        self.db["TestMod"]["value"] = 77
        self.assertFalse(self.db.save())
        self.assertIsNone(self.db._conn)
        self.assertEqual(self._read_db()["TestMod"]["value"], 1)

        # Subsequent save reopens and persists cleanly
        self.assertTrue(self.db.save())
        self.assertIsNotNone(self.db._conn)
        self.assertEqual(self._read_db()["TestMod"]["value"], 77)

        # Incremental save path with externally closed connection
        loop = Mock()
        self.namespace["asyncio"] = SimpleNamespace(get_running_loop=lambda: loop)
        self.assertTrue(self.db.set("TestMod", "inc", 88))
        self.db._conn.close()
        self.assertFalse(self.db.save(_incremental=True))
        self.assertIsNone(self.db._conn)
        self.assertNotIn("inc", self._read_db()["TestMod"])

        self.assertTrue(self.db.save(_incremental=True))
        self.assertIsNotNone(self.db._conn)
        self.assertEqual(self._read_db()["TestMod"]["inc"], 88)

    def test_ior_operator_marks_full_sync_and_persists_on_debounced_flush(self):
        self.assertTrue(self.db.save())
        self.assertFalse(self.db._full_sync_needed)

        loop = Mock()
        self.namespace["asyncio"] = SimpleNamespace(get_running_loop=lambda: loop)
        self.assertTrue(self.db.set("TestMod", "value", 2))
        self.assertFalse(self.db._full_sync_needed)

        self.db |= {"PipeMod": {"k": 1}}
        self.assertTrue(self.db._full_sync_needed)

        self.db._flush()
        self.assertFalse(self.db._full_sync_needed)
        persisted = self._read_db()
        self.assertEqual(persisted["TestMod"]["value"], 2)
        self.assertEqual(persisted["PipeMod"], {"k": 1})

    def test_unchanged_periodic_saves_do_not_write_to_sqlite(self):
        self.assertTrue(self.db.save())
        before_changes = self.db._conn.total_changes
        for _ in range(3):
            self.assertTrue(self.db.save())
        self.assertEqual(self.db._conn.total_changes, before_changes)

    def test_direct_nested_changes_and_dict_mutations_are_persisted(self):
        self.assertTrue(self.db.save())
        self.db["TestMod"]["nested"]["items"].append(2)
        self.assertTrue(self.db.save())
        self.assertEqual(self._read_db()["TestMod"]["nested"]["items"], [1, 2])

        self.db["ExtraMod"] = {"temp": True}
        self.assertTrue(self.db.save())
        self.assertEqual(self._read_db()["ExtraMod"], {"temp": True})

        del self.db["ExtraMod"]
        self.assertTrue(self.db.save())
        self.assertNotIn("ExtraMod", self._read_db())

    def test_failed_write_is_retried_even_when_content_is_unchanged(self):
        real_open = self.db._open_sqlite
        self.db._open_sqlite = Mock(side_effect=OSError("test write failure"))
        self.assertFalse(self.db.save())
        self.assertIsNone(self.db._last_saved_data)
        self.db._open_sqlite = real_open
        self.assertTrue(self.db.save())
        self.assertEqual(self._read_db(), dict(self.db))

    def test_failed_changed_write_keeps_the_last_successful_snapshot(self):
        self.assertTrue(self.db.save())
        original_cells = dict(self.db._saved_cells)
        self.db["TestMod"]["value"] = 2

        real_conn = self.db._conn

        class FailingConn:
            def execute(self, sql, *args):
                if sql == "COMMIT":
                    raise sqlite3.OperationalError("test write failure")
                return real_conn.execute(sql, *args)

            def executemany(self, sql, seq):
                return real_conn.executemany(sql, seq)

            def close(self):
                return real_conn.close()

        self.db._conn = FailingConn()
        self.assertFalse(self.db.save())
        self.assertEqual(self.db._saved_cells, original_cells)
        self.assertEqual(self._read_db()["TestMod"]["value"], 1)

        self.db._conn = real_conn
        self.assertTrue(self.db.save())
        self.assertEqual(self._read_db()["TestMod"]["value"], 2)

    def test_read_invalidates_the_saved_snapshot_cache(self):
        self.assertTrue(self.db.save())
        self.db._update_from_read(dict(self.db))
        self.assertIsNone(self.db._last_saved_data)
        self.assertTrue(self.db._full_sync_needed)
        self.assertTrue(self.db.save())
        self.assertEqual(self._read_db(), dict(self.db))

    def test_exit_flush_includes_unscheduled_nested_changes_and_closes(self):
        self.assertTrue(self.db.save())
        self.db["TestMod"]["nested"]["items"].append(2)
        self.assertFalse(self.db._save_scheduled)
        self.db._flush_pending()
        self.assertIsNone(self.db._conn)
        self.assertEqual(self._read_db()["TestMod"]["nested"]["items"], [1, 2])

    def test_exit_flush_skips_writes_on_unchanged_snapshot_and_closes(self):
        self.assertTrue(self.db.save())
        real_conn = self.db._conn
        begin_calls = []

        class SpyConn:
            def execute(self, sql, *args):
                if sql == "BEGIN IMMEDIATE":
                    begin_calls.append(sql)
                return real_conn.execute(sql, *args)

            def executemany(self, sql, seq):
                return real_conn.executemany(sql, seq)

            def close(self):
                return real_conn.close()

        self.db._conn = SpyConn()
        self.db._flush_pending()
        self.assertIsNone(self.db._conn)
        self.assertEqual(begin_calls, [])
        self.assertEqual(self._read_db(), dict(self.db))

    def test_exit_flush_skips_an_uninitialized_database(self):
        del self.db._db_file
        self.db._flush_pending()
        self.assertIsNone(self.db._conn)
        self.assertFalse((self.tmpdir / "config-1.db").exists())

    def test_debounce_coalesces_changes_and_exit_flush_avoids_a_second_write(self):
        handle = Mock()
        loop = Mock()
        loop.call_later.return_value = handle
        self.namespace["asyncio"] = SimpleNamespace(get_running_loop=lambda: loop)
        self.db.set("TestMod", "first", 1)
        self.db.set("TestMod", "second", 2)
        loop.call_later.assert_called_once_with(0.5, self.db._flush)
        self.db._flush_pending()
        handle.cancel.assert_called_once()
        self.assertIsNone(self.db._conn)
        self.assertEqual(self._read_db()["TestMod"]["first"], 1)
        self.assertEqual(self._read_db()["TestMod"]["second"], 2)

        # Even if a stale timer callback fired afterwards, zero SQLite writes occur
        self.db._open_sqlite = Mock(side_effect=AssertionError("should not reopen DB"))
        loop.call_later.call_args.args[1]()
        self.db._open_sqlite.assert_not_called()

    def test_pointer_updates_are_saved(self):
        loop = Mock()
        self.namespace["asyncio"] = SimpleNamespace(get_running_loop=lambda: loop)
        self.db.pointer("TestMod", "nested", {}).update({"extra": True})
        self.db._flush_pending()
        self.assertTrue(self._read_db()["TestMod"]["nested"]["extra"])

    def test_redis_is_not_short_circuited_by_the_local_snapshot_cache(self):
        self.db._redis = object()
        self.db._saving_task = object()
        self.db._last_saved_data = json.dumps(self.db)
        self.assertTrue(self.db.save())
        self.assertFalse(self.db._db_file.exists())

    def test_get_nocopy_returns_the_stored_object_without_copying(self):
        value = {"list": [1, 2]}
        self.db["TestMod"]["value"] = value
        self.assertIs(self.db.get_nocopy("TestMod", "value"), value)
        copied = self.db.get("TestMod", "value")
        self.assertIsNot(copied, value)
        self.assertEqual(copied, value)

    def test_get_nocopy_returns_the_default_for_missing_keys(self):
        self.assertIsNone(self.db.get_nocopy("TestMod", "missing"))
        self.assertEqual(
            self.db.get_nocopy("TestMod", "missing", "fallback"), "fallback"
        )

    def test_redis_revision_history_is_capped_at_two(self):
        self.db._redis = object()
        self.db._saving_task = object()
        for value in (1, 2, 3, 4):
            self.db["TestMod"]["value"] = value
            self.db._next_revision_call = 0
            self.assertTrue(self.db.save())
        self.assertEqual(len(self.db._revisions), 2)
        self.assertEqual(
            json.loads(self.db._revisions[-1])["TestMod"]["value"], 4
        )
        self.assertEqual(
            json.loads(self.db._revisions[0])["TestMod"]["value"], 3
        )


class EntityCacheTest(unittest.TestCase):
    def setUp(self):
        self.namespace = {"time": time}
        for name in (
            "_HEROKU_CACHE_LIMIT",
            "_clone_cached",
            "_put_bounded",
            "_put_perms_bucket",
        ):
            load_definition("heroku/tl_cache.py", name, self.namespace)
        for name in (
            "CacheRecordEntity",
            "CacheRecordPerms",
            "CacheRecordFullChannel",
            "CacheRecordFullUser",
        ):
            load_definition("heroku/types.py", name, self.namespace)

    def test_clone_cached_produces_an_independent_shallow_copy(self):
        class Fake:
            def __init__(self):
                self.field = "value"
                self.nested = {"list": [1]}

        original = Fake()
        clone = self.namespace["_clone_cached"](original)
        self.assertIsNot(clone, original)
        self.assertIsInstance(clone, Fake)
        self.assertEqual(clone.field, "value")
        clone.field = "changed"
        self.assertEqual(original.field, "value")
        # nested fields stay shared (documented contract)
        self.assertIs(clone.nested, original.nested)

    def test_clone_cached_works_on_real_tl_objects(self):
        from herokutl.tl.types import User

        user = User.__new__(User)
        user.id = 42
        user.phone = "+70000000000"
        clone = self.namespace["_clone_cached"](user)
        self.assertIsInstance(clone, User)
        self.assertEqual(clone.id, 42)
        self.assertEqual(clone.phone, "+70000000000")
        clone.phone = "changed"
        self.assertEqual(user.phone, "+70000000000")

    def test_put_bounded_evicts_oldest_keys_over_the_cap(self):
        self.namespace["_HEROKU_CACHE_LIMIT"] = 8
        put = self.namespace["_put_bounded"]
        cache = {}
        for key in range(12):
            put(cache, key, f"record-{key}")
        self.assertEqual(len(cache), 8)
        self.assertIn(11, cache)
        self.assertIn(10, cache)
        self.assertNotIn(0, cache)

    def test_perms_buckets_reuse_and_bound_the_outer_cache(self):
        self.namespace["_HEROKU_CACHE_LIMIT"] = 8
        put_bucket = self.namespace["_put_perms_bucket"]
        outer = {}
        first = put_bucket(outer, "entity")
        first["user"] = "record"
        # same entity key -> the very same bucket, no re-creation
        self.assertIs(put_bucket(outer, "entity"), first)
        self.assertEqual(outer["entity"], {"user": "record"})

        for key in range(12):
            put_bucket(outer, key)["user"] = key
        # the outer (entity-keyed) dict is bounded; buckets age out as units
        self.assertLessEqual(len(outer), 8)
        self.assertIn(11, outer)
        self.assertNotIn("entity", outer)
        self.assertNotIn(0, outer)

    def test_cache_records_store_objects_without_copying(self):
        entity = SimpleNamespace(id=1)
        record = self.namespace["CacheRecordEntity"](123, entity, 300)
        self.assertIs(record.entity, entity)
        self.assertIs(record._hashable_entity, 123)
        self.assertFalse(record.expired)

        perms = SimpleNamespace(is_admin=True)
        perms_record = self.namespace["CacheRecordPerms"](1, 2, perms, 300)
        self.assertIs(perms_record.perms, perms)
        self.assertIs(perms_record._hashable_user, 2)

    def test_full_records_are_hashable(self):
        channel_record = self.namespace["CacheRecordFullChannel"](1, object(), 300)
        user_record = self.namespace["CacheRecordFullUser"](2, object(), 300)
        self.assertEqual(hash(channel_record), hash(channel_record))
        self.assertEqual(hash(user_record), hash(user_record))
        self.assertEqual(channel_record, channel_record)
        self.assertEqual(user_record, user_record)


class TaskFactoryTest(unittest.TestCase):
    def setUp(self):
        self.namespace = {
            "asyncio": asyncio,
            "os": os,
            "sys": sys,
            "__file__": str(ROOT / "heroku" / "main.py"),
        }
        self.namespace["_code_name"] = load_definition(
            "heroku/main.py", "_code_name", self.namespace
        )
        for name in ("_ASYNCIO_PREFIX", "_INTERNAL_WRAPPER_PATH"):
            self.namespace[name] = load_definition(
                "heroku/main.py", name, self.namespace
            )
        self.factory = load_definition(
            "heroku/main.py", "_task_factory", self.namespace
        )

    def test_task_origin_is_captured_from_a_single_frame(self):
        async def coro():
            return None

        loop = asyncio.new_event_loop()

        def creator():
            return self.factory(loop, coro())

        try:
            task = creator()
            self.assertEqual(len(task._ratko_created_at), 1)
            self.assertIn("test_task_origin", task._ratko_created_at[0])
            self.assertTrue(str(task.get_name()).startswith("ratko:"))
            task.cancel()
            try:
                loop.run_until_complete(task)
            except asyncio.CancelledError:
                pass
        finally:
            loop.close()

    def test_task_origin_skips_asyncio_internals(self):
        async def coro():
            return None

        # Install the production task-tracking wrapper (idempotent), the
        # same one heroku.main installs, so the origin walk is exercised
        # end-to-end: factory <- create_task <- wrapper <- ensure_future
        # <- creator
        tracking_namespace = {"asyncio": asyncio}
        tracking_namespace["_background_tasks"] = load_definition(
            "heroku/_internal.py", "_background_tasks", tracking_namespace
        )
        load_definition(
            "heroku/_internal.py", "_track_task", tracking_namespace
        )
        install_task_tracking = load_definition(
            "heroku/_internal.py", "install_task_tracking", tracking_namespace
        )
        install_task_tracking()

        loop = asyncio.new_event_loop()
        loop.set_task_factory(self.factory)

        def creator():
            return asyncio.ensure_future(coro(), loop=loop)

        try:
            task = creator()
            self.assertEqual(len(task._ratko_created_at), 1)
            # asyncio and tracking-wrapper frames must be skipped: the
            # origin is the code that created the task, not the machinery
            self.assertNotIn("asyncio", task._ratko_created_at[0])
            self.assertNotIn("_internal.py", task._ratko_created_at[0])
            self.assertIn("creator", task._ratko_created_at[0])
            task.cancel()
            try:
                loop.run_until_complete(task)
            except asyncio.CancelledError:
                pass
        finally:
            loop.set_task_factory(None)
            loop.close()


class UserPrefixesTest(unittest.TestCase):
    def setUp(self):
        self.namespace = {}
        self.normalize = load_definition(
            "heroku/utils/args.py", "normalize_prefixes", self.namespace
        )
        self.namespace["normalize_prefixes"] = self.normalize
        self.user_prefixes = load_definition(
            "heroku/utils/args.py", "user_prefixes", self.namespace
        )

    @staticmethod
    def make_db(**values):
        return SimpleNamespace(
            get_nocopy=lambda owner, key, default=None: values.get(key, default)
        )

    def test_empty_db_falls_back_to_the_dot_prefix(self):
        self.assertEqual(self.user_prefixes(self.make_db(), "heroku.main"), ["."])

    def test_single_prefix_layout_and_multi_prefix_priority(self):
        match = load_definition("heroku/utils/args.py", "match_prefix", self.namespace)
        layout = str.maketrans("a", "ф")
        db = self.make_db(command_prefix="a", command_prefixes={"42": []})
        prefixes = self.user_prefixes(db, "heroku.main", 42, 1)
        self.assertEqual(match("фhelp", prefixes, layout), ("a", True))
        self.assertEqual(match("ahelp", prefixes, layout), ("a", False))
        self.assertEqual(match("help", prefixes, layout), (None, False))
        self.assertEqual(match("aahelp", ["a", "aa"], layout), ("aa", False))
        self.assertEqual(match("фhelp", ["a", "ф"], layout), ("ф", False))
        self.assertEqual(self.user_prefixes(self.make_db(command_prefix=""), "ns"), ["."])

    def test_primary_and_alias_prefixes_are_combined_and_deduplicated(self):
        db = self.make_db(command_prefix="!", command_prefix_aliases=[".", "!", ""])
        self.assertEqual(self.user_prefixes(db, "heroku.main"), ["!", "."])

    def test_personal_prefixes_win_for_other_users(self):
        db = self.make_db(command_prefix=".", command_prefixes={"42": ["/", "/"]})
        self.assertEqual(self.user_prefixes(db, "heroku.main", 42, 1), ["/"])
        self.assertEqual(self.user_prefixes(db, "heroku.main", 1, 1), ["."])

    def test_other_users_without_personal_prefixes_get_the_defaults(self):
        db = self.make_db(command_prefix="!", command_prefixes={})
        self.assertEqual(self.user_prefixes(db, "heroku.main", 42, 1), ["!"])

    def test_duck_typed_dbs_without_get_nocopy_still_work(self):
        values = {"command_prefix": "!", "command_prefix_aliases": ["."]}
        db = SimpleNamespace(
            get=lambda owner, key, default=None: values.get(key, default)
        )
        self.assertEqual(self.user_prefixes(db, "heroku.main"), ["!", "."])


class RedactPipelineTest(unittest.TestCase):
    def setUp(self):
        self.namespace = {
            "base64": base64,
            "html": html,
            "quote": quote,
            "re": re,
        }
        for name in (
            "_secrets",
            "_secrets_sorted",
            "_SECRET_NAMES_PATTERN",
            "_secret_names",
            "_PRIVATE_KEY_RE",
            "_BOT_LIKE_TOKEN_RE",
            "_API_TOKEN_RE",
            "_AUTH_HEADER_RE",
            "_URL_CREDENTIALS_RE",
            "_KEY_VALUE_SECRET_RE",
            "register_secret",
            "redact",
        ):
            load_definition("heroku/_internal.py", name, self.namespace)

    def test_registered_secrets_are_redacted(self):
        register, redact = self.namespace["register_secret"], self.namespace["redact"]
        register("short-secret")
        register("a-much-longer-secret-value")
        self.assertEqual(
            redact("a-much-longer-secret-value and short-secret"),
            "[REDACTED] and [REDACTED]",
        )

    def test_secret_registration_updates_the_sorted_cache(self):
        self.namespace["register_secret"]("another-secret-value")
        self.assertIn("another-secret-value", self.namespace["_secrets_sorted"])
        self.assertEqual(
            self.namespace["_secrets_sorted"],
            sorted(self.namespace["_secrets"], key=len, reverse=True),
        )

    def test_pattern_based_redaction_still_works(self):
        redact = self.namespace["redact"]
        token = "123456:" + "a" * 29 + "-"
        self.assertEqual(redact(f"/bot{token}/getMe"), "/bot[REDACTED]/getMe")
        self.assertEqual(redact('apiKey="foo\\" bar"'), 'apiKey=[REDACTED]')
        self.assertEqual(redact("string_session: sensitive"), "string_session: [REDACTED]")
        self.assertEqual(
            redact("pk = 123456:ABCDEF-ghijklmnopqrstuvwxyz123456"),
            "pk = [REDACTED]",
        )
        self.assertEqual(redact("key sk-abcdefghijklmnopqrst"), "key [REDACTED]")
        self.assertEqual(
            redact("Header: Bearer abc123xyz"), "Header: Bearer [REDACTED]"
        )
        self.assertEqual(
            redact("db at postgres://user:pass@host/db"),
            "db at postgres://[REDACTED]@host/db",
        )
        self.assertEqual(redact("password: hunter2"), "password: [REDACTED]")
        self.assertIn(
            "[REDACTED PRIVATE KEY]",
            redact("-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----"),
        )


class _CallerModuleBase:
    """namespace stand-in for heroku.types.Module"""


class _ProbeModule(_CallerModuleBase):
    """First Module subclass in this test module's globals"""

    def _probe_frame(self):
        ...


_FIND_CALLER_HOLDER: dict = {}


def _probe_frame():
    return _FIND_CALLER_HOLDER["find_caller"]()


class FindCallerTest(unittest.TestCase):
    def setUp(self):
        self.namespace = {
            "inspect": inspect,
            "sys": sys,
            "Module": _CallerModuleBase,
        }
        self.cache = load_definition(
            "heroku/utils/entity.py", "_module_classes_cache", self.namespace
        )
        self.namespace["_MODULE_CLASSES_CACHE_LIMIT"] = load_definition(
            "heroku/utils/entity.py", "_MODULE_CLASSES_CACHE_LIMIT", self.namespace
        )
        self.module_class_of_globals = load_definition(
            "heroku/utils/entity.py", "_module_class_of_globals", self.namespace
        )
        self.find_caller = load_definition(
            "heroku/utils/entity.py", "find_caller", self.namespace
        )

    @staticmethod
    def frame(f_globals, co_name="function", f_locals=None):
        return SimpleNamespace(
            f_globals=f_globals,
            f_locals=f_locals or {},
            f_code=SimpleNamespace(co_name=co_name),
        )

    def test_module_frame_resolves_to_the_same_named_method(self):
        class MyMod(_CallerModuleBase):
            def probe(self):
                ...

        frame = self.frame({"MyMod": MyMod}, co_name="probe")
        self.assertIs(self.find_caller(stack=[frame]), MyMod.probe)

    def test_first_module_frame_wins_over_later_ones(self):
        class First(_CallerModuleBase):
            def anything(self):
                ...

        class Second(_CallerModuleBase):
            def anything(self):
                ...

        frames = [
            self.frame({"Second": Second}, co_name="anything"),
            self.frame({"First": First}, co_name="anything"),
        ]
        self.assertIs(self.find_caller(stack=frames), Second.anything)

    def test_future_dispatcher_fallback_returns_the_dispatched_func(self):
        sentinel = object()
        frame = self.frame(
            {"CommandDispatcher": object},
            co_name="future_dispatcher",
            f_locals={"func": sentinel},
        )
        self.assertIs(self.find_caller(stack=[frame]), sentinel)

    def test_no_matches_return_none(self):
        self.assertIsNone(self.find_caller(stack=[self.frame({})]))

    def test_truthy_non_list_stack_matches_nothing(self):
        self.assertIsNone(self.find_caller(stack="not-a-stack"))

    def test_cache_is_keyed_per_globals_dict(self):
        class First(_CallerModuleBase):
            def probe(self):
                ...

        class Second(_CallerModuleBase):
            def probe(self):
                ...

        first_globals = {"First": First}
        second_globals = {"Second": Second}
        self.assertIs(
            self.find_caller(stack=[self.frame(first_globals, "probe")]), First.probe
        )
        self.assertIs(
            self.find_caller(stack=[self.frame(second_globals, "probe")]), Second.probe
        )
        self.assertIs(
            self.find_caller(stack=[self.frame(first_globals, "probe")]), First.probe
        )
        self.assertIs(self.module_class_of_globals(first_globals), First)
        self.assertIsNone(self.module_class_of_globals({}))

    def test_real_stack_capture_resolves_module_functions(self):
        _FIND_CALLER_HOLDER["find_caller"] = self.find_caller
        self.assertIs(_probe_frame(), _ProbeModule._probe_frame)


class ConfigAutosaverTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.config_type = type("ModuleConfig", (), {})
        self.library_type = type("Library", (), {})
        save_config = load_definition(
            "heroku/loader.py", "save_module_config",
            {"ModuleConfig": self.config_type, "Library": self.library_type},
        )
        self.autosave = load_definition(
            "heroku/modules/loader.py",
            "LoaderMod._config_autosaver",
            {"loader": SimpleNamespace(save_module_config=save_config)},
        )
        self.save_config = save_config
        self.db = Mock()
        self.loader = SimpleNamespace(
            allmodules=SimpleNamespace(modules=[], libraries=[]), _db=self.db
        )

    def make_module(self, *, library=False, marked=True):
        module = self.library_type() if library else SimpleNamespace()
        module.config = self.config_type()
        module.config._config = {
            name: SimpleNamespace(value=value, **({"_save_marker": True} if marked else {}))
            for name, value in (("first", 1), ("second", 2))
        }
        module.pointer = Mock(return_value=Mock())
        module._lib_pointer = Mock(return_value=Mock())
        return module

    async def test_module_config_is_saved_once_per_batch(self):
        module = self.make_module()
        self.loader.allmodules.modules.append(module)
        await self.autosave(self.loader)
        module.pointer.assert_called_once_with("__config__", {})
        module.pointer.return_value.update.assert_called_once_with({"first": 1, "second": 2})
        self.assertFalse(hasattr(module.config._config["first"], "_save_marker"))
        self.db.save.assert_called_once_with(_incremental=True)

    async def test_restore_discards_old_pending_settings_before_restart(self):
        module = self.make_module()
        self.save_config(module, discard=True)
        self.assertFalse(self.save_config(module))
        module.pointer.assert_not_called()

    async def test_library_config_uses_its_own_pointer(self):
        module = self.make_module(library=True)
        self.loader.allmodules.libraries.append(module)
        await self.autosave(self.loader)
        module._lib_pointer.assert_called_once_with("__config__", {})
        module.pointer.assert_not_called()

    async def test_clean_config_keeps_the_legacy_database_check(self):
        module = self.make_module(marked=False)
        self.loader.allmodules.modules.append(module)
        for _ in range(19):
            await self.autosave(self.loader)
        module.pointer.assert_not_called()
        self.db.save.assert_not_called()
        await self.autosave(self.loader)
        self.db.save.assert_called_once()

    async def test_failed_pointer_write_does_not_discard_save_markers(self):
        module = self.make_module()
        module.pointer.return_value.update.side_effect = ValueError("invalid config")
        self.loader.allmodules.modules.append(module)
        with self.assertRaises(ValueError):
            await self.autosave(self.loader)
        self.assertTrue(module.config._config["first"]._save_marker)
        self.assertTrue(module.config._config["second"]._save_marker)


class LoggingCallerTest(unittest.TestCase):
    def setUp(self):
        self.namespace = {"sys": sys, "logging": logging, "asyncio": asyncio}
        self.find_caller = load_definition(
            "heroku/log.py", "_get_logging_caller", self.namespace
        )

    def test_nested_logging_preserves_the_account_tag(self):
        _heroku_client_id_logging_tag = 12345

        def nested():
            return self.find_caller()

        self.assertEqual(nested(), _heroku_client_id_logging_tag)

    def test_nearest_account_tag_wins(self):
        _heroku_client_id_logging_tag = 12345

        def nested():
            _heroku_client_id_logging_tag = 67890
            return self.find_caller(), _heroku_client_id_logging_tag

        self.assertEqual(nested(), (67890, 67890))
        self.assertEqual(_heroku_client_id_logging_tag, 12345)

    def test_non_integer_tags_are_ignored(self):
        _heroku_client_id_logging_tag = "not an account"
        self.assertIsNone(self.find_caller())
        self.assertIsInstance(_heroku_client_id_logging_tag, str)

    def test_missing_frame_support_does_not_break_logging(self):
        self.namespace["sys"] = SimpleNamespace(_getframe=Mock(side_effect=AttributeError))
        self.assertIsNone(self.find_caller())

    def test_emit_routes_logs_without_inspect_stack(self):
        stack = Mock(side_effect=AssertionError("inspect.stack must not be used"))
        self.namespace["inspect"] = SimpleNamespace(stack=stack)
        handler_type = load_definition("heroku/log.py", "TelegramLogsHandler", self.namespace)
        handler = handler_type([logging.NullHandler()], 10)
        handler.tg_level = logging.CRITICAL + 1
        handler.setLevel(-1)
        _heroku_client_id_logging_tag = 12345
        record = logging.LogRecord("test", logging.DEBUG, __file__, 1, "message", (), None)
        try:
            handler.emit(record)
            self.assertEqual(record.heroku_caller, _heroku_client_id_logging_tag)
            self.assertEqual(handler.dumps(client_id=12345), ["message"])
            self.assertEqual(handler.dumps(client_id=67890), [])
            stack.assert_not_called()
        finally:
            handler.close()


class GitPollerTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        run_sync = load_definition(
            "heroku/utils/other.py", "run_sync", {"asyncio": asyncio, "functools": functools}
        )
        self.namespace = {
            "NO_GIT": False,
            "utils": SimpleNamespace(run_sync=run_sync),
        }
        self.poller = load_definition(
            "heroku/modules/updater.py", "UpdaterMod.poller", self.namespace
        )
        self.module = SimpleNamespace(
            config={"GIT_BRANCH": "test", "disable_notifications": True, "autoupdate": False},
            _pending=None,
            _log_git_poll_error=Mock(),
        )

    async def test_git_poll_runs_outside_the_event_loop(self):
        thread_ids = []

        def state(branch):
            thread_ids.append(threading.get_ident())
            self.assertEqual(branch, "test")
            return "current", "pending", False

        self.module._get_update_state = state
        await self.poller(self.module)
        self.assertNotEqual(thread_ids[0], threading.get_ident())
        self.assertEqual(self.module._pending, "pending")

    async def test_branch_changes_discard_stale_poll_results(self):
        started = threading.Event()
        release = threading.Event()

        def state(branch):
            started.set()
            if not release.wait(3):
                raise TimeoutError("test worker timed out")
            return "current", "old-branch-pending", False

        self.module._get_update_state = state
        task = asyncio.create_task(self.poller(self.module))
        try:
            self.assertTrue(await asyncio.wait_for(asyncio.to_thread(started.wait, 2), 3))
            self.module.config["GIT_BRANCH"] = "main"
        finally:
            release.set()
            await task
        self.assertIsNone(self.module._pending)

    async def test_poll_errors_keep_existing_error_handling(self):
        error = OSError("test Git error")
        self.module._get_update_state = Mock(side_effect=error)
        await self.poller(self.module)
        self.module._log_git_poll_error.assert_called_once_with(error)

    async def test_no_git_skips_the_worker(self):
        self.namespace["NO_GIT"] = True
        self.module._get_update_state = Mock()
        await self.poller(self.module)
        self.module._get_update_state.assert_not_called()

    def test_poller_loop_interval_matches_git_fetch_interval(self):
        tree = ast.parse((ROOT / "heroku/modules/updater.py").read_text())
        updater_cls = next(
            node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == "UpdaterMod"
        )
        fetch_interval = next(
            ast.literal_eval(stmt.value)
            for stmt in updater_cls.body
            if isinstance(stmt, ast.Assign)
            and any(isinstance(t, ast.Name) and t.id == "_GIT_FETCH_INTERVAL" for t in stmt.targets)
        )
        poller_def = next(
            stmt
            for stmt in updater_cls.body
            if isinstance(stmt, ast.AsyncFunctionDef) and stmt.name == "poller"
        )
        loop_dec = next(
            dec
            for dec in poller_def.decorator_list
            if isinstance(dec, ast.Call)
            and isinstance(dec.func, ast.Attribute)
            and dec.func.attr == "loop"
        )
        interval_kw = next(kw for kw in loop_dec.keywords if kw.arg == "interval")
        self.assertEqual(ast.literal_eval(interval_kw.value), 300)
        self.assertEqual(ast.literal_eval(interval_kw.value), fetch_interval)


class PlatformMetricsTest(unittest.TestCase):
    def setUp(self):
        self.clock = [100.0]
        self.pid = [1000]
        self.platform_name = "linux"
        self.time_mod = SimpleNamespace(
            monotonic=lambda: self.clock[0],
            time=lambda: 2000.0,
        )
        self.os_mod = SimpleNamespace(
            getpid=lambda: self.pid[0],
            scandir=os.scandir,
            path=os.path,
        )
        self.sys_mod = SimpleNamespace(platform=self.platform_name)
        self.ns = {
            "contextlib": contextlib,
            "math": math,
            "os": self.os_mod,
            "sys": self.sys_mod,
            "threading": threading,
            "time": self.time_mod,
        }
        for name in (
            "_PROC_ROOT",
            "_RAM_LOCK",
            "_ram_proc",
            "_ram_proc_pid",
            "_CPU_LOCK",
            "_CPU_MIN_INTERVAL",
            "_cpu_proc",
            "_cpu_proc_pid",
            "_cpu_last_sample_ts",
            "_cpu_last_host_times",
            "_cpu_cached_bot",
            "_cpu_cached_host",
            "_cpu_primed",
            "_clamp_percent",
            "_get_logical_cpus",
            "_read_host_cpu_times",
            "_rss_bytes",
            "_get_ram_process",
            "_iter_linux_child_pids",
            "get_ram_usage",
            "prime_cpu_stats",
            "get_cpu_stats",
            "get_cpu_usage",
        ):
            load_definition("heroku/utils/platform.py", name, self.ns)

    def _make_fake_psutil(
        self,
        *,
        proc_values=None,
        host_values=None,
        host_cpu_times=None,
        logical_cpus=4,
        cpu_count_error=None,
        host_error=None,
        proc_times=None,
        create_time=None,
        rss_by_pid=None,
        children_by_pid=None,
    ):
        class NoSuchProcess(Exception):
            pass

        class AccessDenied(Exception):
            pass

        proc_iter = iter(proc_values if proc_values is not None else [0.0])
        host_iter = iter(host_values if host_values is not None else [0.0])
        host_times_iter = iter(host_cpu_times) if host_cpu_times is not None else None
        created_procs = []
        proc_calls = []
        host_calls = []

        def fake_host_cpu_percent(*, interval=0.1):
            host_calls.append(interval)
            if host_error is not None:
                raise host_error
            return next(host_iter)

        def fake_host_cpu_times():
            if host_error is not None:
                raise host_error
            if host_times_iter is None:
                raise AttributeError("no cpu_times")
            return next(host_times_iter)

        def fake_cpu_count(logical=True):
            if cpu_count_error is not None:
                raise cpu_count_error
            return logical_cpus

        class FakeProcess:
            def __init__(self, pid):
                self.pid = pid
                created_procs.append(pid)

            def cpu_percent(self, *, interval=0.1):
                proc_calls.append((self.pid, interval))
                return next(proc_iter)

            def cpu_times(self):
                if proc_times is None:
                    raise AttributeError("no cpu_times")
                return proc_times

            def create_time(self):
                if create_time is None:
                    raise AttributeError("no create_time")
                return create_time

            def memory_info(self):
                val = (rss_by_pid or {}).get(self.pid, 0)
                if isinstance(val, BaseException):
                    raise val
                return SimpleNamespace(rss=val)

            def children(self, recursive=False):
                return list((children_by_pid or {}).get(self.pid, []))

        fake_psutil = SimpleNamespace(
            Process=FakeProcess,
            cpu_percent=fake_host_cpu_percent,
            cpu_times=fake_host_cpu_times,
            cpu_count=Mock(side_effect=fake_cpu_count),
            NoSuchProcess=NoSuchProcess,
            AccessDenied=AccessDenied,
        )
        return fake_psutil, created_procs, proc_calls, host_calls

    def test_cpu_sampler_non_blocking_normalizes_and_caches_within_window(self):
        fake_psutil, _, proc_calls, host_calls = self._make_fake_psutil(
            proc_values=[0.0, 100.0, 20.0],
            host_values=[0.0, 42.5, 10.0],
            logical_cpus=4,
        )
        with patch.dict(sys.modules, {"psutil": fake_psutil}):
            self.ns["prime_cpu_stats"]()
            self.assertEqual(proc_calls, [(1000, None)])
            self.assertEqual(host_calls, [None])

            # Within < 1.0s window: returns cached values with zero psutil calls
            self.clock[0] = 100.4
            self.assertEqual(self.ns["get_cpu_stats"](), (0.0, 0.0))
            self.assertEqual(len(proc_calls), 1)
            self.assertEqual(len(host_calls), 1)

            # After >= 1.0s window: refreshes and normalizes bot CPU by logical_cpus
            self.clock[0] = 101.0
            self.assertEqual(self.ns["get_cpu_stats"](), (25.0, 42.5))
            self.assertEqual(self.ns["get_cpu_usage"](), "25.00")
            self.assertNotIn("%", self.ns["get_cpu_usage"]())

            # Still within < 1.0s of 101.0: cached, no extra calls
            self.clock[0] = 101.9
            self.assertEqual(self.ns["get_cpu_stats"](), (25.0, 42.5))
            self.assertEqual(len(proc_calls), 2)
            self.assertEqual(len(host_calls), 2)

            # After >= 1.0s again: refreshes again
            self.clock[0] = 102.0
            self.assertEqual(self.ns["get_cpu_stats"](), (5.0, 10.0))
            self.assertTrue(all(interval is None for _, interval in proc_calls))
            self.assertTrue(all(interval is None for interval in host_calls))

    def test_cpu_sampler_cross_thread_host_times_delta(self):
        CPUTimes = collections.namedtuple("scputimes", ["user", "system", "idle", "iowait"])
        fake_psutil, _, proc_calls, host_calls = self._make_fake_psutil(
            proc_values=[0.0, 40.0, 80.0],
            host_cpu_times=[
                CPUTimes(user=15.0, system=5.0, idle=75.0, iowait=5.0),   # busy=20, total=100 -> 20%
                CPUTimes(user=22.0, system=8.0, idle=85.0, iowait=5.0),   # delta busy=10, total=20 -> 50%
                CPUTimes(user=24.0, system=9.0, idle=92.0, iowait=5.0),   # delta busy=3, total=10 -> 30%
            ],
            logical_cpus=4,
            proc_times=SimpleNamespace(user=8.0, system=2.0),
            create_time=1900.0,
        )
        with patch.dict(sys.modules, {"psutil": fake_psutil}):
            # Main thread unprimed: boot-average host CPU (non-zero!) & lifetime bot CPU
            self.assertEqual(self.ns["get_cpu_stats"](), (2.5, 20.0))
            self.assertEqual(host_calls, [])

            # Worker thread after >= 1.0s: rolling delta via shared _cpu_last_host_times
            self.clock[0] = 101.5
            with concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
                worker_stats = pool.submit(self.ns["get_cpu_stats"]).result()
            self.assertEqual(worker_stats, (10.0, 50.0))

            # Back on main thread after >= 1.0s: continues rolling delta cleanly
            self.clock[0] = 103.0
            self.assertEqual(self.ns["get_cpu_stats"](), (20.0, 30.0))
            self.assertEqual(host_calls, [])
            self.assertTrue(all(interval is None for _, interval in proc_calls))

    def test_prime_cpu_stats_is_idempotent_for_same_pid(self):
        CPUTimes = collections.namedtuple("scputimes", ["user", "system", "idle", "iowait"])
        fake_psutil, created_procs, proc_calls, _ = self._make_fake_psutil(
            proc_values=[0.0, 60.0],
            host_cpu_times=[
                CPUTimes(user=10.0, system=0.0, idle=90.0, iowait=0.0),
                CPUTimes(user=15.0, system=5.0, idle=100.0, iowait=0.0),
            ],
            logical_cpus=2,
        )
        with patch.dict(sys.modules, {"psutil": fake_psutil}):
            self.ns["prime_cpu_stats"]()
            first_ts = self.ns["_cpu_last_sample_ts"]
            self.assertEqual(created_procs, [1000])
            self.assertEqual(len(proc_calls), 1)

            # Second prime_cpu_stats() on same PID is a no-op (does not reset timestamp/deltas)
            self.clock[0] = 100.8
            self.ns["prime_cpu_stats"]()
            self.assertEqual(self.ns["_cpu_last_sample_ts"], first_ts)
            self.assertEqual(created_procs, [1000])
            self.assertEqual(len(proc_calls), 1)

            # Sampling at 101.0 uses original baseline from 100.0
            self.clock[0] = 101.0
            self.assertEqual(self.ns["get_cpu_stats"](), (30.0, 50.0))

    def test_cpu_sampler_handles_unprimed_pid_change_clamping_and_errors(self):
        fake_psutil, created_procs, proc_calls, host_calls = self._make_fake_psutil(
            proc_values=[0.0, 600.0, 0.0],
            host_values=[15.0, 140.0, 22.0],
            logical_cpus=4,
            proc_times=SimpleNamespace(user=8.0, system=2.0),
            create_time=1900.0,  # elapsed = 100s -> 10s / 100s * 100 / 4 = 2.5%
        )
        with patch.dict(sys.modules, {"psutil": fake_psutil}):
            # Unprimed call computes lifetime average without sleeping
            self.assertEqual(self.ns["get_cpu_stats"](), (2.5, 15.0))
            self.assertEqual(created_procs, [1000])

            # Clamps above 100%
            self.clock[0] = 102.0
            self.assertEqual(self.ns["get_cpu_stats"](), (100.0, 100.0))

            # PID change (fork) re-primes with new Process
            self.pid[0] = 2000
            self.clock[0] = 102.1
            self.assertEqual(self.ns["get_cpu_stats"](), (2.5, 22.0))
            self.assertEqual(created_procs, [1000, 2000])
            self.assertTrue(all(interval is None for _, interval in proc_calls))
            self.assertTrue(all(interval is None for interval in host_calls))

        # Unprimed get_cpu_stats() when cpu_count() raises PermissionError degrades to logical_cpus=1
        count_err_psutil, _, _, _ = self._make_fake_psutil(
            proc_values=[0.0, 35.0],
            host_values=[12.0, 18.0],
            cpu_count_error=PermissionError("no cpu_count"),
            proc_times=SimpleNamespace(user=4.0, system=1.0),
            create_time=1900.0,  # 5s / 100s * 100 / 1 = 5.0%
        )
        self.ns["_cpu_primed"] = False
        self.ns["_cpu_proc"] = None
        self.ns["_cpu_proc_pid"] = None
        with patch.dict(sys.modules, {"psutil": count_err_psutil}):
            self.assertEqual(self.ns["get_cpu_stats"](), (5.0, 12.0))
            self.clock[0] = 110.0
            self.assertEqual(self.ns["get_cpu_stats"](), (35.0, 18.0))

        # PermissionError on host cpu_percent still returns valid bot CPU
        err_psutil, _, _, _ = self._make_fake_psutil(
            proc_values=[0.0, 40.0],
            logical_cpus=2,
            host_error=PermissionError("no /proc/stat"),
        )
        self.ns["_cpu_primed"] = False
        self.ns["_cpu_proc"] = None
        self.ns["_cpu_proc_pid"] = None
        with patch.dict(sys.modules, {"psutil": err_psutil}):
            self.ns["prime_cpu_stats"]()
            self.clock[0] = 200.0
            self.assertEqual(self.ns["get_cpu_stats"](), (20.0, 0.0))

    def test_clamp_percent_guards_nan_and_inf(self):
        clamp = self.ns["_clamp_percent"]
        self.assertEqual(clamp(float("nan")), 0.0)
        self.assertEqual(clamp(float("inf")), 0.0)
        self.assertEqual(clamp(float("-inf")), 0.0)
        self.assertEqual(clamp(150.0), 100.0)
        self.assertEqual(clamp(-5.0), 0.0)
        self.assertEqual(clamp(42.5), 42.5)

    def test_ram_usage_linux_proc_children_cycle_safe_and_cached_proc(self):
        mb = 1024 * 1024
        with tempfile.TemporaryDirectory() as tmpdir:
            def write_children(pid, content):
                task_dir = Path(tmpdir) / str(pid) / "task" / str(pid)
                task_dir.mkdir(parents=True, exist_ok=True)
                (task_dir / "children").write_text(content, encoding="ascii")

            write_children(100, "200 300 400")
            write_children(200, "100 500")  # cycle back to 100 + grandchild 500
            write_children(300, "")
            write_children(400, "")
            write_children(500, "200")  # cycle back to 200

            self.ns["_PROC_ROOT"] = tmpdir
            self.pid[0] = 100
            rss_map = {}
            fake_psutil, created_procs, _, _ = self._make_fake_psutil(
                rss_by_pid=rss_map,
            )
            rss_map.update(
                {
                    100: 10 * mb,
                    200: 5 * mb,
                    300: fake_psutil.NoSuchProcess(),
                    400: fake_psutil.AccessDenied(),
                    500: 2 * mb,
                }
            )
            fake_psutil.Process.children = Mock(
                side_effect=AssertionError("slow proc.children() should not be called")
            )

            with patch.dict(sys.modules, {"psutil": fake_psutil}):
                self.assertEqual(self.ns["get_ram_usage"](), 17.0)
                # Root process is cached across repeated calls with same PID
                self.assertEqual(self.ns["get_ram_usage"](), 17.0)
                self.assertEqual(created_procs.count(100), 1)
                fake_psutil.Process.children.assert_not_called()

    def test_ram_usage_falls_back_on_non_linux_or_unreadable_proc(self):
        mb = 1024 * 1024
        child_proc = SimpleNamespace(memory_info=lambda: SimpleNamespace(rss=4 * mb))
        fake_psutil, _, _, _ = self._make_fake_psutil(
            rss_by_pid={1000: 12 * mb},
            children_by_pid={1000: [child_proc]},
        )

        # Non-Linux fallback
        self.sys_mod.platform = "darwin"
        with patch.dict(sys.modules, {"psutil": fake_psutil}):
            self.assertEqual(self.ns["get_ram_usage"](), 16.0)

        # Linux fallback when /proc/<pid>/task cannot be read
        self.sys_mod.platform = "linux"
        with tempfile.TemporaryDirectory() as tmpdir:
            self.ns["_PROC_ROOT"] = tmpdir  # no 1000/task subdir
            with patch.dict(sys.modules, {"psutil": fake_psutil}):
                self.assertEqual(self.ns["get_ram_usage"](), 16.0)

        # Linux fallback when CONFIG_PROC_CHILDREN=n (task/<tid> exists without children file)
        with tempfile.TemporaryDirectory() as tmpdir:
            (Path(tmpdir) / "1000" / "task" / "1000").mkdir(parents=True)
            self.ns["_PROC_ROOT"] = tmpdir
            with patch.dict(sys.modules, {"psutil": fake_psutil}):
                self.assertEqual(self.ns["get_ram_usage"](), 16.0)


class RuntimeInfoTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.thread_ids = []
        self.clock = [500.0]
        self.perf_ns = [1_000_000_000]
        self.git_calls = {"commit_url": 0, "up_to_date": 0, "git_status": 0}
        self.run_sync_calls = 0

        def metric(key, value):
            def collect():
                self.thread_ids.append(threading.get_ident())
                self.git_calls[key] += 1
                return value() if callable(value) else value

            return collect

        async def get_placeholders(data, template):
            return data

        raw_run_sync = load_definition(
            "heroku/utils/other.py", "run_sync", {"asyncio": asyncio, "functools": functools}
        )

        async def tracked_run_sync(func, *args, **kwargs):
            self.run_sync_calls += 1
            return await raw_run_sync(func, *args, **kwargs)

        self.cpu_stats_mock = Mock(return_value=(1.5, 12.5))
        self.prime_cpu_mock = Mock()
        self.answer_mock = AsyncMock(side_effect=lambda msg, *a, **kw: msg)
        self.answer_rich_mock = AsyncMock()
        self.utils = SimpleNamespace(
            run_sync=tracked_run_sync,
            is_up_to_date=metric("up_to_date", True),
            get_commit_url=metric("commit_url", "build"),
            get_cpu_stats=self.cpu_stats_mock,
            prime_cpu_stats=self.prime_cpu_mock,
            get_git_status=metric("git_status", "Clean"),
            escape_html=lambda value: html.escape(str(value)),
            get_named_platform=lambda: "VDS",
            get_named_platform_emoji=lambda: "",
            get_swap_usage=lambda: {"error": "No swap"},
            formatted_uptime=lambda: "1:00",
            get_ram_usage=lambda: 1,
            get_placeholders=get_placeholders,
            answer=self.answer_mock,
            answer_with_media_fallback=self.answer_rich_mock,
        )
        self.mock_psutil = SimpleNamespace(
            cpu_count=Mock(side_effect=lambda logical=True: 4 if logical else 2),
            cpu_percent=Mock(side_effect=AssertionError("psutil.cpu_percent should not be called directly")),
        )
        psutil_patcher = patch.dict(sys.modules, {"psutil": self.mock_psutil})
        psutil_patcher.start()
        self.addCleanup(psutil_patcher.stop)

        class FakePingRequest:
            def __init__(self, ping_id):
                self.ping_id = ping_id

        class FakeWebpageMediaEmptyError(Exception):
            pass

        class FakeInputMediaWebPage:
            def __init__(self, url, optional=True):
                self.url = url
                self.optional = optional

        self.FakePingRequest = FakePingRequest
        self.time_mod = SimpleNamespace(
            monotonic=lambda: self.clock[0],
            perf_counter_ns=lambda: self.perf_ns[0],
        )
        self.namespace = {
            "asyncio": asyncio,
            "utils": self.utils,
            "time": self.time_mod,
            "random": random,
            "re": re,
            "logger": Mock(),
            "get_display_name": lambda user: "Tester",
            "getpass": SimpleNamespace(getuser=lambda: "test"),
            "lib_platform": SimpleNamespace(
                python_version=lambda: "3.10", node=lambda: "test", release=lambda: "test"
            ),
            "version": SimpleNamespace(__version__=(6, 6, 6), branch="test", NO_GIT=False),
            "herokutl": SimpleNamespace(__version__="2.2.0.dev4"),
            "DEFAULT_INFO_MESSAGE": "fallback {build} {cpu_usage}",
            "PingRequest": FakePingRequest,
            "WebpageMediaEmptyError": FakeWebpageMediaEmptyError,
            "InputMediaWebPage": FakeInputMediaWebPage,
        }
        collect_git = load_definition(
            "heroku/modules/heroku_info.py", "HerokuInfoMod._collect_git_info", self.namespace
        )
        get_runtime = load_definition(
            "heroku/modules/heroku_info.py", "HerokuInfoMod._get_runtime_info", self.namespace
        )
        get_cpu_counts = load_definition(
            "heroku/modules/heroku_info.py", "HerokuInfoMod._get_cpu_counts", self.namespace
        )
        self.get_os_name = load_definition(
            "heroku/modules/heroku_info.py", "HerokuInfoMod._get_os_name", self.namespace
        )
        self.render = load_definition(
            "heroku/modules/heroku_info.py", "HerokuInfoMod._render_info", self.namespace
        )
        self.infocmd = load_definition(
            "heroku/modules/heroku_info.py", "HerokuInfoMod.infocmd", self.namespace
        )

        self.client_calls = []

        async def fake_client_call(req):
            self.client_calls.append(req)
            self.perf_ns[0] += 25_000_000  # 25 ms simulated DC RTT
            return SimpleNamespace(ping_id=req.ping_id)

        client = Mock(side_effect=fake_client_call)
        client.heroku_me = SimpleNamespace(id=1)

        self.module = SimpleNamespace(
            _GIT_INFO_TTL=30.0,
            _os_name_cache=None,
            _cpu_counts_cache=None,
            _commit_url_cache=None,
            _git_info_cache=None,
            _git_info_ts=0.0,
            _git_info_lock=None,
            _client=client,
            config={
                "rich_mode": False,
                "ping_emoji": "☃️",
                "quote_media": False,
                "invert_media": False,
            },
            strings={
                "up-to-date": "current",
                "update_required": "update {prefix}",
                "non_detectable": "Unknown OS",
                "no_banner": "no banner {link}",
            },
            get_prefix=lambda: ".",
            _get_os_name=lambda: "Linux",
            _get_effective_banner=lambda: (None, False),
            _get_effective_info_template=lambda key="info_message": "{build}|{cpu_usage}|{cpu}|{git_status}|{upd}",
        )
        self.module._collect_git_info = functools.partial(collect_git, self.module)
        self.module._get_runtime_info = functools.partial(get_runtime, self.module)
        self.module._get_cpu_counts = functools.partial(get_cpu_counts, self.module)
        self.module._render_info = functools.partial(self.render, self.module)

    def test_no_boot_time_client_ready_psutil_import(self):
        tree = ast.parse((ROOT / "heroku/modules/heroku_info.py").read_text())
        info_cls = next(
            node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == "HerokuInfoMod"
        )
        methods = {
            stmt.name
            for stmt in info_cls.body
            if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef))
        }
        self.assertNotIn("client_ready", methods)

    async def test_metrics_run_in_worker_and_use_single_consistent_cpu_sample(self):
        text = await self.render(self.module, self.perf_ns[0])
        self.assertEqual(
            text,
            "build|1.50%|2 (4) core(-s); 12.5% total|Clean|current",
        )
        self.assertEqual(len(self.thread_ids), 3)
        self.assertNotIn(threading.get_ident(), self.thread_ids)
        self.cpu_stats_mock.assert_called_once_with()
        self.mock_psutil.cpu_percent.assert_not_called()

    async def test_cpu_usage_avoids_double_percent_on_custom_and_html_templates(self):
        for tmpl, expected in [
            ("CPU: {cpu_usage}%", "CPU: 1.50%"),
            ("CPU: {cpu_usage} %", "CPU: 1.50 %"),
            ("CPU: <code>{cpu_usage}</code>%", "CPU: <code>1.50</code>%"),
            ("CPU: <b>{cpu_usage}</b> %", "CPU: <b>1.50</b> %"),
            ("CPU: {cpu_usage}", "CPU: 1.50%"),
            ("<td>{cpu_usage}</td>", "<td>1.50%</td>"),
        ]:
            self.module._get_effective_info_template = (
                lambda key="info_message", t=tmpl: t
            )
            self.assertEqual(
                await self.render(self.module, self.perf_ns[0]),
                expected,
            )

    async def test_cpu_counts_graceful_formatting_when_partial_or_failing(self):
        self.module._get_effective_info_template = (
            lambda key="info_message": "{cpu}"
        )

        # logical=False returns None, logical=True returns 4
        self.module._cpu_counts_cache = None
        self.mock_psutil.cpu_count.side_effect = lambda logical=True: 4 if logical else None
        self.assertEqual(
            await self.render(self.module, self.perf_ns[0]),
            "4 core(-s); 12.5% total",
        )

        # logical=False raises PermissionError, logical=True returns 8
        self.module._cpu_counts_cache = None
        def phys_error(logical=True):
            if not logical:
                raise PermissionError("restricted")
            return 8
        self.mock_psutil.cpu_count.side_effect = phys_error
        self.assertEqual(
            await self.render(self.module, self.perf_ns[0]),
            "8 core(-s); 12.5% total",
        )

        # Both raise PermissionError -> "? core(-s); ..."
        self.module._cpu_counts_cache = None
        self.mock_psutil.cpu_count.side_effect = PermissionError("restricted")
        self.assertEqual(
            await self.render(self.module, self.perf_ns[0]),
            "? core(-s); 12.5% total",
        )

    def test_get_os_name_ignores_prefix_collision_and_follows_lang_switch(self):
        # Exact PRETTY_NAME= match ignores PRETTY_NAME_FOO=
        os_release = 'PRETTY_NAME_FOO="Wrong OS"\nPRETTY_NAME="Ratko Linux"\n'
        self.module._os_name_cache = None
        with patch("builtins.open", mock_open(read_data=os_release)) as mocked_open:
            self.assertEqual(self.get_os_name(self.module), "Ratko Linux")
            self.assertEqual(self.get_os_name(self.module), "Ratko Linux")
            self.assertEqual(mocked_open.call_count, 1)

        # Missing /etc/os-release caches "" and dynamically follows self.strings["non_detectable"]
        self.module._os_name_cache = None
        with patch("builtins.open", side_effect=FileNotFoundError) as mocked_open:
            self.module.strings["non_detectable"] = "Unknown OS"
            self.assertEqual(self.get_os_name(self.module), "Unknown OS")
            self.module.strings["non_detectable"] = "Неопределено"
            self.assertEqual(self.get_os_name(self.module), "Неопределено")
            self.assertEqual(mocked_open.call_count, 1)

    async def test_git_info_and_commit_url_caching_respects_ttl(self):
        await self.render(self.module, self.perf_ns[0])
        self.assertEqual(self.run_sync_calls, 1)
        self.assertEqual(self.git_calls, {"commit_url": 1, "up_to_date": 1, "git_status": 1})
        self.assertEqual(self.mock_psutil.cpu_count.call_count, 2)

        # Warm call within 30s TTL: zero threadpool hop, zero git or cpu_count calls
        self.clock[0] = 515.0
        await self.render(self.module, self.perf_ns[0])
        self.assertEqual(self.run_sync_calls, 1)
        self.assertEqual(self.git_calls, {"commit_url": 1, "up_to_date": 1, "git_status": 1})
        self.assertEqual(self.mock_psutil.cpu_count.call_count, 2)

        # After 30s TTL expires: refreshes up_to_date & git_status, keeps commit_url cached
        self.clock[0] = 531.0
        await self.render(self.module, self.perf_ns[0])
        self.assertEqual(self.run_sync_calls, 2)
        self.assertEqual(self.git_calls, {"commit_url": 1, "up_to_date": 2, "git_status": 2})

    async def test_transient_unknown_commit_url_recovers_and_concurrent_refresh_coalesces(self):
        commit_values = iter(["Unknown", "<a>#abc1234</a>"])
        self.utils.get_commit_url = lambda: (
            self.git_calls.__setitem__("commit_url", self.git_calls["commit_url"] + 1)
            or next(commit_values)
        )

        # First call returns transient "Unknown" -> must NOT be permanently cached
        r1 = await self.module._get_runtime_info()
        self.assertEqual(r1["build"], "Unknown")
        self.assertIsNone(self.module._commit_url_cache)

        # After TTL expires, concurrent calls coalesce into a single run_sync and recover
        gate = asyncio.Event()
        entered = asyncio.Event()
        real_run_sync = self.utils.run_sync

        async def gated_run_sync(func, *args, **kwargs):
            entered.set()
            await gate.wait()
            self.clock[0] += 2.0  # simulate slow git call; _git_info_ts stamped AFTER completion
            return await real_run_sync(func, *args, **kwargs)

        self.utils.run_sync = gated_run_sync
        self.clock[0] = 540.0
        t1 = asyncio.create_task(self.module._get_runtime_info())
        await entered.wait()
        t2 = asyncio.create_task(self.module._get_runtime_info())
        await asyncio.sleep(0)
        gate.set()
        res1, res2 = await asyncio.gather(t1, t2)

        self.assertEqual(res1["build"], "<a>#abc1234</a>")
        self.assertIs(res1, res2)
        self.assertEqual(self.module._commit_url_cache, "<a>#abc1234</a>")
        self.assertEqual(self.run_sync_calls, 2)  # 1 initial + 1 coalesced refresh
        self.assertEqual(self.module._git_info_ts, 542.0)

    async def test_rich_render_without_a_banner_keeps_the_empty_figure_guard(self):
        self.module._get_effective_info_template = (
            lambda key="info_message": '<figure><img src="{banner_url}"/></figure><p>{build}</p>'
        )
        text = await self.render(self.module, self.perf_ns[0], "rich_info_message")
        self.assertEqual(text, "<p>build</p>")

    async def test_unknown_placeholder_keeps_the_plain_fallback_with_percent(self):
        self.module._get_effective_info_template = (
            lambda key="info_message": "{cpu_usage}% {missing}"
        )
        text = await self.render(self.module, self.perf_ns[0])
        self.assertEqual(text, "fallback build 1.50%")
        self.namespace["logger"].exception.assert_called_once()

    async def test_infocmd_default_template_does_zero_extra_rpcs(self):
        self.module.config["rich_mode"] = False
        self.module._get_effective_info_template = (
            lambda key="info_message": self.namespace["DEFAULT_INFO_MESSAGE"]
        )
        msg = SimpleNamespace(reply_to_msg_id=None)
        await self.infocmd(self.module, msg)
        self.assertEqual(self.answer_mock.await_count, 1)
        self.assertEqual(self.client_calls, [])

    async def test_infocmd_custom_ping_template_sends_ping_emoji_before_render(self):
        self.module.config["rich_mode"] = False
        self.module._get_effective_info_template = (
            lambda key="info_message": "ping={ping}"
        )
        events = []

        async def tracked_answer(msg, text, *args, **kwargs):
            events.append(("answer", text))
            if text == "☃️":
                self.perf_ns[0] += 42_500_000  # 42.5 ms simulated edit RTT
            return msg

        orig_render = self.module._render_info

        async def tracked_render(*args, **kwargs):
            events.append(("render", kwargs.get("ping_ms")))
            return await orig_render(*args, **kwargs)

        self.utils.answer = AsyncMock(side_effect=tracked_answer)
        self.module._render_info = tracked_render
        msg = SimpleNamespace(reply_to_msg_id=None)

        await self.infocmd(self.module, msg)
        self.assertEqual(
            events,
            [
                ("answer", "☃️"),
                ("render", 42.5),
                ("answer", "ping=42.5"),
            ],
        )

    async def test_infocmd_rich_mode_measures_ping_request_and_falls_back_on_error(self):
        self.module.config["rich_mode"] = True
        self.module._get_effective_info_template = (
            lambda key="info_message": "rich ping={ping}"
        )
        msg = SimpleNamespace(reply_to_msg_id=7)
        await self.infocmd(self.module, msg)

        self.assertEqual(len(self.client_calls), 1)
        self.assertIsInstance(self.client_calls[0], self.FakePingRequest)
        self.answer_rich_mock.assert_awaited_once_with(
            msg,
            rich_message="rich ping=25.0",
            reply_to=7,
        )

        # Fallback gracefully if PingRequest raises
        self.answer_rich_mock.reset_mock()
        self.module._client.side_effect = RuntimeError("dc timeout")
        self.perf_ns[0] = 2_000_000_000
        await self.infocmd(self.module, msg)
        self.answer_rich_mock.assert_awaited_once_with(
            msg,
            rich_message="rich ping=0.0",
            reply_to=7,
        )

        # Skip PingRequest entirely when template has no {ping}
        self.module._client.reset_mock()
        self.module._get_effective_info_template = (
            lambda key="info_message": "rich no ping"
        )
        await self.infocmd(self.module, msg)
        self.module._client.assert_not_called()


class ContentChannelOptimizationTest(unittest.IsolatedAsyncioTestCase):
    class FakeChannel:
        def __init__(self, id, title="ratko-userbot", *, left=False):
            self.id = id
            self.title = title
            self.left = left

    class FakePeerChannel:
        def __init__(self, channel_id):
            self.channel_id = channel_id

        def __eq__(self, other):
            return (
                isinstance(other, ContentChannelOptimizationTest.FakePeerChannel)
                and self.channel_id == other.channel_id
            )

        def __repr__(self):
            return f"FakePeerChannel({self.channel_id!r})"

    def _make_db(self, client, initial_channel_id=None, *, is_private=True):
        namespace = {
            "asyncio": asyncio,
            "collections": collections,
            "contextlib": contextlib,
            "copy": copy,
            "hashlib": hashlib,
            "json": json,
            "logging": logging,
            "os": os,
            "re": re,
            "sqlite3": sqlite3,
            "stat": stat,
            "threading": threading,
            "time": time,
            "typing": SimpleNamespace(Any=object, NoReturn=object),
            "Path": Path,
            "orjson": orjson,
            "redis": None,
            "EditTitleRequest": Mock(),
            "Channel": self.FakeChannel,
            "Message": object,
            "PeerChannel": self.FakePeerChannel,
            "User": object,
            "main": SimpleNamespace(BASE_PATH=Path(".")),
            "utils": SimpleNamespace(
                is_serializable=lambda v: True,
                is_private_asset_channel=AsyncMock(return_value=is_private),
                invite_inline_bot=AsyncMock(),
                asset_channel=AsyncMock(),
            ),
            "register_exit_flusher": Mock(),
            "register_secret_if_named": Mock(),
            "register_secrets": Mock(),
            "CustomTelegramClient": object,
            "JSONSerializable": object,
            "logger": Mock(),
            "CONTENT_CHANNEL_TITLE": "ratko-userbot",
            "LEGACY_CONTENT_CHANNEL_TITLE": "heroku-userbot",
            "_RATKO_OWNER_MIGRATIONS": {},
        }
        db_cls = load_definition("heroku/database.py", "Database", namespace)
        db = db_cls(client)
        db._schedule_save = Mock(return_value=True)
        if initial_channel_id is not None:
            dict.__setitem__(db, "heroku.forums", {"channel_id": initial_channel_id})
        return db, namespace["utils"]

    async def test_fast_path_get_entity_avoids_iter_dialogs_and_caches(self):
        channel = self.FakeChannel(id=777, title="ratko-userbot")
        iter_called = []

        async def fail_iter_dialogs():
            iter_called.append(True)
            if False:
                yield None

        client = SimpleNamespace(
            tg_id=1,
            get_entity=AsyncMock(return_value=channel),
            iter_dialogs=fail_iter_dialogs,
            heroku_inline=SimpleNamespace(init_complete=False),
        )
        db, mock_utils = self._make_db(client, initial_channel_id=777)

        first = await db.ensure_content_channel()
        self.assertIs(first, channel)
        self.assertEqual(iter_called, [])
        client.get_entity.assert_awaited_once_with(self.FakePeerChannel(777))
        mock_utils.is_private_asset_channel.assert_awaited_once()
        mock_utils.invite_inline_bot.assert_not_awaited()

        # Second call hits in-memory cache with 0 extra get_entity RPCs,
        # and still invites inline bot once inline.init_complete becomes True
        client.heroku_inline.init_complete = True
        second = await db.ensure_content_channel()
        self.assertIs(second, channel)
        client.get_entity.assert_awaited_once_with(self.FakePeerChannel(777))
        mock_utils.invite_inline_bot.assert_awaited_once_with(client, channel)

        # force=True bypasses the cache
        third = await db.ensure_content_channel(force=True)
        self.assertIs(third, channel)
        self.assertEqual(client.get_entity.await_count, 2)

        # close() and clear() invalidate the cache
        db.close()
        self.assertIsNone(db._content_channel_cache)
        await db.ensure_content_channel()
        self.assertIs(db._content_channel_cache, channel)
        db.clear()
        self.assertIsNone(db._content_channel_cache)

    async def test_marked_channel_id_normalizes_to_peer_channel_and_cache_hits(self):
        channel = self.FakeChannel(id=777, title="ratko-userbot")

        async def fail_iter_dialogs():
            raise AssertionError("iter_dialogs should not run on fast path")
            if False:
                yield None

        client = SimpleNamespace(
            tg_id=1,
            get_entity=AsyncMock(return_value=channel),
            iter_dialogs=fail_iter_dialogs,
            heroku_inline=SimpleNamespace(init_complete=False),
        )
        db, _ = self._make_db(client, initial_channel_id=-100777)

        first = await db.ensure_content_channel()
        self.assertIs(first, channel)
        client.get_entity.assert_awaited_once_with(self.FakePeerChannel(777))
        # Cache matches normalized ID on subsequent call
        dict.__setitem__(db, "heroku.forums", {"channel_id": -100777})
        second = await db.ensure_content_channel()
        self.assertIs(second, channel)
        client.get_entity.assert_awaited_once()

    async def test_user_collision_does_not_poison_iter_dialogs_and_left_channel_rejected(self):
        # 1) Non-Channel (e.g. User) collision on fast path does not block iter_dialogs match
        colliding_user = SimpleNamespace(id=555, first_name="Alice")
        real_channel = self.FakeChannel(id=555, title="ratko-userbot")

        async def iter_dialogs_collision():
            yield SimpleNamespace(entity=real_channel, title="ratko-userbot")

        client = SimpleNamespace(
            tg_id=1,
            get_entity=AsyncMock(return_value=colliding_user),
            iter_dialogs=iter_dialogs_collision,
            heroku_inline=SimpleNamespace(init_complete=False),
        )
        db, _ = self._make_db(client, initial_channel_id=555)
        resolved = await db.ensure_content_channel()
        self.assertIs(resolved, real_channel)

        # 2) left=True channel is rejected on fast path and falls back to replacement
        left_channel = self.FakeChannel(id=666, title="ratko-userbot", left=True)
        active_channel = self.FakeChannel(id=667, title="ratko-userbot", left=False)

        async def iter_dialogs_left():
            yield SimpleNamespace(entity=left_channel, title="ratko-userbot")
            yield SimpleNamespace(entity=active_channel, title="ratko-userbot")

        client_left = SimpleNamespace(
            tg_id=1,
            get_entity=AsyncMock(return_value=left_channel),
            iter_dialogs=iter_dialogs_left,
            heroku_inline=SimpleNamespace(init_complete=False),
        )
        db_left, mock_utils_left = self._make_db(client_left, initial_channel_id=666)
        mock_utils_left.is_private_asset_channel = AsyncMock(
            side_effect=lambda _c, ent, allow_participants=True: not getattr(ent, "left", False)
        )
        resolved_left = await db_left.ensure_content_channel()
        self.assertIs(resolved_left, active_channel)
        self.assertEqual(db_left.get("heroku.forums", "channel_id"), 667)

    async def test_falls_back_to_iter_dialogs_when_get_entity_fails_or_invalid(self):
        fallback_channel = self.FakeChannel(id=888, title="ratko-userbot")

        async def iter_dialogs():
            yield SimpleNamespace(entity=fallback_channel, title="ratko-userbot")

        client = SimpleNamespace(
            tg_id=1,
            get_entity=AsyncMock(side_effect=ValueError("not cached")),
            iter_dialogs=iter_dialogs,
            heroku_inline=SimpleNamespace(init_complete=False),
        )
        db, _ = self._make_db(client, initial_channel_id=888)

        resolved = await db.ensure_content_channel()
        self.assertIs(resolved, fallback_channel)

        # Invalid direct lookup also falls back to iter_dialogs and picks titled channel
        bad_channel = self.FakeChannel(id=999, title="not-mine")
        good_channel = self.FakeChannel(id=1000, title="ratko-userbot")

        async def iter_dialogs_invalid():
            yield SimpleNamespace(entity=bad_channel, title="not-mine")
            yield SimpleNamespace(entity=good_channel, title="ratko-userbot")

        client2 = SimpleNamespace(
            tg_id=1,
            get_entity=AsyncMock(return_value=bad_channel),
            iter_dialogs=iter_dialogs_invalid,
            heroku_inline=SimpleNamespace(init_complete=False),
        )
        db2, mock_utils2 = self._make_db(client2, initial_channel_id=999)
        mock_utils2.is_private_asset_channel = AsyncMock(
            side_effect=lambda _c, ent, allow_participants=True: ent.id == 1000
        )

        resolved2 = await db2.ensure_content_channel()
        self.assertIs(resolved2, good_channel)
        self.assertEqual(db2.get("heroku.forums", "channel_id"), 1000)


class InviteInlineBotOptimizationTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.admin_cls = type("ChannelParticipantAdmin", (), {})
        self.creator_cls = type("ChannelParticipantCreator", (), {})
        self.edit_admin_req = Mock(side_effect=lambda **kw: ("edit_admin", kw))
        self.invite_req = Mock(side_effect=lambda peer, users: ("invite", peer, users))
        self.clock = [1000.0]
        self.namespace = {
            "contextlib": contextlib,
            "time": SimpleNamespace(monotonic=lambda: self.clock[0]),
            "typing": SimpleNamespace(Any=object),
            "CustomTelegramClient": object,
            "hints": SimpleNamespace(EntityLike=object),
            "ChannelParticipantAdmin": self.admin_cls,
            "ChannelParticipantCreator": self.creator_cls,
            "ChatAdminRights": Mock(side_effect=lambda **kw: ("rights", kw)),
            "EditAdminRequest": self.edit_admin_req,
            "InviteToChannelRequest": self.invite_req,
        }
        for name in (
            "_VERIFIED_INLINE_INVITES_TTL",
            "_VERIFIED_INLINE_INVITES_MAX",
            "_verified_inline_invites",
            "_normalize_invite_peer_id",
        ):
            load_definition("heroku/utils/other.py", name, self.namespace)
        self.invite = load_definition(
            "heroku/utils/other.py", "invite_inline_bot", self.namespace
        )

    async def test_skips_edit_admin_when_already_admin_and_deduplicates_mixed_peer_forms(self):
        admin_info = self.admin_cls()
        admin_info.admin_rights = SimpleNamespace(ban_users=True)
        bot_user = SimpleNamespace(id=555, participant=admin_info)
        peer_channel = SimpleNamespace(id=9001)
        client = AsyncMock()
        client.tg_id = 123
        client.loader = SimpleNamespace(inline=SimpleNamespace(bot_id=555))
        client.get_participants = AsyncMock(return_value=[bot_user])

        await self.invite(client, peer_channel)
        client.get_participants.assert_awaited_once_with(peer_channel, limit=100)
        client.assert_not_awaited()
        self.assertIn((123, 9001, 555), self.namespace["_verified_inline_invites"])

        # Mixed peer forms share the exact same cache key -> 0 extra RPCs
        for peer_variant in (
            9001,
            -1009001,
            SimpleNamespace(channel_id=9001),
            SimpleNamespace(id=9001),
        ):
            await self.invite(client, peer_variant)
        client.get_participants.assert_awaited_once()
        client.assert_not_awaited()

        # force=True bypasses the TTL cache
        await self.invite(client, peer_channel, force=True)
        self.assertEqual(client.get_participants.await_count, 2)

        # TTL expiration allows re-verification
        self.clock[0] += 301.0
        await self.invite(client, peer_channel)
        self.assertEqual(client.get_participants.await_count, 3)

    async def test_admin_without_ban_users_triggers_edit_admin_while_creator_skips(self):
        weak_admin = self.admin_cls()
        weak_admin.admin_rights = SimpleNamespace(ban_users=False)
        bot_user = SimpleNamespace(id=555, participant=weak_admin)
        peer = SimpleNamespace(id=9003)
        client = AsyncMock()
        client.tg_id = 123
        client.loader = SimpleNamespace(inline=SimpleNamespace(bot_id=555))
        client.get_participants = AsyncMock(return_value=[bot_user])

        await self.invite(client, peer)
        client.assert_awaited_once()
        self.assertIn((123, 9003, 555), self.namespace["_verified_inline_invites"])

        # Creator always skips EditAdminRequest
        creator_info = self.creator_cls()
        creator_bot = SimpleNamespace(id=555, participant=creator_info)
        peer_creator = SimpleNamespace(id=9004)
        client2 = AsyncMock()
        client2.tg_id = 123
        client2.loader = SimpleNamespace(inline=SimpleNamespace(bot_id=555))
        client2.get_participants = AsyncMock(return_value=[creator_bot])

        await self.invite(client2, peer_creator)
        client2.assert_not_awaited()
        self.assertIn((123, 9004, 555), self.namespace["_verified_inline_invites"])

    async def test_promotes_non_admin_and_does_not_cache_failed_promotion(self):
        bot_user = SimpleNamespace(id=555, participant=SimpleNamespace())
        peer = SimpleNamespace(id=9002)
        client = AsyncMock(side_effect=RuntimeError("no rights"))
        client.tg_id = 123
        client.loader = SimpleNamespace(inline=SimpleNamespace(bot_id=555))
        client.get_participants = AsyncMock(return_value=[bot_user])

        await self.invite(client, peer)
        client.assert_awaited_once()
        self.assertNotIn((123, 9002, 555), self.namespace["_verified_inline_invites"])


class AssetForumTopicOptimizationTest(unittest.IsolatedAsyncioTestCase):
    async def test_cached_topic_skips_fw_protect_and_get_entity_for_channel(self):
        channel_cls = type("Channel", (), {})
        chat_cls = type("Chat", (), {})
        topic_cls = type("ForumTopic", (), {})
        deleted_cls = type("ForumTopicDeleted", (), {})

        fw_protect = AsyncMock()
        namespace = {
            "CustomTelegramClient": object,
            "hints": SimpleNamespace(Entity=object),
            "Channel": channel_cls,
            "Chat": chat_cls,
            "ForumTopic": topic_cls,
            "ForumTopicDeleted": deleted_cls,
            "CreateForumTopicRequest": Mock(),
            "GetForumTopicsRequest": Mock(),
            "GetForumTopicsByIDRequest": Mock(
                side_effect=lambda peer, topics: ("get_by_id", peer, topics)
            ),
            "fw_protect": fw_protect,
            "invite_inline_bot": AsyncMock(),
            "logger": Mock(),
        }
        asset_forum_topic = load_definition(
            "heroku/utils/entity.py", "asset_forum_topic", namespace
        )

        channel = channel_cls()
        channel.id = 42
        channel.title = "ratko-userbot"

        expected_topic = topic_cls()
        expected_topic.id = 7
        client = AsyncMock(return_value=SimpleNamespace(topics=[expected_topic]))
        client.get_entity = AsyncMock(
            side_effect=AssertionError("get_entity should be skipped for Channel")
        )
        db = SimpleNamespace(
            pointer=lambda o, k, d=None: {"ratko-userbot": {"Assets": 7}}
        )

        result = await asset_forum_topic(client, db, channel, "Assets")
        self.assertIs(result, expected_topic)
        client.get_entity.assert_not_awaited()
        fw_protect.assert_not_awaited()
        client.assert_awaited_once()


class RegisterSecretsIterativeTest(unittest.TestCase):
    def setUp(self):
        self.namespace = {
            "base64": base64,
            "html": html,
            "quote": quote,
            "re": re,
        }
        for name in (
            "_secrets",
            "_secrets_sorted",
            "_SECRET_NAMES_PATTERN",
            "_secret_names",
            "_SECRET_RAW_SUBSTRINGS",
            "_JSON_ASCII_LETTER_ESCAPE_RE",
            "key_name_is_secret",
            "raw_json_may_contain_secrets",
            "_PRIVATE_KEY_RE",
            "_BOT_LIKE_TOKEN_RE",
            "_API_TOKEN_RE",
            "_AUTH_HEADER_RE",
            "_URL_CREDENTIALS_RE",
            "_KEY_VALUE_SECRET_RE",
            "register_secret",
            "register_secrets",
            "redact",
        ):
            load_definition("heroku/_internal.py", name, self.namespace)

    def test_config_pointer_registers_nested_secret_values(self):
        register = load_definition("heroku/_internal.py", "register_secret_if_named", self.namespace)
        register("__config__", {"remote": {"api_key": "private-example-value"}})
        self.assertEqual(self.namespace["redact"]("private-example-value"), "[REDACTED]")

    def test_iterative_register_secrets_handles_nested_primitives_and_sorts_once(self):
        payload = {
            "mod": {
                "big_list": list(range(10000)) + ["plain"] * 1000,
                12345: "non-string-key-value",
                "nested": [
                    {"api_token": "super-secret-token-123"},
                    {"credentials": ["nested-pass-456", {"inner": "user:pass-789"}]},
                ],
            },
            "redis_url": "redis://secret-host-value",
        }
        self.namespace["register_secrets"](payload)
        redact = self.namespace["redact"]
        self.assertEqual(redact("leak super-secret-token-123"), "leak [REDACTED]")
        self.assertEqual(redact("leak nested-pass-456"), "leak [REDACTED]")
        self.assertEqual(redact("leak user:pass-789"), "leak [REDACTED]")
        self.assertEqual(redact("leak redis://secret-host-value"), "leak [REDACTED]")
        self.assertEqual(
            self.namespace["_secrets_sorted"],
            sorted(self.namespace["_secrets"], key=len, reverse=True),
        )

    def test_cyclic_containers_and_enum_tuple_keys_are_handled_safely(self):
        class SecretKey(enum.Enum):
            API_TOKEN = 1

        class StrSecretKey(str, enum.Enum):
            API_TOKEN = "plain_name"

        cyclic_list = ["nested-cycle-secret-999"]
        cyclic_list.append(cyclic_list)

        cyclic_dict = {
            SecretKey.API_TOKEN: "enum-secret-value-111",
            StrSecretKey.API_TOKEN: "strenum-secret-value-333",
            ("ns", "password"): "tuple-secret-value-222",
            "credentials": cyclic_list,
        }
        cyclic_dict["self"] = cyclic_dict

        self.namespace["register_secrets"](cyclic_dict)
        redact = self.namespace["redact"]
        self.assertEqual(redact("leak enum-secret-value-111"), "leak [REDACTED]")
        self.assertEqual(redact("leak strenum-secret-value-333"), "leak [REDACTED]")
        self.assertEqual(redact("leak tuple-secret-value-222"), "leak [REDACTED]")
        self.assertEqual(redact("leak nested-cycle-secret-999"), "leak [REDACTED]")

    def test_raw_json_may_contain_secrets_matches_ascii_and_letter_escapes_only(self):
        prefilter = self.namespace["raw_json_may_contain_secrets"]
        key_is_secret = self.namespace["key_name_is_secret"]

        # Every concrete branch of _SECRET_NAMES_PATTERN must match both helpers case-insensitively
        secret_samples = (
            "token",
            "MyToken",
            "password",
            "PASSWD",
            "secret",
            "api_hash",
            "apiHash",
            "api_key",
            "ApiKey",
            "auth_key",
            "AUTHKEY",
            "string_session",
            "StringSession",
            "session_string",
            "SessionString",
            "private_key",
            "privateKey",
            "basic_auth",
            "redis_uri",
            "redis_url",
            "database_url",
            "db_uri",
            "credentials",
        )
        for sample in secret_samples:
            with self.subTest(sample=sample):
                self.assertTrue(key_is_secret(sample))
                self.assertTrue(prefilter(f'{{"{sample}": "value"}}'.encode("utf-8")))
                self.assertTrue(prefilter(f'{{"{sample.upper()}": "value"}}'.encode("utf-8")))

        # JSON \u00XX escapes for ASCII letters / underscore / hyphen must pass pre-filter
        for escaped in (
            rb'{"\u0074oken": "secret-val-123"}',  # \u0074 -> 't'
            rb'{"\u0054OKEN": "secret-val-123"}',  # \u0054 -> 'T'
            rb'{"api\u005fkey": "secret-val-123"}',  # \u005f -> '_'
            rb'{"x\u002dy": "val"}',  # \u002d -> '-'
            rb'{"\u0041": "val"}',  # \u0041 -> 'A'
            rb'{"\u007a": "val"}',  # \u007a -> 'z'
            rb'{"\u000a\u0074oken": "val"}',  # control escape followed by letter escape
        ):
            with self.subTest(escaped=escaped):
                self.assertTrue(prefilter(escaped))

        # Non-secret JSON, control escapes (\u0000-\u001f), and non-ASCII escapes (\u04xx) skip
        for benign in (
            rb'{"items": [1, 2, 3], "name": "normal", "flag": true}',
            rb'{"text": "line1\u000aline2", "nul": "\u0000", "ctrl": "\u001f"}',
            rb'{"cyrillic": "\u0430\u0431\u0432", "emoji": "\ud83d\ude80"}',
            b'{"empty": {}}',
        ):
            with self.subTest(benign=benign):
                self.assertFalse(prefilter(benign))

    def test_register_secrets_key_cache_and_ascii_parity(self):
        # Repeated keys across many dicts exercise key_cache for both secret and non-secret keys
        rows = [
            {
                "plain": f"plain-value-{i}",
                "count": i,
                "nested": [
                    {"api_key": f"secret-key-value-{i}"},
                    {"normal": ["a", "b", ("c", {"PASSWD": f"pass-value-{i}"})]},
                ],
            }
            for i in range(20)
        ]
        payload = {
            "NormalOwner": {"items": rows, "api_\u212aey": "kelvin-not-ascii-secret"},
            "SecretOwner": {"plain_child": "owner-secret-value-999"},
        }
        self.namespace["register_secrets"](payload)
        secrets = self.namespace["_secrets"]
        self.assertIn("secret-key-value-0", secrets)
        self.assertIn("secret-key-value-19", secrets)
        self.assertIn("pass-value-0", secrets)
        self.assertIn("pass-value-19", secrets)
        self.assertIn("owner-secret-value-999", secrets)
        self.assertNotIn("plain-value-0", secrets)
        self.assertNotIn("kelvin-not-ascii-secret", secrets)


class LazyCoreImportsTest(unittest.TestCase):
    def test_lazy_modules_have_no_eager_heavy_top_level_imports(self):
        forbidden = {
            "heroku/version.py": {"git"},
            "heroku/utils/git.py": {"git"},
            "heroku/validators.py": {"emoji", "grapheme"},
            "heroku/utils/entity.py": {"emoji", "requests"},
            "heroku/utils/messages.py": {"grapheme"},
            "heroku/modules/translate.py": {"deep_translator"},
            "heroku/modules/updater.py": {"aiohttp", "git"},
            "heroku/utils/platform.py": {"psutil", "requests"},
            "heroku/modules/heroku_info.py": {"psutil", "requests"},
            "heroku/modules/loader.py": {"requests"},
        }
        for rel_path, blocked in forbidden.items():
            tree = ast.parse((ROOT / rel_path).read_text())
            top_level_imports = set()
            for node in tree.body:
                if isinstance(node, ast.Import):
                    top_level_imports.update(a.name.split(".")[0] for a in node.names)
                elif isinstance(node, ast.ImportFrom) and node.module:
                    top_level_imports.add(node.module.split(".")[0])
            self.assertEqual(
                top_level_imports & blocked,
                set(),
                f"{rel_path} eagerly imports {top_level_imports & blocked}",
            )

    def test_version_read_git_branch_and_lazy_git_getattr(self):
        ns = {"Path": Path, "__name__": "heroku.version", "NO_GIT": False}
        load_definition("heroku/version.py", "DEFAULT_BRANCH", ns)
        read_branch = load_definition("heroku/version.py", "_read_git_branch", ns)
        getattr_fn = load_definition("heroku/version.py", "__getattr__", ns)

        with tempfile.TemporaryDirectory(prefix="ratko-git-branch-") as tmp:
            root = Path(tmp)

            # Missing .git -> DEFAULT_BRANCH
            self.assertEqual(read_branch(root / "no-git"), "main")

            # Normal .git/HEAD on main
            repo_main = root / "repo-main"
            (repo_main / ".git").mkdir(parents=True)
            (repo_main / ".git" / "HEAD").write_text("ref: refs/heads/main\n", encoding="utf-8")
            self.assertEqual(read_branch(repo_main), "main")

            # Branch name containing a slash
            (repo_main / ".git" / "HEAD").write_text("ref: refs/heads/feat/test\n", encoding="utf-8")
            self.assertEqual(read_branch(repo_main), "feat/test")

            # Detached HEAD SHA -> DEFAULT_BRANCH
            (repo_main / ".git" / "HEAD").write_text(
                "0123456789abcdef0123456789abcdef01234567\n", encoding="utf-8"
            )
            self.assertEqual(read_branch(repo_main), "main")

            # Empty ref -> DEFAULT_BRANCH
            (repo_main / ".git" / "HEAD").write_text("ref: refs/heads/   \n", encoding="utf-8")
            self.assertEqual(read_branch(repo_main), "main")

            # Git worktree .git file with relative gitdir
            worktree_dir = root / "real-git-dir" / "worktrees" / "wt1"
            worktree_dir.mkdir(parents=True)
            (worktree_dir / "HEAD").write_text("ref: refs/heads/worktree/rel\n", encoding="utf-8")
            wt_rel = root / "wt-rel"
            wt_rel.mkdir()
            (wt_rel / ".git").write_text(
                "gitdir: ../real-git-dir/worktrees/wt1\n", encoding="utf-8"
            )
            self.assertEqual(read_branch(wt_rel), "worktree/rel")

            # Git worktree .git file with absolute gitdir
            (worktree_dir / "HEAD").write_text("ref: refs/heads/worktree/abs\n", encoding="utf-8")
            wt_abs = root / "wt-abs"
            wt_abs.mkdir()
            (wt_abs / ".git").write_text(f"gitdir: {worktree_dir}\n", encoding="utf-8")
            self.assertEqual(read_branch(wt_abs), "worktree/abs")

            # Malformed .git file -> DEFAULT_BRANCH
            bad_wt = root / "bad-wt"
            bad_wt.mkdir()
            (bad_wt / ".git").write_text("not-a-gitdir\n", encoding="utf-8")
            self.assertEqual(read_branch(bad_wt), "main")

            # Corrupt .git file containing embedded NUL byte -> DEFAULT_BRANCH (no ValueError)
            nul_wt = root / "nul-wt"
            nul_wt.mkdir()
            (nul_wt / ".git").write_bytes(b"gitdir: foo\x00bar\n")
            self.assertEqual(read_branch(nul_wt), "main")

            # Arbitrary whitespace after ref:
            (repo_main / ".git" / "HEAD").write_text("ref:   refs/heads/develop\n", encoding="utf-8")
            self.assertEqual(read_branch(repo_main), "develop")

        # Lazy __getattr__("git"): returns None when NO_GIT=True without importing git
        ns["NO_GIT"] = True
        self.assertIsNone(getattr_fn("git"))

        # Lazy __getattr__("git"): imports and caches git when NO_GIT=False
        fake_git = SimpleNamespace(Repo=object)
        ns["NO_GIT"] = False
        with patch.dict(sys.modules, {"git": fake_git}):
            self.assertIs(getattr_fn("git"), fake_git)
            self.assertIs(ns["git"], fake_git)

        with self.assertRaises(AttributeError):
            getattr_fn("DOES_NOT_EXIST")

    def test_validators_allowed_emojis_getattr_and_remove_emoji_lazy(self):
        ns = {}
        load_definition("heroku/validators.py", "_ALLOWED_EMOJIS", ns)
        load_definition("heroku/validators.py", "_get_allowed_emojis", ns)
        getattr_fn = load_definition("heroku/validators.py", "__getattr__", ns)
        allowed = getattr_fn("ALLOWED_EMOJIS")
        self.assertIsInstance(allowed, set)
        self.assertIn("🚀", allowed)
        with self.assertRaises(AttributeError):
            getattr_fn("DOES_NOT_EXIST")

        entity_ns = {}
        load_definition("heroku/utils/entity.py", "_EMOJI_DELETE_TABLE", entity_ns)
        load_definition("heroku/utils/entity.py", "_get_emoji_delete_table", entity_ns)
        remove_emoji = load_definition("heroku/utils/entity.py", "remove_emoji", entity_ns)
        self.assertEqual(remove_emoji("plain ascii"), "plain ascii")
        self.assertIsNone(entity_ns["_EMOJI_DELETE_TABLE"])
        self.assertEqual(remove_emoji("hi 🚀"), "hi ")
        self.assertIsNotNone(entity_ns["_EMOJI_DELETE_TABLE"])
        self.assertEqual(remove_emoji(["a", "🚀", "b"]), "ab")

    def test_subprocess_import_does_not_eagerly_load_lazy_dependencies(self):
        env = os.environ.copy()
        env.pop("RATKO_NO_GIT", None)
        env.pop("HEROKU_NO_GIT", None)
        env["PYTHONPATH"] = str(ROOT)
        code = (
            "import sys\n"
            "sys.argv = [sys.argv[0]]\n"
            "import heroku.version\n"
            "assert 'git' not in sys.modules, 'heroku.version eagerly imported git'\n"
            "assert isinstance(heroku.version.branch, str) and heroku.version.branch\n"
            "import heroku.main\n"
            "import heroku.utils.git\n"
            "import heroku.validators\n"
            "import heroku.utils.entity\n"
            "import heroku.modules.translate\n"
            "import heroku.modules.updater\n"
            "import heroku.modules.heroku_info\n"
            "import heroku.modules.loader\n"
            "loaded = [m for m in ('git', 'emoji', 'requests', 'psutil', 'deep_translator', 'aiohttp') if m in sys.modules]\n"
            "assert not loaded, f'Eagerly imported: {loaded}'\n"
            "assert '🚀' in heroku.validators.ALLOWED_EMOJIS\n"
            "assert 'emoji' in sys.modules\n"
            "if not heroku.version.NO_GIT:\n"
            "    assert heroku.version.git is not None\n"
            "    assert 'git' in sys.modules\n"
        )
        res = subprocess.run(
            [sys.executable, "-c", code],
            env=env,
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertEqual(res.returncode, 0, msg=res.stderr or res.stdout)


if __name__ == "__main__":
    unittest.main()
