"""Regression tests for Step 1 core performance & bug fixes:
1. Broadcast channel edit admin-log caching in SecurityManager / CommandDispatcher.
2. Early return on blocklisted / non-whitelisted chats in CommandDispatcher.handle_incoming.
3. Zero-allocation iterative exact-type walk in is_serializable() with stdlib parity.
4. Throttled idle DB saves in LoaderMod._config_autosaver.
"""

import asyncio
import collections
from dataclasses import dataclass
from datetime import date, datetime, time as dt_time, timezone
import enum
import tempfile
from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, MagicMock, patch
import uuid

import orjson

# inline.core participates in a pre-existing import cycle that is only
# resolved when heroku.main is imported first (as the entry point does)
import heroku.main  # noqa: F401
from heroku import loader, security
from heroku.database import Database
from heroku.dispatcher import CommandDispatcher
from heroku.modules.loader import LoaderMod
from heroku.security import (
    SecurityManager,
    _CHANNEL_EDIT_CACHE_MAX,
    _CHANNEL_EDIT_CACHE_TTL,
    _CHANNEL_EDIT_NEGATIVE_CACHE_TTL,
)
from heroku.utils.messages import is_serializable


class _FakeDB(dict):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.save_calls = 0

    def get(self, owner, key, default=None):
        return super().get(owner, {}).get(key, default)

    def get_nocopy(self, owner, key, default=None):
        return self.get(owner, key, default)

    def set(self, owner, key, value):
        self.setdefault(owner, {})[key] = value
        self.save()

    def pointer(self, owner, key, default=None):
        section = self.setdefault(owner, {})
        if key not in section:
            section[key] = default
        return section[key]

    def save(self, *, _incremental=False):
        self.save_calls += 1
        self.last_incremental = _incremental
        return True


def _make_channel_edit_event(
    *,
    message_id=101,
    chat_id=-100999,
    edit_date=None,
    out=True,
    text=".ping",
):
    if edit_date is None:
        edit_date = datetime(2026, 1, 1, 12, 0, 0, tzinfo=timezone.utc)

    class FakeMessage:
        def __init__(self):
            self.id = message_id
            self.chat_id = chat_id
            self.sender_id = None
            self.peer_id = chat_id
            self.message = text
            self.raw_text = text
            self.out = out
            self.is_channel = True
            self.is_group = False
            self.edit_date = edit_date
            self.entities = []
            self._text = None

        async def get_chat(self):
            return SimpleNamespace(creator=False, admin_rights=None)

    class FakeEvent:
        def __init__(self, msg):
            self.message = msg
            self.sender_id = None
            self.out = out
            self.mentioned = False
            self.is_private = False
            self.sticker = None
            self.dice = None
            self.audio = None
            self.via_bot_id = None
            self.reactions = False

    return FakeEvent(FakeMessage())


class BroadcastChannelEditCacheTest(unittest.IsolatedAsyncioTestCase):
    def _make_security_and_dispatcher(self, admin_log_entries, owner_id=42):
        db = _FakeDB({"heroku.main": {"command_prefix": "."}})
        rpc_calls = []
        yielded_count = 0

        async def iter_admin_log(chat_id, limit=10, edit=True):
            nonlocal yielded_count
            rpc_calls.append((chat_id, limit, edit))
            for entry in admin_log_entries():
                yielded_count += 1
                yield entry

        client = SimpleNamespace(
            tg_id=owner_id,
            iter_admin_log=iter_admin_log,
            loader=SimpleNamespace(find_alias=lambda cmd, include_legacy=True: None),
        )
        sec = SecurityManager(client, db)

        dispatcher = object.__new__(CommandDispatcher)
        dispatcher._db = db
        dispatcher._client = client
        dispatcher.security = sec
        dispatcher._cached_usernames = set()
        dispatcher._message_states = collections.OrderedDict()
        dispatcher._ratelimit_storage_user = collections.defaultdict(int)
        dispatcher._ratelimit_storage_chat = collections.defaultdict(int)
        dispatcher._ratelimit_max_user = 30
        dispatcher._ratelimit_max_chat = 30
        dispatcher._patch_message_emoji_methods = lambda msg: msg

        class ModA:
            __module__ = "dummy.moda"

            async def pingcmd(self, message):
                return "a"

        class ModB:
            __module__ = "dummy.modb"

            async def pingcmd(self, message):
                return "b"

        handler_a = ModA().pingcmd
        handler_b = ModB().pingcmd
        dispatcher._modules = SimpleNamespace(
            dispatch_candidates=lambda cmd: (cmd, [handler_a, handler_b]),
            lookup=lambda name: SimpleNamespace(config={"keep_message_state": True}),
        )

        # Let handler_a get filtered out by tags AFTER security.check runs, so
        # both candidate handlers run security.check AND handler_b runs real
        # _handle_ratelimit (which calls security.check(message, OWNER)).
        async def handle_tags(event, handler):
            return handler == handler_a

        dispatcher._handle_tags = handle_tags

        return dispatcher, sec, handler_b, rpc_calls, lambda: yielded_count

    async def test_single_admin_log_rpc_across_command_handlers_and_ratelimit(self):
        entries = [
            SimpleNamespace(
                user_id=42,
                action=SimpleNamespace(prev_message=SimpleNamespace(id=101)),
            ),
            # Trailing entry should never be visited because we break on match
            SimpleNamespace(
                user_id=999,
                action=SimpleNamespace(prev_message=SimpleNamespace(id=102)),
            ),
        ]
        dispatcher, _, handler_b, rpc_calls, get_yielded = (
            self._make_security_and_dispatcher(lambda: entries, owner_id=42)
        )
        event = _make_channel_edit_event(message_id=101, chat_id=-100999)

        result = await dispatcher._handle_command(event)

        self.assertIsInstance(result, tuple)
        returned_msg, prefix, txt, func = result
        self.assertEqual(returned_msg.id, 101)
        self.assertEqual(prefix, ".")
        self.assertEqual(txt, "ping")
        self.assertEqual(func, handler_b)
        # 1 call across _handle_command + 2 candidate security.check + _handle_ratelimit
        self.assertEqual(len(rpc_calls), 1)
        self.assertEqual(rpc_calls[0], (100999, 10, True))
        # Stopped iterating immediately upon matching entry #1
        self.assertEqual(get_yielded(), 1)

    async def test_negative_results_cached_until_edit_date_or_ttl_changes(self):
        current_entries = [
            SimpleNamespace(
                user_id=999,
                action=SimpleNamespace(prev_message=SimpleNamespace(id=101)),
            ),
        ]
        dispatcher, sec, _, rpc_calls, _ = self._make_security_and_dispatcher(
            lambda: current_entries, owner_id=42
        )

        t0 = datetime(2026, 1, 1, 12, 0, 0, tzinfo=timezone.utc)
        t1 = datetime(2026, 1, 1, 12, 0, 5, tzinfo=timezone.utc)

        now = [1000.0]
        with patch("heroku.security.time.monotonic", side_effect=lambda: now[0]):
            # Non-owner edit: cached across repeated command + security checks
            ev1 = _make_channel_edit_event(message_id=101, edit_date=t0)
            self.assertFalse(await dispatcher._handle_command(ev1))
            self.assertFalse(await sec.check(ev1.message, security.OWNER))
            self.assertEqual(len(rpc_calls), 1)

            # No-match edit: returns False even when message.out=True and caches None
            ev_nomatch = _make_channel_edit_event(message_id=202, edit_date=t0, out=True)
            self.assertFalse(await dispatcher._handle_command(ev_nomatch))
            self.assertFalse(await sec.check(ev_nomatch.message, security.OWNER))
            self.assertEqual(len(rpc_calls), 2)

            # Changing edit_date invalidates the key and triggers a new RPC
            current_entries[:] = [
                SimpleNamespace(
                    user_id=42,
                    action=SimpleNamespace(prev_message=SimpleNamespace(id=101)),
                )
            ]
            ev1_edited_again = _make_channel_edit_event(message_id=101, edit_date=t1)
            result = await dispatcher._handle_command(ev1_edited_again)
            self.assertIsInstance(result, tuple)
            self.assertEqual(len(rpc_calls), 3)

            # Same edit_date within TTL stays cached
            now[0] += _CHANNEL_EDIT_CACHE_TTL - 1.0
            self.assertTrue(await sec.check(ev1_edited_again.message, security.OWNER))
            self.assertEqual(len(rpc_calls), 3)

            # Advancing past TTL forces a fresh RPC
            now[0] += 2.0
            self.assertTrue(await sec.check(ev1_edited_again.message, security.OWNER))
            self.assertEqual(len(rpc_calls), 4)

    async def test_cache_is_bounded_and_rpc_errors_are_not_cached(self):
        fail = [True]
        rpc_calls = 0

        async def iter_admin_log(chat_id, limit=10, edit=True):
            nonlocal rpc_calls
            rpc_calls += 1
            if fail[0]:
                raise RuntimeError("transient rpc error")
            yield SimpleNamespace(
                user_id=42,
                action=SimpleNamespace(prev_message=SimpleNamespace(id=chat_id)),
            )

        client = SimpleNamespace(tg_id=42, iter_admin_log=iter_admin_log)
        sec = SecurityManager(client, _FakeDB())

        # Transient error propagates and is not cached
        msg = _make_channel_edit_event(message_id=1, chat_id=1).message
        with self.assertRaises(RuntimeError):
            await sec.resolve_channel_editor(msg)
        self.assertEqual(rpc_calls, 1)

        # Next attempt succeeds and populates cache
        fail[0] = False
        self.assertEqual(await sec.resolve_channel_editor(msg), 42)
        self.assertEqual(rpc_calls, 2)

        # Filling past max size keeps cache bounded
        for idx in range(2, _CHANNEL_EDIT_CACHE_MAX + 25):
            m = _make_channel_edit_event(message_id=idx, chat_id=idx).message
            await sec.resolve_channel_editor(m)
        self.assertLessEqual(len(sec._channel_edit_cache), _CHANNEL_EDIT_CACHE_MAX)

    async def test_non_edit_admin_log_event_old_is_ignored(self):
        # Non-edit event (e.g. deleted message / photo) exposes `.old` without
        # `action.prev_message` and with `changed_message=False` — must not match.
        non_edit_entry = SimpleNamespace(
            user_id=42,
            action=SimpleNamespace(),
            changed_message=False,
            old=SimpleNamespace(id=101),
        )
        edit_via_old_entry = SimpleNamespace(
            user_id=77,
            action=SimpleNamespace(),
            changed_message=True,
            old=SimpleNamespace(id=102),
        )
        entries = [non_edit_entry, edit_via_old_entry]
        _, sec, _, rpc_calls, _ = self._make_security_and_dispatcher(
            lambda: entries, owner_id=42
        )

        msg_101 = _make_channel_edit_event(message_id=101).message
        self.assertIsNone(await sec.resolve_channel_editor(msg_101))
        self.assertEqual(len(rpc_calls), 1)

        msg_102 = _make_channel_edit_event(message_id=102).message
        self.assertEqual(await sec.resolve_channel_editor(msg_102), 77)
        self.assertEqual(len(rpc_calls), 2)

    async def test_negative_none_cache_uses_shorter_ttl(self):
        entries = []
        _, sec, _, rpc_calls, _ = self._make_security_and_dispatcher(
            lambda: entries, owner_id=42
        )
        now = [2000.0]
        msg = _make_channel_edit_event(message_id=303).message

        with patch("heroku.security.time.monotonic", side_effect=lambda: now[0]):
            self.assertIsNone(await sec.resolve_channel_editor(msg))
            self.assertEqual(len(rpc_calls), 1)

            # Still cached just under the 3s negative TTL
            now[0] += _CHANNEL_EDIT_NEGATIVE_CACHE_TTL - 0.5
            self.assertIsNone(await sec.resolve_channel_editor(msg))
            self.assertEqual(len(rpc_calls), 1)

            # Expired after 3s (well before the 30s positive TTL)
            now[0] += 1.0
            entries.append(
                SimpleNamespace(
                    user_id=42,
                    action=SimpleNamespace(prev_message=SimpleNamespace(id=303)),
                )
            )
            self.assertEqual(await sec.resolve_channel_editor(msg), 42)
            self.assertEqual(len(rpc_calls), 2)


class HandleIncomingBlocklistTest(unittest.IsolatedAsyncioTestCase):
    async def test_module_filters_still_apply_before_tags(self):
        for rules in (
            {"blacklist_chats": ["1234567890.dummy.watch"]},
            {"whitelist_modules": ["1234567890.other.watch"]},
        ):
            dispatcher, _ = self._make_dispatcher(rules)
            await dispatcher.handle_incoming(self._make_event(-1001234567890))
            dispatcher._handle_tags.assert_not_awaited()
            dispatcher.future_dispatcher.assert_not_called()

    def _make_dispatcher(self, db_data):
        dispatcher = object.__new__(CommandDispatcher)
        dispatcher._db = _FakeDB({"heroku.main": db_data})
        dispatcher._patch_message_emoji_methods = lambda msg: msg
        dispatcher._handle_tags = AsyncMock(return_value=False)
        dispatcher.watcher_exc = lambda *a, **kw: None
        dispatcher.future_dispatcher = AsyncMock()

        class DummyWatcherMod:
            __module__ = "dummy.watch"
            strings = {"name": "DummyWatch"}

            async def watcher(self, message):
                return None

        watcher = DummyWatcherMod().watcher
        dispatcher._modules = SimpleNamespace(watchers=[watcher])
        return dispatcher, watcher

    def _make_event(self, chat_id):
        msg = SimpleNamespace(
            chat_id=chat_id,
            is_private=False,
            out=False,
            text="hi",
            raw_text="hi",
        )
        return SimpleNamespace(message=msg)

    async def test_blacklisted_chat_returns_early_without_spawning_watchers(self):
        # utils.get_chat_id(-1001234567890) resolves to 1234567890 (channel id)
        dispatcher, _ = self._make_dispatcher({"blacklist_chats": [1234567890]})
        with patch("heroku.dispatcher.asyncio.ensure_future") as mock_ensure:
            await dispatcher.handle_incoming(self._make_event(-1001234567890))
        mock_ensure.assert_not_called()
        dispatcher._handle_tags.assert_not_awaited()

    async def test_non_whitelisted_chat_returns_early_without_spawning_watchers(self):
        dispatcher, _ = self._make_dispatcher({"whitelist_chats": [7778889990]})
        with patch("heroku.dispatcher.asyncio.ensure_future") as mock_ensure:
            await dispatcher.handle_incoming(self._make_event(-1001234567890))
        mock_ensure.assert_not_called()
        dispatcher._handle_tags.assert_not_awaited()

    async def test_allowed_chat_still_spawns_watchers(self):
        dispatcher, watcher = self._make_dispatcher(
            {"blacklist_chats": [9991112220], "whitelist_chats": [7778889990]}
        )
        spawned = []

        def fake_ensure_future(coro):
            spawned.append(coro)
            return asyncio.create_task(coro)

        with patch(
            "heroku.dispatcher.asyncio.ensure_future", side_effect=fake_ensure_future
        ):
            await dispatcher.handle_incoming(self._make_event(-1007778889990))
            await asyncio.sleep(0)

        self.assertEqual(len(spawned), 1)
        dispatcher.future_dispatcher.assert_awaited_once()
        self.assertIs(dispatcher.future_dispatcher.await_args.args[0], watcher)

    async def test_empty_blacklist_and_whitelist_still_spawns_watchers(self):
        dispatcher, watcher = self._make_dispatcher(
            {"blacklist_chats": [], "whitelist_chats": []}
        )
        spawned = []

        def fake_ensure_future(coro):
            spawned.append(coro)
            return asyncio.create_task(coro)

        with patch(
            "heroku.dispatcher.asyncio.ensure_future", side_effect=fake_ensure_future
        ):
            await dispatcher.handle_incoming(self._make_event(-1005554443330))
            await asyncio.sleep(0)

        self.assertEqual(len(spawned), 1)
        dispatcher.future_dispatcher.assert_awaited_once()
        self.assertIs(dispatcher.future_dispatcher.await_args.args[0], watcher)


class IsSerializableParityTest(unittest.TestCase):
    def test_nested_containers_dag_and_valid_subclasses(self):
        class MyIntEnum(enum.IntEnum):
            ONE = 1

        class MyStrEnum(str, enum.Enum):
            ALPHA = "alpha"

        class PointerLikeDict(dict):
            pass

        class PointerLikeList(list):
            pass

        shared_list = [1, "x", (2, None, True)]
        shared_dict = {"k": 1.5}
        dag = {"a": [shared_list, shared_list], "b": (shared_dict, shared_dict)}

        for value in (
            {"a": [1, "b", None, True, {"c": (2.5, False)}]},
            {1: {2: "ok"}, 0.5: "f", None: "n", True: "t"},
            [float("nan"), float("inf"), float("-inf")],
            {"big": 10**30},
            ["\ud800"],
            dag,
            {},
            [],
            (),
            {"ie": MyIntEnum.ONE, "se": MyStrEnum.ALPHA},
            {MyIntEnum.ONE: "ok", MyStrEnum.ALPHA: "ok"},
            PointerLikeDict(nested=PointerLikeList([1, 2])),
            {"sub": PointerLikeDict(a=1)},
        ):
            with self.subTest(value=value):
                self.assertTrue(is_serializable(value))

    def test_non_stdlib_serializable_values_and_cycles_return_false(self):
        @dataclass
        class SampleDC:
            x: int

        class PlainEnum(enum.Enum):
            A = "a"

        dt = datetime(2026, 1, 1, 12, 0, tzinfo=timezone.utc)
        d = date(2026, 1, 1)
        t = dt_time(12, 0)
        u = uuid.uuid4()
        dc = SampleDC(1)
        frag = orjson.Fragment(b'{"a":1}')

        cyclic_list = []
        cyclic_list.append(cyclic_list)

        cyclic_dict = {}
        cyclic_dict["self"] = cyclic_dict

        indirect_a = []
        indirect_b = ({"ref": indirect_a},)
        indirect_a.append(indirect_b)

        for value in (
            dt,
            d,
            t,
            u,
            dc,
            PlainEnum.A,
            frag,
            {"v": dt},
            {"v": d},
            {"v": t},
            {"v": u},
            {"v": dc},
            {"v": PlainEnum.A},
            {"v": frag},
            {dt: 1},
            {d: 1},
            {t: 1},
            {u: 1},
            {PlainEnum.A: 1},
            {1, 2},
            object(),
            b"raw",
            {(1, 2): "tuple_key"},
            cyclic_list,
            cyclic_dict,
            indirect_a,
        ):
            with self.subTest(value=value):
                self.assertFalse(is_serializable(value))

    def test_plain_nested_containers_skip_stdlib_json_dumps(self):
        shared = [1, 2, (3, "ok")]
        payload = {"k": [shared, shared, {"nested": (None, True, 4.5)}], 1: "int_key"}
        with patch(
            "heroku.utils.messages.json.dumps",
            side_effect=AssertionError("stdlib json.dumps should not be called"),
        ):
            self.assertTrue(is_serializable(payload))


class ConfigAutosaverThrottleTest(unittest.IsolatedAsyncioTestCase):
    def _make_loader_mod(self):
        mod = LoaderMod()
        mod._db = _FakeDB()
        mod.allmodules = SimpleNamespace(modules=[], libraries=[])
        return mod

    def _make_module(self, *, marked=False):
        cfg = loader.ModuleConfig(
            loader.ConfigValue("opt", "initial"),
        )
        if marked:
            cfg._config["opt"]._save_marker = True
        else:
            if hasattr(cfg._config["opt"], "_save_marker"):
                delattr(cfg._config["opt"], "_save_marker")

        backing = {}
        return SimpleNamespace(
            config=cfg,
            pointer=MagicMock(side_effect=lambda key, default=None: backing),
        )

    async def test_continuous_updates_still_flush_direct_sqlite_edits(self):
        mod = self._make_loader_mod()
        target = self._make_module()
        mod.allmodules.modules.append(target)
        with tempfile.TemporaryDirectory() as root, patch("heroku.database.register_exit_flusher"):
            db = mod._db = Database(None)
            db._db_file = str(Path(root) / "config.db")
            target.pointer = lambda key, default: db.pointer("mod", key, default)
            try:
                db["legacy"] = {"nested": [1]}
                self.assertTrue(db.save())
                db["legacy"]["nested"].append(2)
                with patch.object(db, "_serialize_db_cells", wraps=db._serialize_db_cells) as full:
                    for tick in range(1, 21):
                        option = target.config._config["opt"]
                        option.value = str(tick)
                        option._save_marker = True
                        await mod._config_autosaver.func(mod)
                        rows = db._ensure_conn().execute("SELECT owner, value FROM kv")
                        saved = {owner: orjson.loads(blob) for owner, blob in rows}
                        self.assertEqual(saved["mod"], {"opt": option.value})
                        self.assertEqual(saved["legacy"], [1] if tick < 20 else [1, 2])
                    full.assert_called_once()
            finally:
                db.close()

    async def test_marked_config_flushes_without_delaying_full_sync(self):
        loader_mod = self._make_loader_mod()
        target = self._make_module(marked=False)
        loader_mod.allmodules.modules.append(target)

        # Accumulate 10 idle ticks -> no saves yet
        autosaver = loader_mod._config_autosaver.func
        for _ in range(10):
            await autosaver(loader_mod)
        self.assertEqual(loader_mod._db.save_calls, 0)
        self.assertEqual(loader_mod._autosave_ticks, 10)

        # Mark config dirty -> saves immediately without moving the full sync.
        target.config._config["opt"].value = "updated"
        target.config._config["opt"]._save_marker = True
        await autosaver(loader_mod)

        self.assertEqual(loader_mod._db.save_calls, 1)
        self.assertTrue(loader_mod._db.last_incremental)
        self.assertFalse(hasattr(target.config._config["opt"], "_save_marker"))

        # Tick 20 still triggers the periodic fallback.
        for _ in range(8):
            await autosaver(loader_mod)
        self.assertEqual(loader_mod._db.save_calls, 1)

        await autosaver(loader_mod)
        self.assertEqual(loader_mod._db.save_calls, 2)
        self.assertFalse(loader_mod._db.last_incremental)
        self.assertEqual(loader_mod._autosave_ticks, 0)

    async def test_autosaver_skips_unready_module_and_saves_ready_module(self):
        loader_mod = self._make_loader_mod()
        unready = self._make_module(marked=True)
        unready._ratko_ready = False
        unready.config._config["opt"].value = "unconfigured-default"

        ready = self._make_module(marked=True)
        ready._ratko_ready = True
        ready.config._config["opt"].value = "saved-value"

        loader_mod.allmodules.modules.extend([unready, ready])
        await loader_mod._config_autosaver.func(loader_mod)

        # Unready module must not overwrite DB with defaults; its marker is preserved.
        unready.pointer.assert_not_called()
        self.assertTrue(hasattr(unready.config._config["opt"], "_save_marker"))

        # Ready module is saved normally.
        ready.pointer.assert_called_once_with("__config__", {})
        self.assertFalse(hasattr(ready.config._config["opt"], "_save_marker"))
        self.assertEqual(loader_mod._db.save_calls, 1)

        # discard=True still clears markers even on unready modules.
        self.assertFalse(loader.save_module_config(unready, discard=True))
        self.assertFalse(hasattr(unready.config._config["opt"], "_save_marker"))

    async def test_autosaver_supports_duck_typed_db_without_incremental_kwarg(self):
        class DuckDB:
            def __init__(self):
                self.save_calls = 0

            def save(self):
                self.save_calls += 1
                return True

        loader_mod = self._make_loader_mod()
        loader_mod._db = DuckDB()
        target = self._make_module(marked=True)
        loader_mod.allmodules.modules.append(target)

        autosaver = loader_mod._config_autosaver.func
        await autosaver(loader_mod)
        self.assertEqual(loader_mod._db.save_calls, 1)

        # A genuine internal TypeError inside save(_incremental=...) must NOT be swallowed.
        class BrokenDB:
            def save(self, *, _incremental=False):
                raise TypeError("internal save bug")

        loader_mod._db = BrokenDB()
        target.config._config["opt"]._save_marker = True
        with self.assertRaisesRegex(TypeError, "internal save bug"):
            await autosaver(loader_mod)


if __name__ == "__main__":
    unittest.main()
