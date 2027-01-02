"""Regression tests for Batch 1: dispatch snapshots, managed task lifecycle,
unload timeout reporting, gallery/list/unit cleanup, and safe shutdown helpers."""

import asyncio
import functools
from pathlib import Path
import shutil
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, Mock, patch

from herokutl.errors.rpcerrorlist import MediaPrevInvalidError
from ruamel.yaml import YAML

# inline.core participates in a pre-existing import cycle that is only
# resolved when heroku.main is imported first (as the entry point does)
import heroku.main  # noqa: F401
from heroku import loader as core_loader
from heroku import utils
from heroku.dispatcher import CommandDispatcher
from heroku.inline.core import InlineManager
from heroku.inline.gallery import ListGalleryHelper
from heroku.modules import loader as loader_module
from heroku.types import (
    ConfigValue,
    Module,
    ModuleConfig,
    _get_module_owner,
    _run_managed_module_coro,
    _spawn_managed_module_task,
)
from heroku.utils import placeholders as placeholders_mod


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
        return True

    def pointer(self, owner, key, default=None, item_type=None):
        section = self.setdefault(owner, {})
        if key not in section:
            section[key] = {} if default is None else default
        return section[key]

    def save(self, *args, **kwargs):
        self.save_calls += 1
        return True


def _make_registry(db=None, *, inline=None, bot_client=None):
    reg = object.__new__(core_loader.Modules)
    reg.commands = {}
    reg._command_handlers = {}
    reg.inline_handlers = {}
    reg.callback_handlers = {}
    reg._inline_handler_owners = {}
    reg._callback_handler_owners = {}
    reg._last_unload_timed_out = []
    reg.aliases = {}
    reg.modules = []
    reg.libraries = []
    reg.watchers = []
    reg._core_commands = []
    reg._alias_index = {}
    reg._tables_dirty = False
    reg.secure_boot = False
    reg._ready_event = None
    reg.allclients = []
    reg._db = db if db is not None else _FakeDB()
    reg.db = reg._db
    reg.translator = SimpleNamespace(
        getkey=lambda k: k,
        load_module_translations=AsyncMock(return_value={}),
    )
    reg.client = SimpleNamespace(
        tg_id=101,
        dispatcher=SimpleNamespace(
            raw_handlers=[],
            security=SimpleNamespace(
                _owner=[1],
                _default=0,
                all_users=[1],
                check=AsyncMock(return_value=True),
            ),
        ),
        list_event_handlers=lambda: [],
        remove_event_handler=lambda cb, ev=None: 0,
        delete_messages=AsyncMock(),
        heroku_me=SimpleNamespace(id=1, premium=False),
    )
    if inline is None:
        mgr = object.__new__(InlineManager)
        mgr._client = reg.client
        mgr._db = reg._db
        mgr._allmodules = reg
        mgr.translator = reg.translator
        mgr._units = {}
        mgr._custom_map = {}
        mgr.fsm = {}
        mgr._error_events = {}
        mgr._rev_lookup_cache = {}
        mgr._callback_index = None
        mgr._callback_index_built_at = 0.0
        mgr._markup_ttl = 3600
        mgr.init_complete = True
        mgr._me = 1
        mgr.bot_username = "ratko_test_bot"
        mgr._bot_client = bot_client
        mgr._bot = SimpleNamespace(delete_message=AsyncMock())
        mgr._bot_update_handlers = {}
        mgr._bot_handler_refs = {}
        reg.inline = mgr
    else:
        reg.inline = inline
    return reg


def _make_dispatcher(reg):
    disp = object.__new__(CommandDispatcher)
    disp._modules = reg
    disp._client = reg.client
    disp.client = reg.client
    disp._db = reg._db
    disp.raw_handlers = []
    disp.security = reg.client.dispatcher.security
    disp.check_security = disp.security.check
    disp._me = 1
    disp._cached_usernames = {"1"}
    reg.client.dispatcher = disp
    return disp


def _make_call(data=b"cb", *, user_id=1, via_inline=True, inline_msg_id="imid"):
    return SimpleNamespace(
        data=data,
        sender_id=user_id,
        via_inline=via_inline,
        id=99,
        chat_id=123,
        message_id=456,
        query=SimpleNamespace(msg_id=inline_msg_id),
        inline_message_id=inline_msg_id,
        answer=AsyncMock(),
    )


class DispatchSnapshotTests(unittest.IsolatedAsyncioTestCase):
    async def test_handle_raw_snapshots_and_skips_unloading_owner(self):
        reg = _make_registry()
        disp = _make_dispatcher(reg)
        seen = []

        class RawMod(Module):
            strings = {"name": "RawMod"}

            def __init__(self, tag, action=None):
                self.tag = tag
                self._action = action

            @core_loader.raw_handler(str)
            async def on_raw(self, event):
                seen.append(self.tag)
                if self._action:
                    self._action()

        m2 = RawMod("m2")
        m3 = RawMod("m3")
        m1 = RawMod(
            "m1",
            action=lambda: (
                disp.raw_handlers.remove(m1.on_raw),
                setattr(m3, "_unloading", True),
            ),
        )
        disp.raw_handlers = [m1.on_raw, m2.on_raw, m3.on_raw]

        await disp.handle_raw("evt")
        # m2 must NOT be skipped after m1 mutates raw_handlers; m3 must be skipped because _unloading=True
        self.assertEqual(seen, ["m1", "m2"])

    async def test_handle_incoming_snapshots_watchers_on_unload(self):
        reg = _make_registry()
        disp = _make_dispatcher(reg)
        dispatched = []

        async def fake_future(func, msg, exc_handler):
            dispatched.append(func.__self__.tag)

        disp.future_dispatcher = fake_future

        class WatchMod(Module):
            strings = {"name": "WatchMod"}

            def __init__(self, tag):
                self.tag = tag

            async def watcher(self, message):
                pass

        m1 = WatchMod("m1")
        m2 = WatchMod("m2")
        m3 = WatchMod("m3")
        w1, w2, w3 = m1.watcher, m2.watcher, m3.watcher
        reg.watchers = [w1, w2, w3]

        async def tags_with_mutation(event, func):
            if func is w1:
                reg.watchers.remove(w1)
                m3._unloading = True
            return False

        disp._handle_tags = tags_with_mutation
        disp._patch_message_emoji_methods = lambda msg: msg

        msg = SimpleNamespace(chat_id=10, text="hi", raw_text="hi", out=True)
        await disp.handle_incoming(msg)
        await asyncio.sleep(0)
        self.assertEqual(dispatched, ["m1", "m2"])

    async def test_bot_watcher_snapshots_modules_on_unload(self):
        reg = _make_registry()
        seen = []

        class BotWatchMod(Module):
            strings = {"name": "BotWatchMod"}

            def __init__(self, tag, action=None):
                self.tag = tag
                self._action = action

            async def bot_watcher(self, message):
                seen.append(self.tag)
                if self._action:
                    self._action()

        m2 = BotWatchMod("m2")
        m3 = BotWatchMod("m3")
        m1 = BotWatchMod(
            "m1",
            action=lambda: (
                reg.modules.remove(m1),
                setattr(m3, "_unloading", True),
            ),
        )
        reg.modules = [m1, m2, m3]

        msg = SimpleNamespace(is_private=True, chat_id=1, id=10, raw_text="hello", sender_id=1)
        await reg.inline._message_handler(msg)
        self.assertEqual(seen, ["m1", "m2"])

    async def test_callback_handlers_snapshot_prevents_runtime_error_and_skip(self):
        reg = _make_registry()
        seen = []

        class CbMod(Module):
            strings = {"name": "CbMod"}

            def __init__(self, tag, action=None):
                self.tag = tag
                self._action = action

            async def cb(self, call):
                seen.append(self.tag)
                if self._action:
                    self._action()

        m2 = CbMod("m2")
        m1 = CbMod("m1", action=lambda: reg.callback_handlers.pop("cb1", None))
        reg.callback_handlers = {"cb1": m1.cb, "cb2": m2.cb}
        reg.inline.check_inline_security = AsyncMock(return_value=True)

        await reg.inline._callback_query_handler(_make_call(b"nomatch"))
        self.assertEqual(seen, ["m1", "m2"])

    async def test_query_help_snapshots_inline_handlers_on_concurrent_mutation(self):
        reg = _make_registry()

        class HelpInlineMod(Module):
            strings = {"name": "HelpInlineMod"}

            async def h1(self, query):
                """First"""

            async def h2(self, query):
                """Second"""

        m1 = HelpInlineMod()
        m2 = HelpInlineMod()
        m3 = HelpInlineMod()
        m3._unloading = True
        reg.inline_handlers = {"first": m1.h1, "second": m2.h2, "dead": m3.h1}

        async def sec_check(*, func, user):
            if func is m1.h1:
                reg.inline_handlers.pop("first", None)
                reg.inline_handlers["added_late"] = m2.h2
            return True

        reg.inline.check_inline_security = sec_check
        answered = []

        async def fake_article(**kwargs):
            return kwargs

        inline_query = SimpleNamespace(
            from_user=SimpleNamespace(id=1),
            builder=SimpleNamespace(article=fake_article),
            answer=AsyncMock(side_effect=lambda results, **kw: answered.extend(results)),
        )

        await reg.inline._query_help(inline_query)
        inline_query.answer.assert_awaited_once()
        # Summary + first + second (dead skipped, no RuntimeError)
        self.assertEqual(len(answered), 3)


class ManagedTasksAndResurrectionTests(unittest.IsolatedAsyncioTestCase):
    async def test_inline_handler_tracked_cancelled_toctou_and_no_resurrection(self):
        reg = _make_registry()
        started = asyncio.Event()
        cancelled = asyncio.Event()

        class InlMod(Module):
            strings = {"name": "InlMod"}
            __origin__ = "<file>"

            async def slow_inl(self, query):
                started.set()
                try:
                    await asyncio.Event().wait()
                finally:
                    cancelled.set()

            async def button_cb(self, call):
                pass

            async def resurrect_inl(self, query):
                # Self-unload mid-handler and return markup referencing own callback
                await reg.unload_module("InlMod")
                return {
                    "title": "T",
                    "message": "M",
                    "reply_markup": [[{"text": "dead", "callback": self.button_cb}]],
                }

        # 1. In-flight cancellation via _managed_tasks
        mod = InlMod()
        mod.name = "InlMod"
        reg.modules = [mod]
        reg.inline_handlers = {"slow": mod.slow_inl}
        reg.inline.check_inline_security = AsyncMock(return_value=True)

        raw_query = SimpleNamespace(
            id="q1",
            text="slow arg",
            sender_id=1,
            builder=SimpleNamespace(article=AsyncMock(return_value="art")),
            answer=AsyncMock(),
        )
        task = asyncio.create_task(reg.inline._inline_handler(raw_query))
        await asyncio.wait_for(started.wait(), timeout=2)
        self.assertTrue(getattr(mod, "_managed_tasks", set()))
        await reg._shutdown_module(mod, "unload")
        await task
        self.assertTrue(cancelled.is_set())
        self.assertEqual(mod._managed_tasks, set())

        # 2. Self-unload inside inline_handler: must NOT self-cancel, and must NOT resurrect buttons
        mod2 = InlMod()
        mod2.name = "InlMod"
        reg.modules = [mod2]
        reg.inline_handlers = {"res": mod2.resurrect_inl}
        raw_query2 = SimpleNamespace(
            id="q2",
            text="res arg",
            sender_id=1,
            builder=SimpleNamespace(article=AsyncMock(return_value="art")),
            answer=AsyncMock(),
        )
        with patch.object(core_loader, "LOADED_MODULES_DIR", tempfile.gettempdir()):
            await reg.inline._inline_handler(raw_query2)
        self.assertNotIn(mod2, reg.modules)
        self.assertEqual(reg.inline._custom_map, {})
        raw_query2.answer.assert_not_awaited()

        # 3. TOCTOU: handler removed during await check_inline_security -> no KeyError, not invoked
        mod3 = InlMod()
        invoked = Mock()
        mod3.toctou = AsyncMock(side_effect=invoked)
        mod3.toctou.__self__ = mod3
        reg.inline_handlers = {"race": mod3.toctou}

        async def drop_during_sec(*, func, user):
            reg.inline_handlers.pop("race", None)
            return True

        reg.inline.check_inline_security = drop_during_sec
        raw_query3 = SimpleNamespace(
            id="q3",
            text="race",
            sender_id=1,
            builder=SimpleNamespace(article=AsyncMock()),
            answer=AsyncMock(),
        )
        await reg.inline._inline_handler(raw_query3)
        invoked.assert_not_called()

    async def test_callback_handler_unit_button_custom_map_chosen_bot_raw_and_need_update(self):
        # Test managed-task tracking + cancellation across remaining tracked paths
        class FakeBotClient:
            def __init__(self):
                self.handlers = []

            def add_event_handler(self, cb, ev):
                self.handlers.append((cb, ev))

            def remove_event_handler(self, cb, ev=None):
                before = len(self.handlers)
                self.handlers = [
                    pair for pair in self.handlers if pair[0] is not cb
                ]
                return before - len(self.handlers)

            def list_event_handlers(self):
                return list(self.handlers)

        bot_client = FakeBotClient()
        reg = _make_registry(bot_client=bot_client)
        disp = _make_dispatcher(reg)
        reg.inline.check_inline_security = AsyncMock(return_value=True)

        async def verify_path(path_name, trigger_coro_factory):
            started = asyncio.Event()
            cancelled = asyncio.Event()

            class TrackMod(Module):
                strings = {"name": f"Track_{path_name}"}
                __origin__ = "<file>"

                async def handler(self, *args, **kwargs):
                    started.set()
                    try:
                        await asyncio.Event().wait()
                    finally:
                        cancelled.set()

            mod = TrackMod()
            mod.name = mod.strings["name"]
            reg.modules = [mod]
            t = asyncio.create_task(trigger_coro_factory(mod))
            await started.wait()
            self.assertTrue(mod._managed_tasks, f"{path_name}: task not tracked")
            await reg._shutdown_module(mod, "unload")
            await t
            self.assertTrue(cancelled.is_set(), f"{path_name}: task not cancelled")
            self.assertEqual(mod._managed_tasks, set(), f"{path_name}: task leaked")

        # 2. @loader.callback_handler
        async def run_cb(mod):
            reg.callback_handlers = {"cb": mod.handler}
            await reg.inline._callback_query_handler(_make_call(b"none"))

        await verify_path("callback_handler", run_cb)

        # 3. Inline unit button
        async def run_unit_btn(mod):
            reg.inline._units = {
                "u1": {
                    "type": "form",
                    "force_me": True,
                    "buttons": [[{"text": "B", "_callback_data": "btn1", "callback": mod.handler}]],
                }
            }
            reg.inline._invalidate_button_index()
            await reg.inline._callback_query_handler(_make_call(b"btn1"))

        await verify_path("unit_button", run_unit_btn)

        # 4. Direct _custom_map
        async def run_custom_map(mod):
            reg.inline._units = {}
            reg.inline._invalidate_button_index()
            reg.inline._custom_map = {
                "cm1": {"handler": mod.handler, "disable_security": True}
            }
            await reg.inline._callback_query_handler(_make_call(b"cm1"))

        await verify_path("custom_map", run_custom_map)

        # 5. Chosen inline result input handler
        from herokutl.tl.types import UpdateBotInlineSend

        async def run_chosen(mod):
            reg.inline._units = {
                "u_in": {
                    "type": "form",
                    "buttons": [[{"text": "In", "input": "Prompt", "_switch_query": "swq", "handler": mod.handler}]],
                }
            }
            upd = UpdateBotInlineSend(user_id=1, query="swq hello", id="1")
            await reg.inline._chosen_inline_handler(upd)

        await verify_path("chosen_inline", run_chosen)

        # 6. Bot PM bot_watcher
        async def run_bot_watcher(mod):
            mod.bot_watcher = mod.handler
            msg = SimpleNamespace(is_private=True, chat_id=1, id=5, raw_text="hi", sender_id=1)
            await reg.inline._message_handler(msg)

        await verify_path("bot_watcher", run_bot_watcher)

        # 7. @loader.need_update on _bot_client
        async def run_need_update(mod):
            reg.inline.register_bot_update_handler("hid_1", "message", mod.handler)
            wrapped, _ = bot_client.handlers[-1]
            await wrapped(SimpleNamespace())
            reg.inline.unregister_bot_update_handler("hid_1")

        await verify_path("need_update", run_need_update)

        # 8. @loader.raw_handler
        async def run_raw(mod):
            mod.handler.__func__.updates = (str,)
            mod.handler.__func__.id = "raw1"
            disp.raw_handlers = [mod.handler]
            await disp.handle_raw("raw_evt")

        await verify_path("raw_handler", run_raw)

    async def test_self_unload_from_unit_button_does_not_self_cancel(self):
        reg = _make_registry()
        finished_after_unload = False

        class SelfUnloadBtnMod(Module):
            strings = {"name": "SelfUnloadBtnMod"}
            __origin__ = "<file>"

            async def unload_me(self, call):
                nonlocal finished_after_unload
                await reg.unload_module("SelfUnloadBtnMod")
                finished_after_unload = True

        mod = SelfUnloadBtnMod()
        mod.name = "SelfUnloadBtnMod"
        reg.modules = [mod]
        reg.inline._units = {
            "u_self": {
                "type": "form",
                "disable_security": True,
                "buttons": [[{"text": "Bye", "_callback_data": "bye", "callback": mod.unload_me}]],
            }
        }
        reg.inline._invalidate_button_index()

        with patch.object(core_loader, "LOADED_MODULES_DIR", tempfile.gettempdir()):
            await reg.inline._callback_query_handler(_make_call(b"bye"))

        self.assertTrue(finished_after_unload)
        self.assertNotIn(mod, reg.modules)
        self.assertEqual(mod._managed_tasks, set())

    async def test_custom_map_toctou_and_exception_logging(self):
        reg = _make_registry()
        invoked = Mock()

        class MapMod(Module):
            strings = {"name": "MapMod"}

            async def ok(self, call):
                invoked()

            async def boom(self, call):
                raise RuntimeError("boom custom map")

        mod = MapMod()
        reg.inline._custom_map = {
            "race_key": {"handler": mod.ok, "message": True, "force_me": False}
        }

        async def pop_during_sec(*, func, user):
            reg.inline._custom_map.pop("race_key", None)
            return True

        reg.inline.check_inline_security = pop_during_sec
        call = _make_call(b"race_key")
        await reg.inline._callback_query_handler(call)
        invoked.assert_not_called()

        # Exception inside custom_map handler is caught and answered cleanly
        reg.inline._custom_map = {
            "boom_key": {"handler": mod.boom, "disable_security": True}
        }
        call2 = _make_call(b"boom_key")
        with patch("heroku.inline.events.logger.exception") as log_exc:
            await reg.inline._callback_query_handler(call2)
        log_exc.assert_called_once()
        call2.answer.assert_awaited_once()

    async def test_unit_button_toctou_checks_unit_liveness_and_unloading(self):
        reg = _make_registry()
        invoked = Mock()

        class BtnMod(Module):
            strings = {"name": "BtnMod"}

            async def cb(self, call):
                invoked()

        mod = BtnMod()
        reg.inline._units = {
            "u_race": {
                "type": "form",
                "message": True,
                "force_me": False,
                "buttons": [[{"text": "B", "_callback_data": "b1", "callback": mod.cb}]],
            }
        }
        reg.inline._invalidate_button_index()

        async def unload_during_sec(*, func, user):
            reg.inline._units.pop("u_race", None)
            return True

        reg.inline.check_inline_security = unload_during_sec
        await reg.inline._callback_query_handler(_make_call(b"b1"))
        invoked.assert_not_called()

    async def test_generate_markup_and_edit_unit_refuse_unloading_callbacks(self):
        reg = _make_registry()
        reg.inline._bot_client = SimpleNamespace(edit_message=AsyncMock())

        class DeadMod(Module):
            strings = {"name": "DeadMod"}

            async def cb(self, call):
                pass

        mod = DeadMod()
        mod._unloading = True

        # generate_markup refuses to register unloading callback and returns None (not [])
        markup = reg.inline.generate_markup([[{"text": "Dead", "callback": mod.cb}]])
        self.assertIsNone(markup)
        self.assertEqual(reg.inline._custom_map, {})

        # _edit_unit refuses before edit
        reg.inline._units["u1"] = {"type": "form", "buttons": [], "inline_message_id": "im1"}
        ok = await reg.inline._edit_unit(
            "hi",
            reply_markup=[[{"text": "Dead", "callback": mod.cb}]],
            unit_id="u1",
            inline_message_id="im1",
        )
        self.assertTrue(ok)
        self.assertEqual(reg.inline._units["u1"]["buttons"], [])
        self.assertEqual(reg.inline._custom_map, {})

        # _strip_unloading_buttons preserves tuple rows while stripping unloading callbacks
        ok_tuple = await reg.inline._edit_unit(
            "hi_tuple",
            reply_markup=[({"text": "Keep", "data": "k"}, {"text": "Dead", "callback": mod.cb})],
            unit_id="u1",
            inline_message_id="im1",
        )
        self.assertTrue(ok_tuple)
        self.assertEqual(reg.inline._units["u1"]["buttons"], [[{"text": "Keep", "data": "k"}]])
        self.assertEqual(reg.inline._custom_map, {})

        # _edit_unit refuses commit resurrection when module unloads DURING await edit_message
        mod2 = DeadMod()

        async def unload_mid_edit(*args, **kwargs):
            mod2._unloading = True

        reg.inline._bot_client.edit_message = AsyncMock(side_effect=unload_mid_edit)
        ok2 = await reg.inline._edit_unit(
            "hi2",
            reply_markup=[[{"text": "Race", "callback": mod2.cb}]],
            unit_id="u1",
            inline_message_id="im1",
        )
        self.assertTrue(ok2)
        self.assertEqual(reg.inline._units["u1"]["buttons"], [])
        self.assertEqual(reg.inline._custom_map, {})

    async def test_config_value_async_on_change_tracked_and_guarded(self):
        reg = _make_registry()
        started = asyncio.Event()
        cancelled = asyncio.Event()
        called = 0

        class CfgMod(Module):
            strings = {"name": "CfgMod"}
            __origin__ = "<file>"

            async def on_cfg(self):
                nonlocal called
                called += 1
                started.set()
                try:
                    await asyncio.Event().wait()
                finally:
                    cancelled.set()

        mod = CfgMod()
        cv = ConfigValue("opt", default="init", on_change=mod.on_cfg)
        cv.value = "next"
        await started.wait()
        self.assertTrue(mod._managed_tasks)
        await reg._shutdown_module(mod, "unload")
        self.assertTrue(cancelled.is_set())
        self.assertEqual(mod._managed_tasks, set())

        # Once _unloading=True, changing value must NOT spawn another task
        called_before = called
        cv.value = "after_unload"
        await asyncio.sleep(0)
        self.assertEqual(called, called_before)
        self.assertEqual(mod._managed_tasks, set())

        # Also works for non-Module objects with _managed_tasks and functools.partial
        started2 = asyncio.Event()
        cancelled2 = asyncio.Event()

        class DuckMod:
            def __init__(self):
                self._managed_tasks = set()

            async def cb(self, tag):
                started2.set()
                try:
                    await asyncio.Event().wait()
                finally:
                    cancelled2.set()

        duck = DuckMod()
        cv2 = ConfigValue("opt2", default="a", value="a", on_change=functools.partial(duck.cb, "x"))
        cv2.value = "b"
        await asyncio.wait_for(started2.wait(), timeout=2)
        self.assertEqual(len(duck._managed_tasks), 1)
        next(iter(duck._managed_tasks)).cancel()
        await asyncio.sleep(0.02)
        self.assertTrue(cancelled2.is_set())
        self.assertEqual(duck._managed_tasks, set())

    async def test_self_unload_cancels_sibling_managed_task_without_self_cancelling(self):
        reg = _make_registry()
        disp = _make_dispatcher(reg)
        sibling_started = asyncio.Event()
        sibling_cancelled = asyncio.Event()
        caller_completed = False

        class SelfMod(Module):
            strings = {"name": "SelfMod"}
            __origin__ = "<file>"

            async def bg(self):
                sibling_started.set()
                try:
                    await asyncio.Event().wait()
                finally:
                    sibling_cancelled.set()

            @core_loader.raw_handler(str)
            async def on_raw(self, event):
                nonlocal caller_completed
                await reg.unload_module("SelfMod")
                caller_completed = True

        mod = SelfMod()
        mod.name = "SelfMod"
        reg.modules = [mod]
        mod.create_task(mod.bg())
        await asyncio.wait_for(sibling_started.wait(), timeout=2)
        disp.raw_handlers = [mod.on_raw]

        with patch.object(core_loader, "LOADED_MODULES_DIR", tempfile.gettempdir()):
            await disp.handle_raw("go")

        self.assertTrue(caller_completed)
        self.assertTrue(sibling_cancelled.is_set())
        self.assertEqual(mod._managed_tasks, set())


class UnloadTimeoutAndLoggingTests(unittest.IsolatedAsyncioTestCase):
    async def test_ulm_reports_timeout_warning_and_logs_delayed_exception(self):
        reg = _make_registry()
        release_hang = asyncio.Event()

        class HangUnloadMod(Module):
            strings = {"name": "HangUnloadMod"}
            __origin__ = "<file>"

            async def on_unload(self):
                try:
                    await release_hang.wait()
                except asyncio.CancelledError:
                    await release_hang.wait()
                    raise RuntimeError("delayed crash after timeout")

        mod = HangUnloadMod()
        mod.name = "HangUnloadMod"
        reg.modules = [mod]

        real_wait = asyncio.wait

        async def fast_wait(tasks, timeout=None, **kwargs):
            return await real_wait(tasks, timeout=0.02, **kwargs)

        loader_mod = object.__new__(loader_module.LoaderMod)
        loader_mod._db = reg._db
        loader_mod.allmodules = reg
        loader_mod.lookup = reg.lookup
        loader_mod.get = lambda k, d=None: reg._db.get("LoaderMod", k, d)
        loader_mod.set = lambda k, v: reg._db.set("LoaderMod", k, v)
        loader_mod.strings = {
            "unloaded": "{} <b>Module {} unloaded.</b>",
            "unloaded_timeout": "{} <b>Module {} unloaded, but timed out.</b>",
            "not_unloaded": "❌ Not unloaded",
            "unload_core": "🚫 Core {}",
            "cannot_unload_lib": "🚫 Lib",
        }

        with (
            patch.object(core_loader, "LOADED_MODULES_DIR", tempfile.gettempdir()),
            patch("heroku.loader.asyncio.wait", side_effect=fast_wait),
            patch("heroku.loader.logger.error") as err_log,
        ):
            msg = await loader_mod.unload_module("HangUnloadMod")
            self.assertIn("timed out", msg)
            self.assertIn("⚠️", msg)
            self.assertEqual(reg._last_unload_timed_out, ["HangUnloadMod"])

            # Release hanging task so it raises late -> _consume_shutdown_result MUST log it
            release_hang.set()
            await asyncio.sleep(0.05)

        self.assertTrue(
            any("Delayed shutdown task" in str(c.args[0]) for c in err_log.call_args_list),
            f"Expected delayed shutdown exception log, got: {err_log.call_args_list}",
        )

    async def test_ulm_reports_timeout_for_hanging_managed_task_and_clean_otherwise(self):
        reg = _make_registry()
        release = asyncio.Event()
        started = asyncio.Event()

        class HangTaskMod(Module):
            strings = {"name": "HangTaskMod"}
            __origin__ = "<file>"

            async def stubborn(self):
                started.set()
                try:
                    await release.wait()
                except asyncio.CancelledError:
                    await release.wait()

        class CleanMod(Module):
            strings = {"name": "CleanMod"}
            __origin__ = "<file>"

        hang_mod = HangTaskMod()
        hang_mod.name = "HangTaskMod"
        clean_mod = CleanMod()
        clean_mod.name = "CleanMod"
        reg.modules = [hang_mod, clean_mod]
        hang_mod.create_task(hang_mod.stubborn())
        await asyncio.wait_for(started.wait(), timeout=2)

        real_wait = asyncio.wait

        async def fast_wait(tasks, timeout=None, **kwargs):
            return await real_wait(tasks, timeout=0.02, **kwargs)

        loader_mod = object.__new__(loader_module.LoaderMod)
        loader_mod._db = reg._db
        loader_mod.allmodules = reg
        loader_mod.lookup = reg.lookup
        loader_mod.get = lambda k, d=None: reg._db.get("LoaderMod", k, d)
        loader_mod.set = lambda k, v: reg._db.set("LoaderMod", k, v)
        loader_mod.strings = {
            "unloaded": "{} <b>Module {} unloaded.</b>",
            "unloaded_timeout": "{} <b>Module {} unloaded, but timed out.</b>",
            "not_unloaded": "❌ Not unloaded",
            "unload_core": "🚫 Core {}",
            "cannot_unload_lib": "🚫 Lib",
        }

        with (
            patch.object(core_loader, "LOADED_MODULES_DIR", tempfile.gettempdir()),
            patch("heroku.loader.asyncio.wait", side_effect=fast_wait),
        ):
            timeout_msg = await loader_mod.unload_module("HangTaskMod")
            clean_msg = await loader_mod.unload_module("CleanMod")
            release.set()
            await asyncio.sleep(0.02)

        self.assertIn("timed out", timeout_msg)
        self.assertIn("Module Clean unloaded.", clean_msg)
        self.assertNotIn("timed out", clean_msg)
        self.assertEqual(reg._last_unload_timed_out, [])

    def test_en_and_ru_langpacks_define_unloaded_timeout(self):
        yaml = YAML(typ="safe")
        for lang in ("en.yml", "ru.yml"):
            data = yaml.load((Path("heroku/langpacks") / lang).read_text(encoding="utf-8"))
            tpl = data["loader"]["unloaded_timeout"]
            formatted = tpl.format("⚠️", "Sample")
            self.assertIn("Sample", formatted)


class GalleryListUnitAndInlineCleanupTests(unittest.IsolatedAsyncioTestCase):
    async def test_unregister_inline_stuff_cleans_gallery_list_slideshow_and_partials(self):
        reg = _make_registry()

        class MediaMod(Module):
            strings = {"name": "MediaMod"}

            async def next_pic(self):
                return "https://example.com/1.jpg"

            def cap(self):
                return "caption"

            async def custom_btn(self, call):
                pass

            async def on_u(self):
                pass

            async def MyMixedInl(self, query):
                pass

            async def MyMixedCb(self, call):
                pass

        class OtherMod(Module):
            strings = {"name": "OtherMod"}

            async def keep_btn(self, call):
                pass

        mod = MediaMod()
        other = OtherMod()

        async def plain_inl(query):
            pass

        mod.heroku_inline_handlers_override = {
            "MyMixed": functools.partial(mod.MyMixedInl),
            "PlainInl": plain_inl,
        }
        mod.heroku_callback_handlers_override = {
            "MyMixedCb": functools.partial(mod.MyMixedCb),
        }

        # Register mixed-case, partial, and plain handlers
        with (
            patch.object(MediaMod, "heroku_inline_handlers", new=property(lambda s: s.heroku_inline_handlers_override)),
            patch.object(MediaMod, "heroku_callback_handlers", new=property(lambda s: s.heroku_callback_handlers_override)),
        ):
            reg.register_inline_stuff(mod)
            self.assertIn("mymixed", reg.inline_handlers)
            self.assertIn("plaininl", reg.inline_handlers)
            self.assertIn("mymixedcb", reg.callback_handlers)

            # Set up slideshow task + gallery (next_handler), gallery (caption), and list (custom_buttons)
            slideshow_cancelled = asyncio.Event()

            async def fake_slideshow():
                try:
                    await asyncio.Event().wait()
                finally:
                    slideshow_cancelled.set()

            slideshow_task = asyncio.create_task(fake_slideshow())
            await asyncio.sleep(0)

            reg.inline._units = {
                "gal_next": {
                    "type": "gallery",
                    "next_handler": functools.partial(mod.next_pic),
                    "caption": "static",
                    "slideshow": True,
                    "_slideshow_task": slideshow_task,
                    "custom_buttons": [[{"text": "X", "callback": mod.custom_btn, "_callback_data": "gx"}]],
                },
                "gal_cap": {
                    "type": "gallery",
                    "next_handler": ListGalleryHelper(["https://example.com/a.jpg"]),
                    "caption": functools.partial(mod.cap),
                },
                "lst_shared": {
                    "type": "list",
                    "strings": ["p1", "p2"],
                    "custom_buttons": [
                        [
                            {"text": "Dead", "callback": functools.partial(mod.custom_btn), "_callback_data": "ldead"},
                            {"text": "Keep", "callback": other.keep_btn, "_callback_data": "lkeep"},
                        ]
                    ],
                    "on_unload": functools.partial(mod.on_u),
                },
            }
            reg.inline._custom_map = {
                "gal_nav": {"unit_id": "gal_next", "handler": functools.partial(reg.inline._gallery_page, unit_id="gal_next")},
                "gx": {"unit_id": "gal_next", "handler": mod.custom_btn},
                "gal_cap_nav": {"unit_id": "gal_cap", "handler": functools.partial(reg.inline._gallery_page, unit_id="gal_cap")},
                "ldead": {"unit_id": "lst_shared", "handler": functools.partial(mod.custom_btn)},
                "lkeep": {"unit_id": "lst_shared", "handler": other.keep_btn},
            }
            reg.inline._callback_index = {"cached": []}

            reg.unregister_inline_stuff(mod, "unload")
            await asyncio.sleep(0)

        self.assertTrue(slideshow_cancelled.is_set())
        self.assertNotIn("gal_next", reg.inline._units)
        self.assertNotIn("gal_cap", reg.inline._units)
        self.assertIn("lst_shared", reg.inline._units)
        self.assertNotIn("on_unload", reg.inline._units["lst_shared"])
        self.assertEqual(
            reg.inline._units["lst_shared"]["custom_buttons"],
            [[{"text": "Keep", "callback": other.keep_btn, "_callback_data": "lkeep"}]],
        )
        self.assertEqual(list(reg.inline._custom_map.keys()), ["lkeep"])
        self.assertIsNone(reg.inline._callback_index)
        self.assertEqual(reg.inline_handlers, {})
        self.assertEqual(reg.callback_handlers, {})

    def test_unregister_inline_stuff_matches_by_instance_not_class_name(self):
        reg = _make_registry()

        class DupMod(Module):
            strings = {"name": "DupMod"}

            async def h_inline_handler(self, query):
                pass

            async def c_callback_handler(self, call):
                pass

        old_inst = DupMod()
        new_inst = DupMod()
        reg.register_inline_stuff(old_inst)
        reg.register_inline_stuff(new_inst)

        reg.unregister_inline_stuff(old_inst, "update")
        self.assertEqual(reg.inline_handlers["h"], new_inst.h_inline_handler)
        self.assertIs(reg.inline_handlers["h"].__self__, new_inst)
        self.assertEqual(reg.callback_handlers["c"], new_inst.c_callback_handler)
        self.assertIs(reg.callback_handlers["c"].__self__, new_inst)

    async def test_close_unit_handler_and_list_close_call_unload_unit(self):
        reg = _make_registry()
        form_unloaded = AsyncMock()
        list_unloaded = AsyncMock()

        reg.inline._units = {
            "f1": {"type": "form", "chat": 123, "message_id": 456, "on_unload": form_unloaded},
            "l1": {"type": "list", "chat": 123, "message_id": 789, "strings": ["a"], "on_unload": list_unloaded},
        }
        reg.inline._custom_map = {
            "fc1": {"unit_id": "f1", "handler": Mock()},
            "lc1": {"unit_id": "l1", "handler": Mock()},
        }

        from heroku.inline.types import InlineCall

        call_form = InlineCall(_make_call(b"close"), reg.inline, "f1")
        deleted = await reg.inline._close_unit_handler(call_form)
        self.assertTrue(deleted)
        form_unloaded.assert_awaited_once()
        self.assertNotIn("f1", reg.inline._units)
        self.assertNotIn("fc1", reg.inline._custom_map)

        call_list = InlineCall(_make_call(b"close"), reg.inline, "l1")
        await reg.inline._list_page(call_list, "close", unit_id="l1")
        list_unloaded.assert_awaited_once()
        self.assertNotIn("l1", reg.inline._units)
        self.assertNotIn("lc1", reg.inline._custom_map)


class SafeShutdownAndMiscBatch1Tests(unittest.IsolatedAsyncioTestCase):
    async def test_raising_property_does_not_abort_shutdown_or_bot_update_unregister(self):
        reg = _make_registry()
        task_cancelled = asyncio.Event()
        loop_stopped = asyncio.Event()
        on_unload_called = False

        class RaisingPropMod(Module):
            strings = {"name": "RaisingPropMod"}
            __origin__ = "<file>"

            @property
            def explode(self):
                raise RuntimeError("property exploded!")

            @core_loader.need_update("message")
            async def bot_upd(self, event):
                pass

            @core_loader.loop(interval=10)
            async def ticker(self):
                try:
                    await asyncio.Event().wait()
                finally:
                    loop_stopped.set()

            async def on_unload(self):
                nonlocal on_unload_called
                on_unload_called = True

        mod = RaisingPropMod()
        mod.ticker.module_instance = mod
        mod.ticker.start()

        async def bg():
            try:
                await asyncio.Event().wait()
            finally:
                task_cancelled.set()

        mod.create_task(bg())
        reg.register_bot_update_handlers(mod)
        await asyncio.sleep(0)
        self.assertTrue(reg.inline._bot_update_handlers)

        await reg._shutdown_module(mod, "unload")
        self.assertTrue(on_unload_called)
        self.assertTrue(task_cancelled.is_set())
        self.assertTrue(loop_stopped.is_set())
        self.assertEqual(reg.inline._bot_update_handlers, {})

    async def test_module_config_flushed_on_unload_and_class_rename(self):
        db = _FakeDB()
        reg = _make_registry(db=db)

        class CfgFlushMod(Module):
            strings = {"name": "CfgFlushMod"}
            __origin__ = "<file>"

            def __init__(self):
                self.config = ModuleConfig(ConfigValue("api_key", "default"))

        mod = CfgFlushMod()
        mod.allmodules = reg
        mod.internal_init()
        mod.name = "CfgFlushMod"
        mod._ratko_ready = True
        mod.config["api_key"] = "updated_secret"
        reg.modules = [mod]

        with patch.object(core_loader, "LOADED_MODULES_DIR", tempfile.gettempdir()):
            await reg.unload_module("CfgFlushMod")

        self.assertEqual(db.get("CfgFlushMod", "__config__"), {"api_key": "updated_secret"})

        # Class-rename unload in LoaderMod.load_module also flushes old module's config
        url = "https://example.com/rename_cfg.py"
        old_mod = CfgFlushMod()
        old_mod.allmodules = reg
        old_mod.internal_init()
        old_mod.name = "CfgFlushMod"
        old_mod.__origin__ = url
        old_mod._ratko_ready = True
        old_mod.config["api_key"] = "renamed_secret"
        reg.modules = [old_mod]
        db.set("LoaderMod", "loaded_modules", {"CfgFlushMod": url})

        loader_mod = object.__new__(loader_module.LoaderMod)
        loader_mod._db = db
        loader_mod.db = db
        loader_mod._client = reg.client
        loader_mod.client = reg.client
        loader_mod.allmodules = reg
        loader_mod.inline = reg.inline
        loader_mod.config = {
            "MODULES_REPO": loader_module.DEFAULT_MODULES_REPO,
            "ADDITIONAL_REPOS": [],
            "share_link": False,
            "show_banner": False,
            "command_emoji": "•",
        }
        loader_mod.strings = {"load_failed": "failed"}
        loader_mod.lookup = lambda name: None
        loader_mod.get = lambda k, d=None: db.get("LoaderMod", k, d)
        loader_mod.set = lambda k, v: db.set("LoaderMod", k, v)
        loader_mod.update_modules_in_db = Mock()

        new_src = (
            "from heroku import loader\n"
            "class CfgFlushRenamedMod(loader.Module):\n"
            "    strings = {'name': 'CfgFlushRenamed'}\n"
        )
        tmpdir = tempfile.mkdtemp(prefix="ratko-rename-cfg-")
        self.addCleanup(shutil.rmtree, tmpdir, True)
        with patch.object(core_loader, "LOADED_MODULES_DIR", tmpdir):
            ok = await loader_mod.load_module(
                new_src, None, origin=url, save_fs=True, boot_update=True
            )
            for m in list(reg.modules):
                pym = getattr(m, "__python_module__", None)
                if pym is not None:
                    import sys
                    sys.modules.pop(pym.__name__, None)
        self.assertTrue(ok)
        self.assertEqual(db.get("CfgFlushMod", "__config__"), {"api_key": "renamed_secret"})

    async def test_placeholders_unregistered_on_shutdown_and_help_handles_missing_config(self):
        reg = _make_registry()

        class PhMod(Module):
            strings = {"name": "PhMod"}
            __origin__ = "<file>"

            async def ph_cb(self, data=None):
                return "val"

        old_mod = PhMod()
        new_mod = PhMod()
        utils.register_placeholder("old_ph_b1", old_mod.ph_cb, "Old desc")
        utils.register_placeholder("new_ph_b1", new_mod.ph_cb, None)
        self.addCleanup(placeholders_mod.custom_placeholders.pop, "old_ph_b1", None)
        self.addCleanup(placeholders_mod.custom_placeholders.pop, "new_ph_b1", None)

        # help_placeholders must not raise when Help.__config__ is None in DB
        fake_self = SimpleNamespace(db=_FakeDB())
        lines = utils.help_placeholders("PhMod", fake_self)
        self.assertEqual(len(lines), 2)
        self.assertTrue(any("{old_ph_b1} - Old desc" in line for line in lines))
        self.assertTrue(any("{new_ph_b1} - No docs" in line for line in lines))

        # Shutting down old_mod unregisters ONLY old_mod's placeholder, preserving new_mod's
        await reg._shutdown_module(old_mod, "update")
        self.assertNotIn("old_ph_b1", placeholders_mod.custom_placeholders)
        self.assertIn("new_ph_b1", placeholders_mod.custom_placeholders)

    def test_unregister_event_handlers_includes_inline_bot_client(self):
        class BotClientStub:
            def __init__(self, handlers):
                self._handlers = list(handlers)
                self.removed = []

            def list_event_handlers(self):
                return list(self._handlers)

            def remove_event_handler(self, cb, ev=None):
                self.removed.append((cb, ev))
                return 1

        class EvMod(Module):
            strings = {"name": "EvMod"}

            async def on_bot_ev(self, ev):
                pass

        class OtherEvMod(Module):
            strings = {"name": "OtherEvMod"}

            async def on_other_ev(self, ev):
                pass

        mod = EvMod()
        other = OtherEvMod()
        ev1, ev2 = object(), object()
        partial_cb = functools.partial(mod.on_bot_ev)
        bot_client = BotClientStub(
            [
                (mod.on_bot_ev, ev1),
                (partial_cb, ev2),
                (other.on_other_ev, ev1),
            ]
        )
        reg = _make_registry(bot_client=bot_client)
        reg.unregister_event_handlers(mod, "unload")

        removed_cbs = [cb for cb, _ in bot_client.removed]
        self.assertEqual(removed_cbs, [mod.on_bot_ev, partial_cb])

    async def test_unload_module_safe_across_concurrent_remove_and_missing_file(self):
        reg = _make_registry()

        class DupNameMod(Module):
            strings = {"name": "SameMod"}
            __origin__ = "<file>"

            def __init__(self, sibling=None):
                self._sibling = sibling

            async def on_unload(self):
                if self._sibling is not None and self._sibling in reg.modules:
                    reg.modules.remove(self._sibling)

        m2 = DupNameMod()
        m1 = DupNameMod(sibling=m2)
        m1.name = m2.name = "SameMod"
        reg.modules = [m1, m2]

        tmpdir = tempfile.mkdtemp(prefix="ratko-safe-rm-")
        self.addCleanup(shutil.rmtree, tmpdir, True)
        f = Path(tmpdir) / f"DupNameMod_{reg.client.tg_id}.py"
        f.write_text("# test", encoding="utf-8")

        def vanish_on_remove(path):
            raise FileNotFoundError(path)

        with (
            patch.object(core_loader, "LOADED_MODULES_DIR", tmpdir),
            patch("heroku.loader.os.remove", side_effect=vanish_on_remove),
        ):
            worked = await reg.unload_module("SameMod")

        self.assertEqual(worked, ["DupNameMod"])
        self.assertEqual(reg.modules, [])


class ReviewFindingsRegressionTests(unittest.IsolatedAsyncioTestCase):
    async def test_gallery_page_mid_unload_no_keyerror_and_no_spurious_error_log(self):
        reg = _make_registry()
        started = asyncio.Event()

        class SlowGalleryMod(Module):
            strings = {"name": "SlowGalleryMod"}
            __origin__ = "<file>"

            async def next_photo(self):
                started.set()
                await asyncio.Event().wait()

        mod = SlowGalleryMod()
        mod.name = "SlowGalleryMod"
        reg.modules = [mod]
        reg.inline._units = {
            "gal1": {
                "type": "gallery",
                "next_handler": mod.next_photo,
                "photos": ["https://example.com/0.jpg"],
                "current_index": 0,
                "caption": "cap",
            }
        }
        reg.inline._bot_client = SimpleNamespace(edit_message=AsyncMock())
        call = _make_call(b"next")

        with patch("heroku.inline.gallery.logger.error") as err_log:
            page_task = asyncio.create_task(reg.inline._gallery_page(call, 1, unit_id="gal1"))
            await asyncio.wait_for(started.wait(), timeout=2)
            # Unload module while _gallery_page is awaiting next_handler
            await reg._shutdown_module(mod, "unload")
            await page_task

        err_log.assert_not_called()
        call.answer.assert_not_awaited()
        self.assertNotIn("gal1", reg.inline._units)

        # Mid-unload during MediaPrevInvalidError in edit_message must NOT raise KeyError
        reg.inline._units = {
            "gal2": {
                "type": "gallery",
                "next_handler": ListGalleryHelper(["https://example.com/0.jpg", "https://example.com/1.jpg"]),
                "photos": ["https://example.com/0.jpg", "https://example.com/1.jpg"],
                "current_index": 0,
                "caption": "cap",
            }
        }

        async def fail_and_unload(*args, **kwargs):
            reg.inline._units.pop("gal2", None)
            raise MediaPrevInvalidError(request=None)

        reg.inline._bot_client.edit_message = AsyncMock(side_effect=fail_and_unload)
        await reg.inline._gallery_page(_make_call(b"p1"), 1, unit_id="gal2")
        self.assertNotIn("gal2", reg.inline._units)

    async def test_run_managed_coro_same_tick_cancel_cleanup_error_and_immutable_owner(self):
        class DummyMod(Module):
            strings = {"name": "DummyMod"}

        # 1. Same-tick inner + outer cancel propagates outer CancelledError
        mod = DummyMod()
        started = asyncio.Event()

        async def sleeper():
            started.set()
            await asyncio.Event().wait()

        outer = asyncio.create_task(_run_managed_module_coro(mod, sleeper()))
        await asyncio.wait_for(started.wait(), timeout=2)
        inner = next(iter(mod._managed_tasks))
        inner.cancel()
        outer.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await outer
        self.assertEqual(mod._managed_tasks, set())

        # 2. Outer cancel while inner finally raises RuntimeError still propagates CancelledError
        mod2 = DummyMod()
        started2 = asyncio.Event()

        async def faulty_cleanup():
            started2.set()
            try:
                await asyncio.Event().wait()
            finally:
                raise RuntimeError("cleanup boom")

        outer2 = asyncio.create_task(_run_managed_module_coro(mod2, faulty_cleanup()))
        await asyncio.wait_for(started2.wait(), timeout=2)
        with patch("heroku.types.logger.exception") as log_exc:
            outer2.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await outer2
        log_exc.assert_called_once()
        self.assertEqual(mod2._managed_tasks, set())

        # 3. Immutable built-in type owner (e.g. dict.fromkeys) is excluded and never crashes
        self.assertIsNone(_get_module_owner(dict.fromkeys))

        async def quick():
            return 42

        task = _spawn_managed_module_task(dict, quick())
        self.assertEqual(await task, 42)

        # 4. Sync ConfigValue.on_change is skipped when owner is unloading
        sync_calls = []

        class SyncCfgMod(Module):
            strings = {"name": "SyncCfgMod"}

            def on_sync(self):
                sync_calls.append(1)

        smod = SyncCfgMod()
        cv = ConfigValue("k", default="v0", value="v0", on_change=smod.on_sync)
        cv.value = "v1"
        self.assertEqual(sync_calls, [1])
        smod._unloading = True
        cv.value = "v2"
        self.assertEqual(sync_calls, [1])

    def test_unregister_inline_stuff_preserves_overwritten_shared_staticmethod(self):
        reg = _make_registry()

        class SharedStaticMod(Module):
            strings = {"name": "SharedStaticMod"}

            @staticmethod
            async def shared_inline_handler(query):
                pass

            @staticmethod
            async def shared_callback_handler(call):
                pass

        old_inst = SharedStaticMod()
        new_inst = SharedStaticMod()
        reg.register_inline_stuff(old_inst)
        reg.register_inline_stuff(new_inst)

        # Unloading old_inst MUST NOT remove the shared staticmethod now owned by new_inst
        reg.unregister_inline_stuff(old_inst, "update")
        self.assertIs(reg.inline_handlers["shared"], SharedStaticMod.shared_inline_handler)
        self.assertIs(reg._inline_handler_owners["shared"], new_inst)
        self.assertIs(reg.callback_handlers["shared"], SharedStaticMod.shared_callback_handler)
        self.assertIs(reg._callback_handler_owners["shared"], new_inst)

        # Unloading new_inst DOES remove them
        reg.unregister_inline_stuff(new_inst, "unload")
        self.assertEqual(reg.inline_handlers, {})
        self.assertEqual(reg.callback_handlers, {})

    async def test_helper_bound_inline_and_callback_handlers_track_on_owning_module(self):
        reg = _make_registry()
        reg.inline.check_inline_security = AsyncMock(return_value=True)

        inl_started = asyncio.Event()
        inl_cancelled = asyncio.Event()
        cb_started = asyncio.Event()
        cb_cancelled = asyncio.Event()

        class Helper:
            async def handle_inl(self, query):
                inl_started.set()
                try:
                    await asyncio.Event().wait()
                finally:
                    inl_cancelled.set()

            async def handle_cb(self, call):
                cb_started.set()
                try:
                    await asyncio.Event().wait()
                finally:
                    cb_cancelled.set()

        class DelegatingMod(Module):
            strings = {"name": "DelegatingMod"}
            __origin__ = "<file>"

            def __init__(self):
                self.helper = Helper()
                self.h_inline_handler = self.helper.handle_inl
                self.c_callback_handler = self.helper.handle_cb

        mod = DelegatingMod()
        mod.name = "DelegatingMod"
        reg.modules = [mod]
        reg.register_inline_stuff(mod)

        raw_q = SimpleNamespace(
            id="hq1",
            text="h arg",
            sender_id=1,
            builder=SimpleNamespace(article=AsyncMock()),
            answer=AsyncMock(),
        )
        t_inl = asyncio.create_task(reg.inline._inline_handler(raw_q))
        t_cb = asyncio.create_task(reg.inline._callback_query_handler(_make_call(b"x")))
        await asyncio.wait_for(inl_started.wait(), timeout=2)
        await asyncio.wait_for(cb_started.wait(), timeout=2)

        # Both tasks must be tracked on mod._managed_tasks (NOT only on mod.helper)
        self.assertEqual(len(mod._managed_tasks), 2)
        self.assertFalse(hasattr(mod.helper, "_managed_tasks"))

        await reg._shutdown_module(mod, "unload")
        await asyncio.gather(t_inl, t_cb)

        self.assertTrue(inl_cancelled.is_set())
        self.assertTrue(cb_cancelled.is_set())
        self.assertEqual(mod._managed_tasks, set())


if __name__ == "__main__":
    unittest.main()
