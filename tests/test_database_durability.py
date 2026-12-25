"""Regression tests for database fail-closed reads, schema validation, and Redis durability."""

import asyncio
import collections
import contextlib
import copy
import functools
import json
import logging
import os
import re
import shutil
import stat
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
    logger = Mock()
    namespace = {
        "asyncio": asyncio,
        "collections": collections,
        "contextlib": contextlib,
        "copy": copy,
        "json": json,
        "logging": logging,
        "orjson": orjson,
        "os": os,
        "re": re,
        "threading": threading,
        "time": time,
        "Path": Path,
        "logger": logger,
        "main": SimpleNamespace(_atomic_write_text=atomic_write_text),
        "utils": SimpleNamespace(
            is_serializable=is_serializable,
            run_sync=run_sync,
        ),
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


class LocalDatabaseDurabilityTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.tmpdir = Path(tempfile.mkdtemp(prefix="ratko-db-durability-"))
        self.addCleanup(shutil.rmtree, self.tmpdir, True)
        self.db_cls, self.ns, self.logger = make_database_factory()

    def make_db(self, tg_id=42):
        db = self.db_cls(SimpleNamespace(tg_id=tg_id))
        db._db_file = self.tmpdir / f"config-{tg_id}.json"
        return db

    async def test_corrupt_local_json_backs_up_with_0600_and_blocks_writes(self):
        db = self.make_db()
        original = b"{bad json"
        db._db_file.write_bytes(original)

        db.read()

        self.assertEqual(dict(db), {})
        self.assertTrue(db._writes_blocked)

        backups = sorted(self.tmpdir.glob("config-42.json.corrupt-*"))
        self.assertEqual(len(backups), 1)
        self.assertEqual(backups[0].read_bytes(), original)
        self.assertEqual(stat.S_IMODE(backups[0].stat().st_mode), 0o600)

        # Both debounced set() (inside running loop), direct save(), and exit flush refuse writes
        self.assertFalse(db.set("Mod", "key", "value"))
        self.assertFalse(db.save())
        self.assertFalse(db._save_scheduled)
        db._flush_pending()

        self.assertEqual(db._db_file.read_bytes(), original)
        self.assertTrue(db._writes_blocked)
        self.logger.warning.assert_called_once()

    def test_corrupt_local_json_blocks_sync_set_without_event_loop(self):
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

    def test_invalid_utf8_local_file_backs_up_raw_bytes_and_blocks_writes(self):
        db = self.make_db()
        raw = b"\xff\xfe{not utf8"
        db._db_file.write_bytes(raw)

        db.read()

        self.assertEqual(dict(db), {})
        self.assertTrue(db._writes_blocked)
        backups = sorted(self.tmpdir.glob("config-42.json.corrupt-*"))
        self.assertEqual(len(backups), 1)
        self.assertEqual(backups[0].read_bytes(), raw)
        self.assertEqual(stat.S_IMODE(backups[0].stat().st_mode), 0o600)
        self.assertFalse(db.save())
        self.assertEqual(db._db_file.read_bytes(), raw)

    def test_repeated_corrupt_reads_do_not_clobber_existing_backups(self):
        fixed_time = SimpleNamespace(
            time=time.time,
            strftime=lambda fmt: "20261225-120000",
        )
        db_cls, _, _ = make_database_factory({"time": fixed_time})

        db1 = db_cls(SimpleNamespace(tg_id=42))
        db1._db_file = self.tmpdir / "config-42.json"
        db1._db_file.write_bytes(b"{first")
        db1.read()

        db2 = db_cls(SimpleNamespace(tg_id=42))
        db2._db_file = self.tmpdir / "config-42.json"
        db2._db_file.write_bytes(b"{second")
        db2.read()

        first_backup = self.tmpdir / "config-42.json.corrupt-20261225-120000"
        second_backup = self.tmpdir / "config-42.json.corrupt-20261225-120000-1"
        self.assertTrue(first_backup.exists())
        self.assertTrue(second_backup.exists())
        self.assertEqual(first_backup.read_bytes(), b"{first")
        self.assertEqual(second_backup.read_bytes(), b"{second")

    def test_unreadable_local_path_blocks_writes_without_crashing(self):
        db = self.make_db()
        # A directory triggers IsADirectoryError (OSError) even under root
        db._db_file.mkdir()

        db.read()

        self.assertEqual(dict(db), {})
        self.assertTrue(db._writes_blocked)
        self.assertFalse(db.save())
        self.assertEqual(list(self.tmpdir.glob("config-42.json.corrupt-*")), [])
        # Single exception log (no redundant second traceback from _backup_corrupt_file)
        self.logger.exception.assert_called_once()

    def test_backup_corrupt_file_refuses_symlink_source(self):
        db = self.make_db()
        target = self.tmpdir / "outside-secret.json"
        target.write_bytes(b"{not valid")
        db._db_file.symlink_to(target)

        db.read()

        self.assertEqual(dict(db), {})
        self.assertTrue(db._writes_blocked)
        self.assertEqual(list(self.tmpdir.glob("config-42.json.corrupt-*")), [])
        self.assertFalse(db.save())
        self.assertEqual(target.read_bytes(), b"{not valid")

    def test_backup_corrupt_file_unlinks_partial_file_on_write_or_fsync_error(self):
        db = self.make_db()
        db._db_file.write_bytes(b"{bad json")

        with patch.object(self.ns["os"], "fsync", side_effect=OSError("disk full")):
            backup = db._backup_corrupt_file()

        self.assertIsNone(backup)
        self.assertEqual(list(self.tmpdir.glob("config-42.json.corrupt-*")), [])

    def test_deeply_nested_local_json_recursion_error_blocks_writes_and_backs_up(self):
        db = self.make_db()
        depth = sys.getrecursionlimit() + 200
        payload = (b"[" * depth) + (b"]" * depth)
        db._db_file.write_bytes(payload)

        db.read()

        self.assertEqual(dict(db), {})
        self.assertTrue(db._writes_blocked)
        backups = sorted(self.tmpdir.glob("config-42.json.corrupt-*"))
        self.assertEqual(len(backups), 1)
        self.assertEqual(backups[0].read_bytes(), payload)
        self.assertFalse(db.save())

    def test_missing_local_file_starts_clean_and_allows_writes(self):
        db = self.make_db()
        self.assertFalse(db._db_file.exists())

        db.read()

        self.assertEqual(dict(db), {})
        self.assertFalse(db._writes_blocked)
        self.assertTrue(db.set("Mod", "key", "value"))
        self.assertTrue(db.save())
        self.assertEqual(
            json.loads(db._db_file.read_text(encoding="utf-8")),
            {"Mod": {"key": "value"}},
        )
        self.assertEqual(list(self.tmpdir.glob("config-42.json.corrupt-*")), [])

    def test_invalid_local_schema_backs_up_and_blocks_without_partial_load(self):
        payloads = [
            ("root_list", b"[]"),
            ("root_string", b'"x"'),
            ("root_int", b"123"),
            ("root_null", b"null"),
            ("section_list", b'{"BadMod": [1, 2]}'),
            ("section_string_with_valid_sibling", b'{"GoodMod": {"a": 1}, "BadMod": "oops"}'),
            ("section_null", b'{"BadMod": null}'),
        ]
        for idx, (label, payload) in enumerate(payloads, start=100):
            with self.subTest(case=label):
                db = self.make_db(tg_id=idx)
                db._db_file.write_bytes(payload)

                db.read()

                self.assertEqual(dict(db), {})
                self.assertTrue(db._writes_blocked)
                backups = sorted(self.tmpdir.glob(f"config-{idx}.json.corrupt-*"))
                self.assertEqual(len(backups), 1)
                self.assertEqual(backups[0].read_bytes(), payload)
                self.assertEqual(stat.S_IMODE(backups[0].stat().st_mode), 0o600)
                self.assertFalse(db.save())
                db._flush_pending()
                self.assertEqual(db._db_file.read_bytes(), payload)

    def test_valid_local_schema_loads_and_saves_normally(self):
        db = self.make_db()
        valid = {"ModA": {"num": 1, "arr": [1, 2], "nested": {"x": True}}, "ModB": {}}
        db._db_file.write_text(json.dumps(valid), encoding="utf-8")

        db.read()

        self.assertFalse(db._writes_blocked)
        self.assertEqual(dict(db), valid)
        self.assertTrue(db.set("ModA", "num", 2))
        self.assertTrue(db.save())
        self.assertEqual(
            json.loads(db._db_file.read_text(encoding="utf-8"))["ModA"]["num"],
            2,
        )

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
            json.loads(db._db_file.read_text(encoding="utf-8")),
            {"RestoredMod": {"ok": True}},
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


if __name__ == "__main__":
    unittest.main()
