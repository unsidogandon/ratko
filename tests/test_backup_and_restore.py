"""Regression tests for Backup, Restore, schedule loop, and module-file isolation."""

import asyncio
import contextlib
import copy
import datetime
import html
import inspect
import io
import logging
import math
import os
import re
import shutil
import tempfile
import time
import unittest
import warnings
import zipfile
from pathlib import Path, PurePosixPath
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock, patch

import orjson
from herokutl.tl.types import PeerChannel

from test_database_durability import FakeRedis, make_database_factory, read_sqlite_kv
from test_runtime_performance import load_definition


class _DummyModuleBase:
    """Minimal loader.Module stand-in exposing get/set against self._db."""

    def get(self, key, default=None):
        return self._db.get(self.__class__.__name__, key, default)

    def set(self, key, value):
        return self._db.set(self.__class__.__name__, key, value)


class _DummyLoaderMod(_DummyModuleBase):
    def __init__(self, db):
        self._db = db


_DummyLoaderMod.__name__ = "LoaderMod"


def _make_zip_bytes(entries: list[tuple[str, bytes]]) -> bytes:
    """Build a ZIP archive preserving duplicate entries in exact order."""
    buf = io.BytesIO()
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", UserWarning)
        with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as zf:
            for name, data in entries:
                zf.writestr(name, data)
    return buf.getvalue()


def _corrupt_zip_entry_crc(raw_zip: bytes) -> bytes:
    """Corrupt the stored CRC-32 of the last entry in a ZIP so reading it fails."""
    data = bytearray(raw_zip)
    # Find the last central directory header (PK\x01\x02) and flip a byte in its CRC-32
    cd_pos = data.rfind(b"PK\x01\x02")
    assert cd_pos != -1, "Central directory header not found"
    data[cd_pos + 16] ^= 0xFF
    # Also flip the matching local file header CRC-32 (PK\x03\x04)
    lh_pos = data.rfind(b"PK\x03\x04", 0, cd_pos)
    assert lh_pos != -1, "Local file header not found"
    data[lh_pos + 14] ^= 0xFF
    return bytes(data)


def _make_backup_harness(
    tmpdir: Path,
    *,
    tg_id: int = 123,
    redis_client=None,
    has_loader_mod: bool = True,
):
    db_cls, db_ns, _ = make_database_factory()
    atomic_write_text = db_ns["main"]._atomic_write_text

    client = SimpleNamespace(tg_id=tg_id, get_messages=AsyncMock(return_value=[]))
    db = db_cls(client)
    db._db_file = tmpdir / f"config-{tg_id}.db"
    if redis_client is not None:
        db._redis = redis_client

    loaded_mods_dir = tmpdir / "loaded_modules"
    loaded_mods_dir.mkdir(parents=True, exist_ok=True)

    class StopLoop(Exception):
        pass

    module_config_cls = type("ModuleConfig", (), {})
    library_cls = type("Library", (), {})
    save_module_config = load_definition(
        "heroku/loader.py",
        "save_module_config",
        {"ModuleConfig": module_config_cls, "Library": library_cls},
    )

    loader_ns = SimpleNamespace(
        Module=_DummyModuleBase,
        ModuleConfig=module_config_cls,
        Library=library_cls,
        save_module_config=save_module_config,
        StopLoop=StopLoop,
        LOADED_MODULES_DIR=str(loaded_mods_dir),
        LOADED_MODULES_PATH=loaded_mods_dir,
        tds=lambda cls: cls,
        command=lambda *a, **kw: (lambda fn: fn),
        callback_handler=lambda *a, **kw: (lambda fn: fn),
        loop=lambda *a, **kw: (lambda fn: fn),
    )

    answers = []
    answer_files = []

    async def fake_answer(target, text, **kwargs):
        answers.append((target, text, kwargs))
        return SimpleNamespace(target=target, text=text, kwargs=kwargs)

    async def fake_answer_file(target, file_obj, **kwargs):
        answer_files.append((target, file_obj, kwargs))
        return SimpleNamespace(target=target, file=file_obj, kwargs=kwargs)

    utils_ns = SimpleNamespace(
        answer=AsyncMock(side_effect=fake_answer),
        answer_file=AsyncMock(side_effect=fake_answer_file),
        escape_html=html.escape,
        get_args_raw=lambda msg: getattr(msg, "raw_args", ""),
        get_topic_id=AsyncMock(return_value=77),
        wait_for_content_channel=AsyncMock(return_value=999000),
        is_private_asset_channel=AsyncMock(return_value=True),
        chunks=lambda items, n: [items[i : i + n] for i in range(0, len(items), n)],
    )

    backup_logger = Mock()
    ns = {
        "asyncio": asyncio,
        "contextlib": contextlib,
        "copy": copy,
        "datetime": datetime,
        "html": html,
        "inspect": inspect,
        "io": io,
        "logging": logging,
        "math": math,
        "os": os,
        "re": re,
        "time": time,
        "zipfile": zipfile,
        "orjson": orjson,
        "Path": Path,
        "PurePosixPath": PurePosixPath,
        "Message": object,
        "PeerChannel": PeerChannel,
        "BotInlineCall": object,
        "loader": loader_ns,
        "main": SimpleNamespace(_atomic_write_text=atomic_write_text),
        "utils": utils_ns,
        "logger": backup_logger,
    }
    backup_cls = load_definition("heroku/modules/heroku_backup.py", "HerokuBackupMod", ns)
    mod = backup_cls()
    mod._db = db
    mod._client = client
    mod.tg_id = tg_id
    mod._content_channel_id = 999000
    mod.get_prefix = lambda: "."
    mod.invoke = AsyncMock()

    loader_mod = _DummyLoaderMod(db) if has_loader_mod else False
    # Real Modules.lookup() returns False on miss
    mod.lookup = lambda name: loader_mod if (name == "LoaderMod" and loader_mod) else False

    bot_calls = []

    async def fake_bot_call(coro_or_req):
        if asyncio.iscoroutine(coro_or_req):
            res = await coro_or_req
        else:
            res = coro_or_req
        bot_calls.append(res)
        return res

    fake_bot = Mock(side_effect=fake_bot_call)
    fake_bot.send_document = AsyncMock(return_value=SimpleNamespace(id=555))
    fake_bot.send_photo = AsyncMock()

    mod.inline = SimpleNamespace(
        init_complete=True,
        bot=fake_bot,
        generate_markup=lambda m: m,
    )

    mod.strings = {
        "name": "RatkoBackup",
        "period": "select period",
        "saved": "saved {prefix}",
        "saved_bot": "saved_bot {prefix}",
        "never": "never {prefix}",
        "never_bot": "never_bot {prefix}",
        "invalid_args": "invalid_args",
        "backup_caption": "backup_caption {prefix}",
        "backupall_info": "backupall_info {prefix}",
        "restoring_backup": "restoring_backup",
        "all_restored_bot": "all_restored_bot",
        "all_restored": "all_restored",
        "reply_to_file": "reply_to_file",
        "restore_failed": "restore_failed {prefix}",
        "backup_topic_missing": "backup_topic_missing {prefix}",
        "db_restored": "db_restored",
        "modules_backup": "modules_backup {} {}",
        "mods_restored": "mods_restored",
        "backup_sent": "backup_sent {}",
        "backupall_sent": "backupall_sent {}",
        "db_warning": "db_warning",
        "advice_converting": "advice_converting",
        "converting_db": "converting_db",
        "probably_zip": "probably_zip {}",
    }

    return SimpleNamespace(
        mod=mod,
        db=db,
        client=client,
        loader_mod=loader_mod,
        loaded_mods_dir=loaded_mods_dir,
        utils=utils_ns,
        main=ns["main"],
        answers=answers,
        answer_files=answer_files,
        bot_calls=bot_calls,
        logger=backup_logger,
        StopLoop=StopLoop,
        backup_cls=backup_cls,
        ns=ns,
    )


def _make_reply_message(payload: bytes | None, *, peer_id: int = 1001):
    reply = SimpleNamespace(
        media=object(),
        download_media=AsyncMock(return_value=payload),
    )
    return SimpleNamespace(
        peer_id=peer_id,
        get_reply_message=AsyncMock(return_value=reply),
    )


def _make_restore_callback(payload: bytes | None, *, msg_id: int = 777, chat_id: int = -100999000):
    answered = []

    async def fake_call_answer(text, **kwargs):
        answered.append((text, kwargs))
        return (text, kwargs)

    call = SimpleNamespace(
        data="heroku/backupall/restore",
        message=SimpleNamespace(message_id=msg_id, chat=SimpleNamespace(id=chat_id)),
        answer=fake_call_answer,
        delete=AsyncMock(),
    )
    msg_obj = SimpleNamespace(download_media=AsyncMock(return_value=payload))
    return call, msg_obj, answered


class RestoreValidationAndRollbackTest(unittest.IsolatedAsyncioTestCase):
    async def test_restore_ignores_callbacks_outside_backup_channel(self):
        h = _make_backup_harness(self.tmpdir)
        call, _, _ = _make_restore_callback(b"", chat_id=1001)
        await h.mod.restore(call)
        h.client.get_messages.assert_not_awaited()
        h.mod.invoke.assert_not_awaited()

    async def test_backup_files_never_fall_back_to_command_chat(self):
        h = _make_backup_harness(self.tmpdir)
        h.utils.get_topic_id.return_value = None
        msg = SimpleNamespace(peer_id=1001)
        await h.mod.backupmods(msg)
        await h.mod.convert(msg, "y", "{}")
        h.utils.answer_file.assert_not_awaited()
        h.mod.inline.bot.send_document.assert_not_awaited()
        h.utils.get_topic_id.return_value = 77
        h.utils.is_private_asset_channel.return_value = False
        h.answers.clear()
        await h.mod.backupmods(msg)
        h.utils.is_private_asset_channel.assert_awaited_once_with(
            h.client, PeerChannel(999000)
        )
        peer_arg = h.utils.is_private_asset_channel.await_args.args[1]
        self.assertIsInstance(peer_arg, PeerChannel)
        self.assertEqual(len(h.answers), 1)
        self.assertIn("ratko-userbot", h.answers[0][1])
        h.utils.answer_file.assert_not_awaited()
        h.mod.inline.bot.send_document.assert_not_awaited()

    async def test_assert_backup_destination_uses_peer_channel_and_handlers_catch_permission_error(self):
        h = _make_backup_harness(self.tmpdir)

        # Direct _assert_backup_destination normalizes channel IDs and passes PeerChannel
        for raw_id in (999000, -100999000, "-100999000"):
            h.utils.is_private_asset_channel.reset_mock()
            h.utils.is_private_asset_channel.return_value = True
            h.mod._content_channel_id = raw_id
            await h.mod._assert_backup_destination()
            h.utils.is_private_asset_channel.assert_awaited_once_with(
                h.client, PeerChannel(999000)
            )
            self.assertIsInstance(
                h.utils.is_private_asset_channel.await_args.args[1], PeerChannel
            )

        h.mod._content_channel_id = 999000
        h.utils.is_private_asset_channel.return_value = False
        with self.assertRaises(PermissionError):
            await h.mod._assert_backup_destination()

        # Interactive entrypoints catch PermissionError and show an actionable message
        msg = SimpleNamespace(peer_id=1001)
        for name, coro_fn in (
            ("backupdb", lambda: h.mod.backupdb(msg)),
            ("backupmods", lambda: h.mod.backupmods(msg)),
            ("backupall", lambda: h.mod.backupall(msg)),
            ("convert", lambda: h.mod.convert(msg, "y", "{}")),
        ):
            with self.subTest(entrypoint=name):
                h.answers.clear()
                h.utils.is_private_asset_channel.reset_mock()
                h.mod.inline.bot.send_document.reset_mock()
                await coro_fn()
                h.utils.is_private_asset_channel.assert_awaited_once_with(
                    h.client, PeerChannel(999000)
                )
                h.mod.inline.bot.send_document.assert_not_awaited()
                self.assertTrue(
                    any(
                        "ratko-userbot" in text and "participants/bots" in text
                        for _, text, _ in h.answers
                    ),
                    f"Expected actionable unsafe-channel message for {name}, got {h.answers!r}",
                )

        # Background handler logs a warning and backs off cleanly without crashing
        h.logger.warning.reset_mock()
        h.logger.exception.reset_mock()
        h.mod.set("period", 3600)
        h.mod.set("last_backup", 1)
        h.mod._wait_backoff = AsyncMock()
        await h.mod.handler()
        h.logger.warning.assert_called_once()
        h.logger.exception.assert_not_called()
        h.mod._wait_backoff.assert_awaited_once()
        h.mod.inline.bot.send_document.assert_not_awaited()
        self.assertEqual(h.mod.get("last_backup"), 1)

    async def test_read_modules_rejects_leading_underscore_filenames(self):
        h = _make_backup_harness(self.tmpdir, tg_id=123)
        for entry in ("_hidden_123.py", "sub/_hidden_123.py"):
            with self.subTest(entry=entry):
                archive = _make_zip_bytes([("db_mods.json", b"{}"), (entry, b"x = 1\n")])
                with self.assertRaisesRegex(ValueError, "Unsafe module filename"):
                    h.mod._read_modules(archive)
                h.answers.clear()
                await h.mod.restoremods(_make_reply_message(archive))
                self.assertTrue(
                    any("restore_failed" in text for _, text, _ in h.answers)
                )
                self.assertEqual(list(h.loaded_mods_dir.iterdir()), [])
                h.mod.invoke.assert_not_awaited()

    async def test_apply_restore_discards_save_markers_before_persist_and_restores_on_failure(self):
        h = _make_backup_harness(self.tmpdir)
        loader_ns = h.ns["loader"]

        def make_marked_component(*, is_library=False):
            comp = loader_ns.Library() if is_library else SimpleNamespace()
            comp.config = loader_ns.ModuleConfig()
            comp.config._config = {
                "opt": SimpleNamespace(value="stale", _save_marker=True)
            }
            comp.pointer = Mock(return_value={})
            comp._lib_pointer = Mock(return_value={})
            return comp

        mod_comp = make_marked_component(is_library=False)
        lib_comp = make_marked_component(is_library=True)
        h.mod.allmodules = SimpleNamespace(modules=[mod_comp], libraries=[lib_comp])

        # 1. During async _persist_db(), markers must ALREADY be discarded
        # (closing the Redis _config_autosaver race window).
        observed_markers_during_persist = []

        async def persist_ok():
            observed_markers_during_persist.append(
                (
                    hasattr(mod_comp.config._config["opt"], "_save_marker"),
                    hasattr(lib_comp.config._config["opt"], "_save_marker"),
                )
            )
            return True

        h.mod._persist_db = persist_ok
        await h.mod._apply_restore(db_data={"heroku.main": {"v": "restored"}})
        self.assertEqual(observed_markers_during_persist, [(False, False)])
        self.assertFalse(hasattr(mod_comp.config._config["opt"], "_save_marker"))
        self.assertFalse(hasattr(lib_comp.config._config["opt"], "_save_marker"))

        # 2. If _persist_db() returns False or raises, markers MUST be restored on rollback.
        for label, failing_persist in (
            ("returns_false", AsyncMock(return_value=False)),
            ("raises_error", AsyncMock(side_effect=RuntimeError("redis down"))),
        ):
            with self.subTest(case=label):
                mod_comp.config._config["opt"]._save_marker = True
                lib_comp.config._config["opt"]._save_marker = True
                h.mod._persist_db = failing_persist
                with self.assertRaises(RuntimeError):
                    await h.mod._apply_restore(db_data={"heroku.main": {"v": "new"}})
                self.assertTrue(hasattr(mod_comp.config._config["opt"], "_save_marker"))
                self.assertTrue(hasattr(lib_comp.config._config["opt"], "_save_marker"))
                self.assertEqual(dict(h.db), {"heroku.main": {"v": "restored"}})

    async def test_restoremods_rolls_back_atomically_when_unrelated_db_section_has_numeric_collision(self):
        h = _make_backup_harness(self.tmpdir)
        initial_db = {
            "LoaderMod": {"loaded_modules": {"OldMod": "https://old.example/o.py"}},
            "BrokenMod": {"-2": "saved"},
        }
        h.db.update(copy.deepcopy(initial_db))
        self.assertTrue(h.db.save())
        prev_saved_cells = dict(h.db._saved_cells)
        prev_saved_owners = set(h.db._saved_owners)

        old_py = h.loaded_mods_dir / "OldMod_123.py"
        old_py.write_bytes(b"# old mod\n")

        # Unrelated section gets a direct dict numeric key collision
        h.db["BrokenMod"][-2] = "collision"

        mods_zip = _make_zip_bytes(
            [
                ("db_mods.json", b'{"NewMod": "https://new.example/n.py"}'),
                ("OldMod_123.py", b"# modified old mod\n"),
                ("NewMod_123.py", b"# brand new mod\n"),
            ]
        )

        await h.mod.restoremods(_make_reply_message(mods_zip))

        self.assertTrue(any("restore_failed" in text for _, text, _ in h.answers))
        h.mod.invoke.assert_not_awaited()

        # In-memory DB, cached SQLite metadata, and disk files all rolled back cleanly
        self.assertEqual(
            h.db.get("LoaderMod", "loaded_modules"),
            {"OldMod": "https://old.example/o.py"},
        )
        self.assertEqual(h.db._saved_cells, prev_saved_cells)
        self.assertEqual(h.db._saved_owners, prev_saved_owners)
        self.assertEqual(old_py.read_bytes(), b"# old mod\n")
        self.assertFalse((h.loaded_mods_dir / "NewMod_123.py").exists())

        # SQLite on disk must have NO partial write of NewMod
        self.assertEqual(read_sqlite_kv(h.db._db_file), initial_db)
        h.db.close()

        # Fresh Database reload from SQLite stays 100% synced with rolled-back state
        db_cls, _, _ = make_database_factory()
        reloaded = db_cls(SimpleNamespace(tg_id=123))
        reloaded._db_file = h.db._db_file
        try:
            reloaded.read()
            self.assertFalse(reloaded._writes_blocked)
            self.assertEqual(
                reloaded.get("LoaderMod", "loaded_modules"),
                {"OldMod": "https://old.example/o.py"},
            )
            self.assertEqual(dict(reloaded), initial_db)
        finally:
            reloaded.close()

    async def test_prefixed_content_channel_id_normalizes_for_backups_links_and_restore(self):
        for raw_id in (-100999000, "-100999000"):
            with self.subTest(raw_id=raw_id):
                subdir = self.tmpdir / f"chan-{type(raw_id).__name__}"
                subdir.mkdir()
                h = _make_backup_harness(subdir)
                h.utils.wait_for_content_channel.return_value = raw_id
                msg = SimpleNamespace(peer_id=1001)

                for name, coro_fn in (
                    ("backupdb", lambda: h.mod.backupdb(msg)),
                    ("backupmods", lambda: h.mod.backupmods(msg)),
                    ("backupall", lambda: h.mod.backupall(msg)),
                    ("convert", lambda: h.mod.convert(msg, "y", "{}")),
                ):
                    with self.subTest(entrypoint=name):
                        h.mod._content_channel_id = raw_id
                        h.answers.clear()
                        h.mod.inline.bot.send_document.reset_mock()
                        h.utils.is_private_asset_channel.reset_mock()

                        await coro_fn()

                        h.utils.is_private_asset_channel.assert_awaited_once_with(
                            h.client, PeerChannel(999000)
                        )
                        h.mod.inline.bot.send_document.assert_awaited_once()
                        sent_chat_id = h.mod.inline.bot.send_document.await_args.args[0]
                        self.assertEqual(sent_chat_id, -100999000)
                        self.assertEqual(h.mod._content_channel_id, 999000)
                        self.assertTrue(
                            any(
                                "https://t.me/c/999000/77/555" in text
                                for _, text, _ in h.answers
                            ),
                            f"Expected normalized t.me/c link for {name}, got {h.answers!r}",
                        )

                # Background handler also normalizes DB channel_id before sending
                h.mod._content_channel_id = None
                h.db.set("heroku.forums", "channel_id", raw_id)
                h.mod.set("period", 3600)
                h.mod.set("last_backup", 1)
                h.mod.inline.bot.send_document.reset_mock()
                await h.mod.handler()
                h.mod.inline.bot.send_document.assert_awaited_once()
                self.assertEqual(
                    h.mod.inline.bot.send_document.await_args.args[0], -100999000
                )
                self.assertEqual(h.mod._content_channel_id, 999000)

                # restore() callback matches -100999000 even when _content_channel_id is prefixed
                h.mod._content_channel_id = raw_id
                h.answers.clear()
                confirm_call, _, _ = _make_restore_callback(b"", chat_id=-100999000)
                confirm_call.data = "heroku/backupall/restore/confirm"
                await h.mod.restore(confirm_call)
                self.assertEqual(len(h.answers), 1)
                self.assertIn("Are you sure", h.answers[0][1])

                # Also works when _content_channel_id is unset and DB holds the prefixed ID
                h.mod._content_channel_id = None
                h.db.set("heroku.forums", "channel_id", raw_id)
                backup_bytes = _make_zip_bytes(
                    [
                        ("db.json", orjson.dumps({"heroku.main": {"ok": True}})),
                        ("mods.zip", _make_zip_bytes([("db_mods.json", b"{}")])),
                    ]
                )
                restore_call, msg_obj, answered = _make_restore_callback(
                    backup_bytes, chat_id=-100999000
                )
                h.client.get_messages = AsyncMock(return_value=[msg_obj])
                h.mod.invoke.reset_mock()
                await h.mod.restore(restore_call)
                self.assertEqual(len(answered), 1)
                self.assertEqual(answered[0][0], "all_restored_bot")
                h.mod.invoke.assert_awaited_once_with("restart", "-f", peer=-100999000)
                h.db.close()

    async def test_rejects_foreign_account_before_restore(self):
        h = _make_backup_harness(self.tmpdir, tg_id=123)
        manifest = ("db_mods.json", b"{}")
        other = h.loaded_mods_dir / "Other_9123.py"
        other.write_bytes(b"original")
        with self.assertRaisesRegex(ValueError, "account"):
            h.mod._read_modules(_make_zip_bytes([manifest, (other.name, b"changed")]))
        self.assertEqual(other.read_bytes(), b"original")

    def setUp(self):
        self.tmpdir = Path(tempfile.mkdtemp(prefix="ratko-backup-test-"))

    def tearDown(self):
        shutil.rmtree(self.tmpdir, ignore_errors=True)

    # --- #15: Corrupt mods.zip inside .backup must not mutate DB or disk ---

    async def test_restoreall_and_callback_corrupt_mods_zip_leave_db_and_disk_untouched(self):
        for mode in ("restoreall", "callback"):
            with self.subTest(mode=mode):
                subdir = self.tmpdir / f"case-{mode}"
                subdir.mkdir()
                h = _make_backup_harness(subdir)

                initial_db = {
                    "heroku.main": {"keep": "live"},
                    "LoaderMod": {"loaded_modules": {"OldMod": "https://old.example/mod.py"}},
                }
                h.db.update(copy.deepcopy(initial_db))
                self.assertTrue(h.db.save())
                existing_py = h.loaded_mods_dir / "Existing_123.py"
                existing_py.write_bytes(b"# live module\n")

                bad_backup = _make_zip_bytes(
                    [
                        ("db.json", orjson.dumps({"heroku.main": {"keep": "new"}})),
                        ("mods.zip", b"this is not a zip archive"),
                    ]
                )

                if mode == "restoreall":
                    msg = _make_reply_message(bad_backup)
                    await h.mod.restoreall(msg)
                    self.assertTrue(
                        any("restore_failed" in text for _, text, _ in h.answers)
                    )
                else:
                    call, msg_obj, answered = _make_restore_callback(bad_backup)
                    h.client.get_messages = AsyncMock(return_value=[msg_obj])
                    await h.mod.restore(call)
                    self.assertEqual(len(answered), 1)
                    self.assertIn("restore_failed", answered[0][0])

                self.assertEqual(dict(h.db), initial_db)
                self.assertEqual(read_sqlite_kv(h.db._db_file), initial_db)
                self.assertEqual(existing_py.read_bytes(), b"# live module\n")
                self.assertEqual([p.name for p in h.loaded_mods_dir.iterdir()], ["Existing_123.py"])
                h.mod.invoke.assert_not_awaited()
                h.db.close()

    async def test_restoreall_corrupt_py_entry_in_mods_zip_does_not_mutate_anything(self):
        h = _make_backup_harness(self.tmpdir)
        initial_db = {"heroku.main": {"keep": "live"}}
        h.db.update(copy.deepcopy(initial_db))
        self.assertTrue(h.db.save())

        good_mods = _make_zip_bytes(
            [
                ("db_mods.json", orjson.dumps({"NewMod": "https://example.com/new.py"})),
                ("First_123.py", b"print('first')\n"),
                ("Broken_123.py", b"print('broken')\n"),
            ]
        )
        corrupt_mods = _corrupt_zip_entry_crc(good_mods)
        backup = _make_zip_bytes(
            [
                ("db.json", orjson.dumps({"heroku.main": {"keep": "replaced"}})),
                ("mods.zip", corrupt_mods),
            ]
        )

        msg = _make_reply_message(backup)
        await h.mod.restoreall(msg)

        self.assertTrue(any("restore_failed" in text for _, text, _ in h.answers))
        self.assertEqual(dict(h.db), initial_db)
        self.assertEqual(list(h.loaded_mods_dir.iterdir()), [])
        h.mod.invoke.assert_not_awaited()

    async def test_disk_write_failure_rolls_back_earlier_py_files_and_keeps_db(self):
        h = _make_backup_harness(self.tmpdir)
        initial_db = {"heroku.main": {"k": "orig"}}
        h.db.update(copy.deepcopy(initial_db))
        self.assertTrue(h.db.save())

        existing = h.loaded_mods_dir / "Alpha_123.py"
        existing.write_bytes(b"# original alpha\n")

        mods_zip = _make_zip_bytes(
            [
                ("db_mods.json", orjson.dumps({"Alpha": "https://example.com/a.py"})),
                ("Alpha_123.py", b"# updated alpha\n"),
                ("Beta_123.py", b"# brand new beta\n"),
                ("Gamma_123.py", b"# will fail\n"),
            ]
        )
        backup = _make_zip_bytes(
            [
                ("db.json", orjson.dumps({"heroku.main": {"k": "new"}})),
                ("mods.zip", mods_zip),
            ]
        )

        real_atomic = h.main._atomic_write_text

        def flaky_write(path, content):
            if Path(path).name == "Gamma_123.py":
                raise OSError("simulated disk full")
            return real_atomic(path, content)

        h.main._atomic_write_text = flaky_write

        await h.mod.restoreall(_make_reply_message(backup))

        self.assertTrue(any("restore_failed" in text for _, text, _ in h.answers))
        self.assertEqual(dict(h.db), initial_db)
        self.assertEqual(existing.read_bytes(), b"# original alpha\n")
        self.assertFalse((h.loaded_mods_dir / "Beta_123.py").exists())
        self.assertFalse((h.loaded_mods_dir / "Gamma_123.py").exists())
        h.mod.invoke.assert_not_awaited()

    async def test_symlink_target_rejects_overwrite_and_rolls_back_earlier_files(self):
        h = _make_backup_harness(self.tmpdir)
        initial_db = {"heroku.main": {"k": "orig"}}
        h.db.update(copy.deepcopy(initial_db))
        self.assertTrue(h.db.save())

        outside = self.tmpdir / "outside.txt"
        outside.write_bytes(b"sensitive outside data")
        sym_path = h.loaded_mods_dir / "Symlink_123.py"
        sym_path.symlink_to(outside)

        existing = h.loaded_mods_dir / "First_123.py"
        existing.write_bytes(b"# original first\n")

        mods_zip = _make_zip_bytes(
            [
                ("db_mods.json", b'{"First": "https://example.com/f.py"}'),
                ("First_123.py", b"# overwritten first\n"),
                ("BrandNew_123.py", b"# brand new\n"),
                ("Symlink_123.py", b"# should never write through symlink\n"),
            ]
        )

        await h.mod.restoremods(_make_reply_message(mods_zip))

        self.assertTrue(any("restore_failed" in text for _, text, _ in h.answers))
        self.assertEqual(dict(h.db), initial_db)
        self.assertEqual(existing.read_bytes(), b"# original first\n")
        self.assertFalse((h.loaded_mods_dir / "BrandNew_123.py").exists())
        self.assertTrue(sym_path.is_symlink())
        self.assertEqual(outside.read_bytes(), b"sensitive outside data")
        h.mod.invoke.assert_not_awaited()

    # --- #18: restoremods validation ---

    async def test_restoremods_rejects_missing_or_invalid_manifest_and_corrupt_py(self):
        cases = {
            "missing_manifest": _make_zip_bytes([("Foo_123.py", b"x = 1\n")]),
            "invalid_manifest_json": _make_zip_bytes(
                [("db_mods.json", b"{not-json"), ("Foo_123.py", b"x = 1\n")]
            ),
            "invalid_manifest_schema_list": _make_zip_bytes(
                [("db_mods.json", b'["not", "a", "dict"]'), ("Foo_123.py", b"x = 1\n")]
            ),
            "invalid_manifest_schema_value": _make_zip_bytes(
                [("db_mods.json", b'{"Foo": 123}'), ("Foo_123.py", b"x = 1\n")]
            ),
            "corrupt_py_entry": _corrupt_zip_entry_crc(
                _make_zip_bytes(
                    [
                        ("db_mods.json", b'{"Foo": "https://example.com/foo.py"}'),
                        ("Foo_123.py", b"x = 1\n"),
                    ]
                )
            ),
            "invalid_json_mode_list": b'["a", "b"]',
            "invalid_json_mode_non_str_val": b'{"Foo": 42}',
        }

        for name, payload in cases.items():
            with self.subTest(case=name):
                subdir = self.tmpdir / name
                subdir.mkdir()
                h = _make_backup_harness(subdir)
                h.db.update(
                    {"LoaderMod": {"loaded_modules": {"Keep": "https://keep.example/k.py"}}}
                )
                self.assertTrue(h.db.save())

                await h.mod.restoremods(_make_reply_message(payload))

                self.assertTrue(
                    any("restore_failed" in text for _, text, _ in h.answers)
                )
                self.assertEqual(
                    h.db.get("LoaderMod", "loaded_modules"),
                    {"Keep": "https://keep.example/k.py"},
                )
                self.assertEqual(list(h.loaded_mods_dir.iterdir()), [])
                h.mod.invoke.assert_not_awaited()

    async def test_restoremods_json_zip_and_empty_zip_success(self):
        # JSON mode
        h1 = _make_backup_harness(self.tmpdir / "json-ok")
        h1.db.update({"LoaderMod": {"loaded_modules": {}}})
        self.assertTrue(h1.db.save())

        await h1.mod.restoremods(
            _make_reply_message(b'{"Alpha": "https://example.com/alpha.py"}')
        )
        self.assertEqual(
            h1.db.get("LoaderMod", "loaded_modules"),
            {"Alpha": "https://example.com/alpha.py"},
        )
        self.assertEqual(
            read_sqlite_kv(h1.db._db_file)["LoaderMod"]["loaded_modules"],
            {"Alpha": "https://example.com/alpha.py"},
        )
        h1.db.close()
        self.assertFalse(h1.db._save_scheduled)
        self.assertIsNone(h1.db._save_handle)
        h1.mod.invoke.assert_awaited_once_with("restart", "-f", peer=1001)

        # ZIP mode with module file
        h2 = _make_backup_harness(self.tmpdir / "zip-ok")
        mods_zip = _make_zip_bytes(
            [
                ("db_mods.json", b'{"Beta": "https://example.com/beta.py"}'),
                ("Beta_123.py", b"print('beta')\n"),
            ]
        )
        await h2.mod.restoremods(_make_reply_message(mods_zip))
        self.assertEqual(
            h2.db.get("LoaderMod", "loaded_modules"),
            {"Beta": "https://example.com/beta.py"},
        )
        self.assertEqual(
            (h2.loaded_mods_dir / "Beta_123.py").read_bytes(),
            b"print('beta')\n",
        )
        h2.mod.invoke.assert_awaited_once_with("restart", "-f", peer=1001)

        # Empty valid mods.zip (db_mods.json: {} with 0 .py files)
        h3 = _make_backup_harness(self.tmpdir / "empty-zip-ok")
        h3.db.update(
            {"LoaderMod": {"loaded_modules": {"Old": "https://example.com/old.py"}}}
        )
        self.assertTrue(h3.db.save())
        empty_mods_zip = _make_zip_bytes([("db_mods.json", b"{}")])
        await h3.mod.restoremods(_make_reply_message(empty_mods_zip))
        self.assertEqual(h3.db.get("LoaderMod", "loaded_modules"), {})
        self.assertEqual(list(h3.loaded_mods_dir.iterdir()), [])
        h3.mod.invoke.assert_awaited_once_with("restart", "-f", peer=1001)

    async def test_lookup_returning_false_works_for_backup_and_restore(self):
        h = _make_backup_harness(self.tmpdir, has_loader_mod=False)
        h.db.update(
            {"LoaderMod": {"loaded_modules": {"FromDb": "https://example.com/fromdb.py"}}}
        )
        self.assertTrue(h.db.save())
        (h.loaded_mods_dir / "Local_123.py").write_bytes(b"x = 1\n")

        # Backup succeeds when self.lookup("LoaderMod") returns False
        sent = []

        async def capture_doc(chat_id, archive, **kwargs):
            sent.append(archive.getvalue())
            return SimpleNamespace(id=1)

        h.mod.inline.bot.send_document = AsyncMock(side_effect=capture_doc)
        await h.mod.backupmods(SimpleNamespace(peer_id=1001))
        self.assertEqual(len(sent), 1)
        with zipfile.ZipFile(io.BytesIO(sent[0])) as zf:
            self.assertEqual(
                orjson.loads(zf.read("db_mods.json")),
                {"FromDb": "https://example.com/fromdb.py"},
            )

        # Restore also succeeds when self.lookup("LoaderMod") returns False
        mods_zip = _make_zip_bytes(
            [
                ("db_mods.json", b'{"Restored": "https://example.com/r.py"}'),
                ("Restored_123.py", b"y = 2\n"),
            ]
        )
        await h.mod.restoremods(_make_reply_message(mods_zip))
        self.assertEqual(
            h.db.get("LoaderMod", "loaded_modules"),
            {"Restored": "https://example.com/r.py"},
        )
        self.assertEqual((h.loaded_mods_dir / "Restored_123.py").read_bytes(), b"y = 2\n")
        h.mod.invoke.assert_awaited_once_with("restart", "-f", peer=1001)

    # --- #19: save() returning False must roll back DB and .py files ---

    async def test_save_failure_rolls_back_all_four_restore_flows(self):
        for flow in ("restoredb", "restoremods", "restoreall", "callback"):
            with self.subTest(flow=flow):
                subdir = self.tmpdir / f"save-fail-{flow}"
                subdir.mkdir()
                h = _make_backup_harness(subdir)

                initial_db = {
                    "heroku.main": {"v": "old"},
                    "LoaderMod": {"loaded_modules": {"Old": "https://old.example/o.py"}},
                }
                h.db.update(copy.deepcopy(initial_db))
                self.assertTrue(h.db.save())
                prev_last_saved = h.db._last_saved_data
                prev_saved_cells = dict(h.db._saved_cells)
                prev_saved_owners = set(h.db._saved_owners)
                prev_dirty_keys = set(h.db._dirty_keys)
                prev_full_sync = h.db._full_sync_needed

                existing_py = h.loaded_mods_dir / "Existing_123.py"
                existing_py.write_bytes(b"# before\n")

                # Force save() to fail
                h.db.save = Mock(return_value=False)

                mods_zip = _make_zip_bytes(
                    [
                        ("db_mods.json", b'{"New": "https://new.example/n.py"}'),
                        ("Existing_123.py", b"# overwritten\n"),
                        ("Added_123.py", b"# newly added\n"),
                    ]
                )
                full_backup = _make_zip_bytes(
                    [
                        ("db.json", orjson.dumps({"heroku.main": {"v": "new"}})),
                        ("mods.zip", mods_zip),
                    ]
                )

                if flow == "restoredb":
                    await h.mod.restoredb(
                        _make_reply_message(orjson.dumps({"heroku.main": {"v": "new"}}))
                    )
                    self.assertTrue(
                        any("restore_failed" in text for _, text, _ in h.answers)
                    )
                elif flow == "restoremods":
                    await h.mod.restoremods(_make_reply_message(mods_zip))
                    self.assertTrue(
                        any("restore_failed" in text for _, text, _ in h.answers)
                    )
                elif flow == "restoreall":
                    await h.mod.restoreall(_make_reply_message(full_backup))
                    self.assertTrue(
                        any("restore_failed" in text for _, text, _ in h.answers)
                    )
                else:
                    call, msg_obj, answered = _make_restore_callback(full_backup)
                    h.client.get_messages = AsyncMock(return_value=[msg_obj])
                    await h.mod.restore(call)
                    self.assertEqual(len(answered), 1)
                    self.assertIn("restore_failed", answered[0][0])

                # DB rolled back, cached metadata restored, disk files rolled back, no restart
                self.assertEqual(dict(h.db), initial_db)
                self.assertEqual(h.db._last_saved_data, prev_last_saved)
                self.assertEqual(h.db._saved_cells, prev_saved_cells)
                self.assertEqual(h.db._saved_owners, prev_saved_owners)
                self.assertEqual(h.db._dirty_keys, prev_dirty_keys)
                self.assertEqual(h.db._full_sync_needed, prev_full_sync)
                self.assertEqual(read_sqlite_kv(h.db._db_file), initial_db)
                self.assertEqual(existing_py.read_bytes(), b"# before\n")
                self.assertFalse((h.loaded_mods_dir / "Added_123.py").exists())
                h.mod.invoke.assert_not_awaited()
                h.db.close()

    async def test_redis_restore_success_and_failure_never_leak_saving_task(self):
        # 1. Failure path: remote_force_save fails -> rolls back and spawns no _saving_task
        fail_redis = FakeRedis(execute_errors=[RuntimeError("redis down")])
        h_fail = _make_backup_harness(self.tmpdir / "redis-fail", redis_client=fail_redis)
        initial_db = {"heroku.main": {"v": "before"}}
        h_fail.db.update(copy.deepcopy(initial_db))
        h_fail.db._redis_dirty = False

        existing_py = h_fail.loaded_mods_dir / "Existing_123.py"
        existing_py.write_bytes(b"# orig\n")

        mods_zip = _make_zip_bytes(
            [
                ("db_mods.json", b'{"New": "https://new.example/n.py"}'),
                ("Existing_123.py", b"# modified\n"),
                ("Created_123.py", b"# created\n"),
            ]
        )
        full_backup = _make_zip_bytes(
            [
                ("db.json", orjson.dumps({"heroku.main": {"v": "after"}})),
                ("mods.zip", mods_zip),
            ]
        )

        await h_fail.mod.restoreall(_make_reply_message(full_backup))

        self.assertIsNone(h_fail.db._saving_task)
        self.assertFalse(h_fail.db._save_scheduled)
        self.assertFalse(h_fail.db._redis_dirty)
        self.assertTrue(any("restore_failed" in text for _, text, _ in h_fail.answers))
        self.assertEqual(dict(h_fail.db), initial_db)
        self.assertEqual(existing_py.read_bytes(), b"# orig\n")
        self.assertFalse((h_fail.loaded_mods_dir / "Created_123.py").exists())
        h_fail.mod.invoke.assert_not_awaited()

        # 2. Success path: persists directly to Redis with no leaked _saving_task
        ok_redis = FakeRedis()
        h_ok = _make_backup_harness(self.tmpdir / "redis-ok", redis_client=ok_redis)
        await h_ok.mod.restoreall(_make_reply_message(full_backup))

        self.assertIsNone(h_ok.db._saving_task)
        self.assertFalse(h_ok.db._save_scheduled)
        self.assertFalse(h_ok.db._redis_dirty)
        self.assertIn("123", ok_redis.store)
        self.assertEqual(
            orjson.loads(ok_redis.store["123"]),
            {
                "heroku.main": {"v": "after"},
                "LoaderMod": {"loaded_modules": {"New": "https://new.example/n.py"}},
            },
        )
        h_ok.mod.invoke.assert_awaited_once_with("restart", "-f", peer=1001)

    async def test_explicit_restoredb_writes_even_when_last_saved_data_matches(self):
        h = _make_backup_harness(self.tmpdir)
        snapshot = {"heroku.main": {"same": True}}
        h.db.update(copy.deepcopy(snapshot))
        self.assertTrue(h.db.save())

        # Externally delete DB file (and sidecars) while _last_saved_data is still cached
        for suffix in ("", "-wal", "-shm", "-journal"):
            Path(f"{h.db._db_file}{suffix}").unlink(missing_ok=True)
        self.assertFalse(h.db._db_file.exists())

        await h.mod.restoredb(_make_reply_message(orjson.dumps(snapshot)))

        self.assertTrue(h.db._db_file.exists())
        self.assertEqual(read_sqlite_kv(h.db._db_file), snapshot)
        h.mod.invoke.assert_awaited_once_with("restart", "-f", peer=1001)
        h.db.close()

    async def test_persist_db_checks_force_signature_without_swallowing_internal_typeerror(self):
        h = _make_backup_harness(self.tmpdir)

        # Legacy 0-arg save() works without passing force
        legacy_calls = []
        h.db.save = lambda: legacy_calls.append("called") or True
        self.assertTrue(await h.mod._persist_db())
        self.assertEqual(legacy_calls, ["called"])

        # Genuine TypeError raised INSIDE save(force=True) must NOT be swallowed
        def broken_save(*, force=False):
            raise TypeError("internal bug inside save")

        h.db.save = broken_save
        with self.assertRaisesRegex(TypeError, "internal bug inside save"):
            await h.mod._persist_db()
        h.db.close()

    # --- Batch 1 integration: unblock_writes() & fail-fast on blocked restoremods ---

    async def test_corrupt_db_writes_blocked_recovers_on_valid_restoredb_and_restoreall(self):
        for flow in ("restoredb", "restoreall"):
            with self.subTest(flow=flow):
                subdir = self.tmpdir / f"unblock-{flow}"
                subdir.mkdir()
                h = _make_backup_harness(subdir)

                # Simulate corrupt startup DB -> Batch 1 sets _writes_blocked = True
                h.db._db_file.write_bytes(b"{corrupt json")
                h.db.read()
                self.assertTrue(h.db._writes_blocked)
                self.assertFalse(h.db.save())

                restored_db = {
                    "heroku.main": {"recovered": True},
                    "heroku.inline": {"bot_token": "should-be-stripped", "keep": 1},
                }
                if flow == "restoredb":
                    await h.mod.restoredb(_make_reply_message(orjson.dumps(restored_db)))
                    expected_db = {
                        "heroku.main": {"recovered": True},
                        "heroku.inline": {"keep": 1},
                    }
                else:
                    mods_zip = _make_zip_bytes(
                        [
                            ("db_mods.json", b'{"RecMod": "https://example.com/r.py"}'),
                            ("RecMod_123.py", b"print('ok')\n"),
                        ]
                    )
                    backup = _make_zip_bytes(
                        [
                            ("db.json", orjson.dumps(restored_db)),
                            ("mods.zip", mods_zip),
                        ]
                    )
                    await h.mod.restoreall(_make_reply_message(backup))
                    expected_db = {
                        "heroku.main": {"recovered": True},
                        "heroku.inline": {"keep": 1},
                        "LoaderMod": {"loaded_modules": {"RecMod": "https://example.com/r.py"}},
                    }
                    self.assertEqual(
                        (h.loaded_mods_dir / "RecMod_123.py").read_bytes(),
                        b"print('ok')\n",
                    )

                self.assertFalse(h.db._writes_blocked)
                self.assertEqual(dict(h.db), expected_db)
                self.assertEqual(read_sqlite_kv(h.db._db_file), expected_db)
                h.mod.invoke.assert_awaited_once_with("restart", "-f", peer=1001)
                h.db.close()

    async def test_restoremods_fails_fast_when_writes_blocked_without_touching_disk(self):
        h = _make_backup_harness(self.tmpdir)
        h.db._db_file.write_bytes(b"{corrupt")
        h.db.read()
        self.assertTrue(h.db._writes_blocked)

        write_spy = Mock(wraps=h.main._atomic_write_text)
        h.main._atomic_write_text = write_spy

        mods_zip = _make_zip_bytes(
            [
                ("db_mods.json", b'{"Mod": "https://example.com/m.py"}'),
                ("Mod_123.py", b"x = 1\n"),
            ]
        )
        await h.mod.restoremods(_make_reply_message(mods_zip))

        write_spy.assert_not_called()
        self.assertTrue(h.db._writes_blocked)
        self.assertEqual(list(h.loaded_mods_dir.iterdir()), [])
        self.assertTrue(any("restore_failed" in text for _, text, _ in h.answers))
        h.mod.invoke.assert_not_awaited()

    async def test_writes_blocked_restored_to_true_when_save_fails_after_unblock(self):
        h = _make_backup_harness(self.tmpdir)
        h.db._db_file.write_bytes(b"{corrupt")
        h.db.read()
        self.assertTrue(h.db._writes_blocked)

        unblock_spy = Mock(wraps=h.db.unblock_writes)
        h.db.unblock_writes = unblock_spy
        h.db.save = Mock(return_value=False)

        await h.mod.restoredb(
            _make_reply_message(orjson.dumps({"heroku.main": {"a": 1}}))
        )

        unblock_spy.assert_called_once()
        self.assertTrue(h.db._writes_blocked)
        self.assertEqual(dict(h.db), {})
        self.assertTrue(any("restore_failed" in text for _, text, _ in h.answers))
        h.mod.invoke.assert_not_awaited()

    async def test_restoredb_rejects_invalid_schema_and_preserves_hikka_conversion(self):
        h = _make_backup_harness(self.tmpdir)
        h.db.update({"heroku.main": {"safe": True}})
        self.assertTrue(h.db.save())

        for bad_payload in (b"[1, 2, 3]", b'{"heroku.main": "not-a-dict"}'):
            with self.subTest(payload=bad_payload):
                h.answers.clear()
                await h.mod.restoredb(_make_reply_message(bad_payload))
                self.assertTrue(
                    any("restore_failed" in text for _, text, _ in h.answers)
                )
                self.assertEqual(dict(h.db), {"heroku.main": {"safe": True}})
                h.mod.invoke.assert_not_awaited()

        # Hikka backup triggers warning/convert flow instead of mutating DB
        h.answers.clear()
        await h.mod.restoredb(_make_reply_message(b'{"hikka.main": {"k": "v"}}'))
        self.assertTrue(any(text == "db_warning" for _, text, _ in h.answers))
        self.assertEqual(dict(h.db), {"heroku.main": {"safe": True}})
        h.mod.invoke.assert_not_awaited()

    # --- P2 #3: Callback alert plain text & <= 200 chars ---

    async def test_restore_callback_alert_is_plain_text_and_within_200_chars(self):
        templates = {
            "en": (
                '<tg-emoji emoji-id=5121063440311386962>❌</tg-emoji> '
                "<b>Failed to restore the backup: the file is corrupted or has an "
                "unsuitable format.</b> <code>{prefix}restoreall</code> needs a "
                ".backup file, <code>{prefix}restoremods</code> needs a .zip or "
                ".json, <code>{prefix}restoredb</code> needs a .json."
            ),
            "ru": (
                '<tg-emoji emoji-id=5121063440311386962>❌</tg-emoji> '
                "<b>Не удалось восстановить бэкап: файл повреждён или имеет "
                "неподходящий формат.</b> Для <code>{prefix}restoreall</code> "
                "нужен файл .backup, для <code>{prefix}restoremods</code> нужен "
                ".zip или .json, для <code>{prefix}restoredb</code> нужен .json."
            ),
            "oversized": "<b>" + ("x" * 300) + "</b> {prefix}",
        }

        for lang, tpl in templates.items():
            with self.subTest(lang=lang):
                subdir = self.tmpdir / f"alert-{lang}"
                subdir.mkdir()
                h = _make_backup_harness(subdir)
                h.mod.strings["restore_failed"] = tpl
                h.mod.get_prefix = lambda: ".&"

                call, msg_obj, answered = _make_restore_callback(b"not a zip")
                h.client.get_messages = AsyncMock(return_value=[msg_obj])
                await h.mod.restore(call)

                self.assertEqual(len(answered), 1)
                alert_text, kwargs = answered[0]
                self.assertTrue(kwargs.get("show_alert"))
                self.assertNotIn("<", alert_text)
                self.assertNotIn(">", alert_text)
                self.assertLessEqual(len(alert_text), 200)
                if lang in ("en", "ru"):
                    self.assertIn(".&restoreall", alert_text)

    # --- #25 & P2 #4: Duplicate entries, path collisions & traversal hardening ---

    async def test_duplicate_entries_traversal_and_unsafe_zip_paths_are_rejected(self):
        valid_db = orjson.dumps({"heroku.main": {"a": 1}})
        valid_mods = _make_zip_bytes(
            [
                ("db_mods.json", b'{"Mod": "https://example.com/m.py"}'),
                ("Mod_123.py", b"x = 1\n"),
            ]
        )

        cases = {
            "duplicate_db_json": (
                "restoreall",
                _make_zip_bytes(
                    [
                        ("db.json", valid_db),
                        ("db.json", orjson.dumps({"heroku.main": {"a": 2}})),
                        ("mods.zip", valid_mods),
                    ]
                ),
            ),
            "nested_duplicate_db_json": (
                "restoreall",
                _make_zip_bytes(
                    [
                        ("db.json", valid_db),
                        ("sub/db.json", orjson.dumps({"heroku.main": {"a": 2}})),
                        ("mods.zip", valid_mods),
                    ]
                ),
            ),
            "nested_only_db_json": (
                "restoreall",
                _make_zip_bytes(
                    [
                        ("sub/db.json", valid_db),
                        ("mods.zip", valid_mods),
                    ]
                ),
            ),
            "backslash_dir_db_json": (
                "restoreall",
                _make_zip_bytes(
                    [
                        ("db.json\\", b""),
                        ("mods.zip", valid_mods),
                    ]
                ),
            ),
            "duplicate_mods_zip": (
                "restoreall",
                _make_zip_bytes(
                    [
                        ("db.json", valid_db),
                        ("mods.zip", valid_mods),
                        ("mods.zip", valid_mods),
                    ]
                ),
            ),
            "nested_duplicate_mods_zip": (
                "restoreall",
                _make_zip_bytes(
                    [
                        ("db.json", valid_db),
                        ("mods.zip", valid_mods),
                        ("sub/mods.zip", valid_mods),
                    ]
                ),
            ),
            "duplicate_db_mods_json_in_restoreall": (
                "restoreall",
                _make_zip_bytes(
                    [
                        ("db.json", valid_db),
                        (
                            "mods.zip",
                            _make_zip_bytes(
                                [
                                    ("db_mods.json", b'{"A": "https://a.example/a.py"}'),
                                    ("db_mods.json", b'{"B": "https://b.example/b.py"}'),
                                    ("Mod_123.py", b"x = 1\n"),
                                ]
                            ),
                        ),
                    ]
                ),
            ),
            "duplicate_db_mods_json_in_restoremods": (
                "restoremods",
                _make_zip_bytes(
                    [
                        ("db_mods.json", b'{"A": "https://a.example/a.py"}'),
                        ("db_mods.json", b'{"B": "https://b.example/b.py"}'),
                    ]
                ),
            ),
            "nested_db_mods_json": (
                "restoremods",
                _make_zip_bytes(
                    [
                        ("db_mods.json", b"{}"),
                        ("sub/db_mods.json", b"{}"),
                    ]
                ),
            ),
            "colliding_py_basenames": (
                "restoremods",
                _make_zip_bytes(
                    [
                        ("db_mods.json", b"{}"),
                        ("a/Mod_1.py", b"x = 1\n"),
                        ("b/Mod_1.py", b"x = 2\n"),
                    ]
                ),
            ),
            "hidden_dotfile_py": (
                "restoremods",
                _make_zip_bytes(
                    [
                        ("db_mods.json", b"{}"),
                        ("sub/.hidden.py", b"x = 1\n"),
                    ]
                ),
            ),
            "parent_traversal_py": (
                "restoremods",
                _make_zip_bytes(
                    [
                        ("db_mods.json", b"{}"),
                        ("../evil.py", b"x = 1\n"),
                    ]
                ),
            ),
            "absolute_path_py": (
                "restoremods",
                _make_zip_bytes(
                    [
                        ("db_mods.json", b"{}"),
                        ("/etc/evil.py", b"x = 1\n"),
                    ]
                ),
            ),
            "windows_drive_path_py": (
                "restoremods",
                _make_zip_bytes(
                    [
                        ("db_mods.json", b"{}"),
                        ("C:\\evil.py", b"x = 1\n"),
                    ]
                ),
            ),
            "dot_slash_absolute_py": (
                "restoremods",
                _make_zip_bytes(
                    [
                        ("db_mods.json", b"{}"),
                        (".//etc/evil.py", b"x = 1\n"),
                    ]
                ),
            ),
        }

        for name, (cmd, payload) in cases.items():
            with self.subTest(case=name):
                subdir = self.tmpdir / f"dup-{name}"
                subdir.mkdir()
                h = _make_backup_harness(subdir)
                initial_db = {
                    "heroku.main": {"keep": True},
                    "LoaderMod": {"loaded_modules": {"Stay": "https://stay.example/s.py"}},
                }
                h.db.update(copy.deepcopy(initial_db))
                self.assertTrue(h.db.save())

                if cmd == "restoreall":
                    await h.mod.restoreall(_make_reply_message(payload))
                else:
                    await h.mod.restoremods(_make_reply_message(payload))

                self.assertTrue(
                    any("restore_failed" in text for _, text, _ in h.answers)
                )
                self.assertEqual(dict(h.db), initial_db)
                self.assertEqual(list(h.loaded_mods_dir.iterdir()), [])
                h.mod.invoke.assert_not_awaited()

    async def test_backslash_directory_entry_is_skipped_and_not_written_as_py_file(self):
        h = _make_backup_harness(self.tmpdir)
        mods_zip = _make_zip_bytes(
            [
                ("db_mods.json", b'{"Ok": "https://example.com/ok.py"}'),
                ("Foo_123.py\\", b""),
                ("././Real_123.py", b"print('real')\n"),
            ]
        )
        await h.mod.restoremods(_make_reply_message(mods_zip))

        self.assertFalse((h.loaded_mods_dir / "Foo_123.py").exists())
        self.assertEqual(
            (h.loaded_mods_dir / "Real_123.py").read_bytes(),
            b"print('real')\n",
        )
        h.mod.invoke.assert_awaited_once_with("restart", "-f", peer=1001)

    def test_normalize_zip_path_rejects_null_bytes_and_unsafe_paths(self):
        h = _make_backup_harness(self.tmpdir)
        for bad in ("evil\x00.py", "/etc/evil.py", ".//etc/evil.py", "../evil.py", "C:evil.py", "."):
            with self.subTest(path=bad):
                with self.assertRaises(ValueError):
                    h.mod._normalize_zip_path(bad)


class BackupLoopOverhaulTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.tmpdir = Path(tempfile.mkdtemp(prefix="ratko-loop-test-"))

    def tearDown(self):
        shutil.rmtree(self.tmpdir, ignore_errors=True)

    # --- #4: Disabled pauses cleanly without StopLoop and re-enabling wakes immediately ---

    async def test_disabled_pauses_without_stoploop_and_reenabling_wakes_immediately(self):
        h = _make_backup_harness(self.tmpdir)
        h.mod.set("period", "disabled")

        # Run handler inside the real InfiniteLoop from heroku/loader.py
        loop_ns = {
            "asyncio": asyncio,
            "contextlib": contextlib,
            "copy": copy,
            "FunctionType": object,
            "logger": Mock(),
            "StopLoop": h.StopLoop,
            "stop_placeholder": AsyncMock(return_value=True),
        }
        infinite_loop_cls = load_definition("heroku/loader.py", "InfiniteLoop", loop_ns)
        real_loop = infinite_loop_cls(
            h.backup_cls.handler, interval=0.01, autostart=True, wait_before=False, stop_clause=None
        )
        real_loop.module_instance = h.mod
        h.mod.handler = real_loop

        real_loop.start()
        try:
            await asyncio.sleep(0.05)
            # Loop must still be alive (NOT terminated by StopLoop)
            self.assertTrue(real_loop.status)
            self.assertIsNotNone(real_loop._task)
            self.assertFalse(real_loop._task.done())
            h.mod.inline.bot.send_document.assert_not_awaited()

            # Re-enable via set_backup_period; wakes immediately and schedules new period
            msg = SimpleNamespace(raw_args="1")
            await h.mod.set_backup_period(msg)
            self.assertEqual(h.mod.get("period"), 3600)
            self.assertTrue(real_loop.status)

            # Give the loop a moment to wake and observe the updated period
            await asyncio.sleep(0.05)
            self.assertTrue(real_loop.status)
            self.assertFalse(real_loop._task.done())
            # Should not fire an immediate backup because last_backup was just set
            h.mod.inline.bot.send_document.assert_not_awaited()
        finally:
            await real_loop.stop()

    async def test_reenabling_restarts_stopped_handler(self):
        h = _make_backup_harness(self.tmpdir)
        fake_loop = SimpleNamespace(status=False, start=Mock())
        h.mod.handler = fake_loop

        await h.mod.set_backup_period(SimpleNamespace(raw_args="2"))

        self.assertEqual(h.mod.get("period"), 7200)
        self.assertTrue(h.mod._schedule_changed.is_set())
        fake_loop.start.assert_called_once()

        # Inline period callback also wakes & restarts stopped loop
        fake_loop.start.reset_mock()
        h.mod._schedule_changed.clear()
        call = SimpleNamespace(
            answer=AsyncMock(return_value="ok"),
            delete=AsyncMock(),
        )
        await h.mod._set_backup_period(call, 4)
        self.assertEqual(h.mod.get("period"), 14400)
        self.assertTrue(h.mod._schedule_changed.is_set())
        fake_loop.start.assert_called_once()

    # --- #16: Changing or disabling period mid-sleep aborts old schedule ---

    async def test_disabling_or_changing_period_mid_sleep_does_not_send_backup(self):
        for action in ("disable", "change"):
            with self.subTest(action=action):
                subdir = self.tmpdir / f"midsleep-{action}"
                subdir.mkdir()
                h = _make_backup_harness(subdir)
                # Period active with 60s remaining
                h.mod.set("period", 60)
                h.mod.set("last_backup", time.time())

                task = asyncio.create_task(h.mod.handler())
                await asyncio.sleep(0.03)
                self.assertFalse(task.done())

                if action == "disable":
                    await h.mod.set_backup_period(SimpleNamespace(raw_args="0"))
                else:
                    await h.mod.set_backup_period(SimpleNamespace(raw_args="24"))

                await asyncio.wait_for(task, timeout=1.0)
                h.mod.inline.bot.send_document.assert_not_awaited()

    async def test_invalid_period_values_pause_without_sending_backup(self):
        invalid_periods = (None, 0, -1, "never", True, float("inf"), float("nan"))
        for bad_period in invalid_periods:
            with self.subTest(period=bad_period):
                subdir = self.tmpdir / f"bad-period-{type(bad_period).__name__}-{bad_period}"
                subdir.mkdir(exist_ok=True)
                h = _make_backup_harness(subdir)
                h.mod.get = lambda key, default=None, p=bad_period: (
                    p if key == "period" else h.db.get("HerokuBackupMod", key, default)
                )

                task = asyncio.create_task(h.mod.handler())
                await asyncio.sleep(0.02)
                self.assertFalse(task.done())

                h.mod._schedule_changed.set()
                await asyncio.wait_for(task, timeout=1.0)
                h.mod.inline.bot.send_document.assert_not_awaited()

    # --- #11: Missing Backups topic / InlineDownError / send_document failure back off ---

    async def test_missing_backups_topic_skips_packing_and_backs_off(self):
        h = _make_backup_harness(self.tmpdir)
        h.mod.set("period", 3600)
        h.mod.set("last_backup", time.time() - 7200)  # due immediately
        h.utils.get_topic_id = AsyncMock(return_value=None)

        build_spy = Mock(wraps=h.mod._build_mods_zip)
        h.mod._build_mods_zip = build_spy

        observed_timeouts = []

        async def spy_wait_for(awaitable, timeout):
            observed_timeouts.append(timeout)
            awaitable.close()
            raise asyncio.TimeoutError

        orig_dumps = h.ns["orjson"].dumps
        dumps_spy = Mock(wraps=orig_dumps)
        h.ns["orjson"] = SimpleNamespace(
            dumps=dumps_spy,
            loads=orjson.loads,
            JSONDecodeError=orjson.JSONDecodeError,
            OPT_INDENT_2=orjson.OPT_INDENT_2,
            OPT_NON_STR_KEYS=orjson.OPT_NON_STR_KEYS,
        )

        with patch.object(asyncio, "wait_for", side_effect=spy_wait_for):
            await h.mod.handler()

        # Must NOT have serialized DB or zipped loaded_modules
        dumps_spy.assert_not_called()
        build_spy.assert_not_called()
        h.mod.inline.bot.send_document.assert_not_awaited()
        # Must have waited with the 300s backoff instead of spinning every 1s
        self.assertEqual(observed_timeouts, [300])
        self.assertLess(h.mod.get("last_backup"), time.time() - 3600)

    async def test_inline_down_error_and_send_document_failure_back_off(self):
        class _FakeInlineDownError(AttributeError):
            pass

        class _DownInline:
            init_complete = False

            @property
            def bot(self):
                raise _FakeInlineDownError("Inline bot is down")

        # 1. InlineDownError on self.inline.bot skips packing and backs off
        h1 = _make_backup_harness(self.tmpdir / "inline-down")
        h1.mod.inline = _DownInline()
        h1.mod.set("period", 3600)
        old_ts = time.time() - 7200
        h1.mod.set("last_backup", old_ts)

        build_spy = Mock(wraps=h1.mod._build_mods_zip)
        h1.mod._build_mods_zip = build_spy

        observed_timeouts = []

        async def spy_wait_for(awaitable, timeout):
            observed_timeouts.append(timeout)
            awaitable.close()
            raise asyncio.TimeoutError

        with patch.object(asyncio, "wait_for", side_effect=spy_wait_for):
            await h1.mod.handler()

        build_spy.assert_not_called()
        self.assertEqual(observed_timeouts, [300])
        self.assertEqual(h1.mod.get("last_backup"), old_ts)

        # 2. send_document raising backs off and does NOT advance last_backup
        h2 = _make_backup_harness(self.tmpdir / "send-fail")
        h2.mod.set("period", 3600)
        h2.mod.set("last_backup", old_ts)
        h2.mod.inline.bot.send_document = AsyncMock(side_effect=RuntimeError("network error"))

        observed_timeouts.clear()
        with patch.object(asyncio, "wait_for", side_effect=spy_wait_for):
            await h2.mod.handler()

        self.assertEqual(observed_timeouts, [300])
        self.assertEqual(h2.mod.get("last_backup"), old_ts)


class ModuleFileIsolationTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.tmpdir = Path(tempfile.mkdtemp(prefix="ratko-isolation-test-"))

    def tearDown(self):
        shutil.rmtree(self.tmpdir, ignore_errors=True)

    # --- #17: Modules.register_all isolates _{tg_id}.py ---

    async def test_register_all_loads_only_exact_account_suffix(self):
        core_dir = self.tmpdir / "core_mods"
        loaded_dir = self.tmpdir / "loaded_modules"
        core_dir.mkdir()
        loaded_dir.mkdir()

        foo = loaded_dir / "Foo_123.py"
        bar = loaded_dir / "Bar_9123.py"
        other = loaded_dir / "Other_456.py"
        hidden_underscore = loaded_dir / "_123.py"
        for p in (foo, bar, other, hidden_underscore):
            p.write_text("# dummy\n", encoding="utf-8")

        ns = {
            "os": os,
            "Path": Path,
            "typing": __import__("typing"),
            "MODULES_NAME": "core_mods",
            "LOADED_MODULES_DIR": str(loaded_dir),
            "utils": SimpleNamespace(get_base_dir=lambda: str(self.tmpdir)),
            "Module": object,
        }
        load_definition("heroku/loader.py", "_iter_module_files", ns)
        register_all = load_definition("heroku/loader.py", "Modules.register_all", ns)

        captured = []

        async def fake_register_modules(modules, origin="<core>"):
            captured.append((origin, list(modules)))
            return list(modules)

        fake_modules = SimpleNamespace(
            client=SimpleNamespace(tg_id=123),
            _db=SimpleNamespace(get=lambda *a, **kw: False),
            secure_boot=False,
            _register_modules=fake_register_modules,
        )

        await register_all(fake_modules)

        external_calls = [mods for origin, mods in captured if origin == "<file>"]
        self.assertEqual(len(external_calls), 1)
        self.assertEqual([p.name for p in external_calls[0]], ["Foo_123.py"])

    # --- #17: All 3 backup paths isolate _{tg_id}.py and skip leading underscores ---

    async def test_backup_handler_backupmods_and_backupall_isolate_account_modules(self):
        h = _make_backup_harness(self.tmpdir, tg_id=123)
        h.db.update({"LoaderMod": {"loaded_modules": {"Remote": "https://example.com/r.py"}}})

        (h.loaded_mods_dir / "Foo_123.py").write_bytes(b"# account 123\n")
        (h.loaded_mods_dir / "_123.py").write_bytes(b"# leading underscore ignored\n")
        (h.loaded_mods_dir / "Bar_9123.py").write_bytes(b"# account 9123\n")
        (h.loaded_mods_dir / "Other_456.py").write_bytes(b"# account 456\n")
        cache_dir = h.loaded_mods_dir / "bytecode-cache"
        cache_dir.mkdir()
        (cache_dir / "Cached_123.py").write_bytes(b"# nested should be ignored\n")

        # 1. backupmods
        sent_archives = []

        async def capture_send_document(chat_id, archive, **kwargs):
            sent_archives.append(archive.getvalue())
            return SimpleNamespace(id=101)

        h.mod.inline.bot.send_document = AsyncMock(side_effect=capture_send_document)

        await h.mod.backupmods(SimpleNamespace(peer_id=1001))
        self.assertEqual(len(sent_archives), 1)
        with zipfile.ZipFile(io.BytesIO(sent_archives[0])) as zf:
            self.assertEqual(sorted(zf.namelist()), ["Foo_123.py", "db_mods.json"])

        # 2. backupall
        sent_archives.clear()
        await h.mod.backupall(SimpleNamespace(peer_id=1001))
        self.assertEqual(len(sent_archives), 1)
        with zipfile.ZipFile(io.BytesIO(sent_archives[0])) as outer:
            with zipfile.ZipFile(io.BytesIO(outer.read("mods.zip"))) as inner:
                self.assertEqual(sorted(inner.namelist()), ["Foo_123.py", "db_mods.json"])

        # 3. auto-backup handler
        sent_archives.clear()
        h.mod.set("period", 3600)
        h.mod.set("last_backup", time.time() - 7200)
        await h.mod.handler()
        self.assertEqual(len(sent_archives), 1)
        with zipfile.ZipFile(io.BytesIO(sent_archives[0])) as outer:
            with zipfile.ZipFile(io.BytesIO(outer.read("mods.zip"))) as inner:
                self.assertEqual(sorted(inner.namelist()), ["Foo_123.py", "db_mods.json"])

    def test_build_mods_zip_deduplicates_count_for_dlmod_saved_on_disk(self):
        h = _make_backup_harness(self.tmpdir, tg_id=123)
        h.db.update(
            {
                "LoaderMod": {
                    "loaded_modules": {
                        "WhoisMod": "https://example.com/whois.py",
                        "DbOnlyMod": "https://example.com/dbonly.py",
                    }
                }
            }
        )
        (h.loaded_mods_dir / "WhoisMod_123.py").write_bytes(b"# whois local copy\n")
        (h.loaded_mods_dir / "LocalOnlyMod_123.py").write_bytes(b"# local only\n")

        mods_bytes, count = h.mod._build_mods_zip()

        self.assertEqual(count, 3)
        with zipfile.ZipFile(io.BytesIO(mods_bytes)) as zf:
            self.assertEqual(
                sorted(zf.namelist()),
                ["LocalOnlyMod_123.py", "WhoisMod_123.py", "db_mods.json"],
            )
            self.assertEqual(
                orjson.loads(zf.read("db_mods.json")),
                {
                    "WhoisMod": "https://example.com/whois.py",
                    "DbOnlyMod": "https://example.com/dbonly.py",
                },
            )


if __name__ == "__main__":
    unittest.main()
