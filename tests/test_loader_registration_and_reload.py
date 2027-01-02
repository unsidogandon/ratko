"""Regression tests for Batch 2: concurrent complete_registration serialization,
pre-shutdown core collision validation, instance-identity unregister_*,
client_ready unload & InfiniteLoop fixes, Stage 2 boot_update DB re-check,
stable external __module__ & core collision protection, SelfSuspend cleanup,
resilient reload_core, and InlineManager double-attach prevention."""

import asyncio
import functools
from pathlib import Path
import shutil
import sys
import tempfile
from types import ModuleType, SimpleNamespace
import unittest
from unittest.mock import AsyncMock, Mock, patch

# inline.core participates in a pre-existing import cycle that is only
# resolved when heroku.main is imported first (as the entry point does)
import heroku.main  # noqa: F401
from heroku import loader as core_loader
from heroku import utils
from heroku.inline.core import InlineManager
from heroku.modules import loader as loader_module
from heroku.types import CoreOverwriteError, CoreUnloadError, Module, SelfSuspend
from heroku.utils import placeholders as placeholders_mod


class _FakeDB(dict):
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
        return True


class _FakeClient:
    def __init__(self, tg_id=77):
        self.tg_id = tg_id
        self.api_id = 1
        self.api_hash = "hash"
        self.dispatcher = SimpleNamespace(raw_handlers=[])
        self.heroku_entity_cache = {}
        self.heroku_me = SimpleNamespace(id=tg_id, premium=False)
        self.get_entity = AsyncMock()
        self.force_get_entity = AsyncMock()
        self._event_handlers = []

    def add_event_handler(self, cb, event=None):
        self._event_handlers.append((cb, event))

    def remove_event_handler(self, cb, event=None):
        before = len(self._event_handlers)
        self._event_handlers = [
            pair
            for pair in self._event_handlers
            if not (pair[0] is cb and (event is None or pair[1] is event))
        ]
        return before - len(self._event_handlers)

    def list_event_handlers(self):
        return list(self._event_handlers)

    async def __call__(self, request):
        return SimpleNamespace(filters=[])


class _FakeBotClient:
    def __init__(self):
        self.handlers = []
        self.started = False
        self.disconnected = False
        self.me = SimpleNamespace(id=42, username="ratko_test_bot")
        self.add_calls = []

    def add_event_handler(self, cb, ev):
        self.add_calls.append((cb, ev))
        self.handlers.append((cb, ev))

    def remove_event_handler(self, cb, ev=None):
        before = len(self.handlers)
        self.handlers = [
            pair
            for pair in self.handlers
            if not (pair[0] is cb and (ev is None or pair[1] is ev))
        ]
        return before - len(self.handlers)

    def list_event_handlers(self):
        return list(self.handlers)

    async def start(self, bot_token=None):
        self.started = True
        return self

    async def get_me(self):
        return self.me

    async def disconnect(self):
        self.disconnected = True


class _CallableStrings(dict):
    def __call__(self, key):
        return self[key]


def _make_registry(db=None, *, tg_id=77, bot_client=None):
    reg = object.__new__(core_loader.Modules)
    reg.commands = {}
    reg._command_handlers = {}
    reg.inline_handlers = {}
    reg.callback_handlers = {}
    reg._inline_handler_owners = {}
    reg._callback_handler_owners = {}
    reg._last_unload_timed_out = []
    reg._registration_locks = {}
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
        getkey=lambda k: False,
        db=reg._db,
        load_module_translations=AsyncMock(return_value={}),
    )
    reg.client = _FakeClient(tg_id=tg_id)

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
    mgr._bot_handlers_attached = True
    mgr._me = tg_id
    mgr._name = "Tester"
    mgr.bot_username = "ratko_test_bot"
    mgr._bot_client = bot_client
    mgr._bot = SimpleNamespace(delete_message=AsyncMock())
    mgr._bot_prewarm = None
    mgr._task = None
    mgr._cleaner_task = None
    mgr._post_init_task = None
    mgr._bot_update_handlers = {}
    mgr._bot_handler_refs = {}
    reg.inline = mgr
    return reg


def _make_loader_mod(reg, db=None, *, auto_update=False):
    db = db if db is not None else reg._db
    mod = object.__new__(loader_module.LoaderMod)
    mod.fully_loaded = True
    mod._secure_boot = False
    mod._skip_update_modules = False
    mod._links_cache = {}
    mod._storage = SimpleNamespace(fetch=AsyncMock())
    mod._autosave_ticks = 0
    mod._db = db
    mod.db = db
    mod._client = reg.client
    mod.client = reg.client
    mod.allmodules = reg
    mod.inline = reg.inline
    mod.__origin__ = "<core>"
    mod.name = "Loader"
    mod.config = {
        "MODULES_REPO": loader_module.DEFAULT_MODULES_REPO,
        "ADDITIONAL_REPOS": [],
        "auto_update_modules": auto_update,
        "share_link": False,
        "basic_auth": None,
        "command_emoji": "•",
        "rich_mode": False,
        "show_banner": False,
    }
    mod.strings = _CallableStrings(
        {
            "name": "Loader",
            "finding_module_in_repos": "finding",
            "installing": "installing {}",
            "no_module": "no_module",
            "load_failed": "load_failed",
            "ffmpeg_required": "ffmpeg_required",
            "inline_init_failed": "inline_init_failed",
            "version_incompatible": "version_incompatible {}",
            "requirements_failed": "requirements_failed",
            "requirements_installing": "requirements_installing {}",
            "requirements_restart": "requirements_restart {}",
            "blob_link": "blob_link",
            "overwrite_module": "overwrite_module {}",
            "overwrite_command": "overwrite_command {}{}",
            "unloaded": "{} unloaded {}",
            "unloaded_timeout": "{} unloaded_timeout {}",
            "not_unloaded": "not_unloaded",
            "unload_core": "unload_core {}",
            "cannot_unload_lib": "cannot_unload_lib",
            "loaded": "loaded {} {} {} {} {} {} {} {} {} {}",
            "undoc": "undoc",
            "developer": "dev {}",
            "modlink": "link {}",
            "depends_from": "deps {}",
            "ihandler": "ih {} {}",
        }
    )
    mod.lookup = reg.lookup
    mod.get_prefix = lambda: "."
    return mod


class ConcurrentRegistrationAndIdentityUnregisterTest(unittest.IsolatedAsyncioTestCase):
    async def test_concurrent_complete_registration_serializes_same_class_and_keeps_one_live(self):
        reg = _make_registry()
        unload_started = asyncio.Event()
        release_unload = asyncio.Event()
        unload_order = []

        class RaceMod(Module):
            strings = {"name": "Race"}
            __origin__ = "<file>"

            def __init__(self, tag, block_unload=False):
                self.tag = tag
                self.name = "Race"
                self._block_unload = block_unload

            async def on_unload(self):
                unload_order.append(f"start:{self.tag}")
                if self._block_unload:
                    unload_started.set()
                    await release_unload.wait()
                unload_order.append(f"end:{self.tag}")

        old = RaceMod("old", block_unload=True)
        await reg.complete_registration(old)

        new_a = RaceMod("a")
        new_b = RaceMod("b")
        t1 = asyncio.create_task(reg.complete_registration(new_a))
        await asyncio.wait_for(unload_started.wait(), timeout=2.0)
        # Launch second registration while first is mid-shutdown of old
        t2 = asyncio.create_task(reg.complete_registration(new_b))
        await asyncio.sleep(0)
        release_unload.set()
        await asyncio.gather(t1, t2)

        self.assertEqual(len(reg.modules), 1)
        self.assertIs(reg.modules[0], new_b)
        self.assertTrue(getattr(old, "_unloading", False))
        self.assertTrue(getattr(new_a, "_unloading", False))
        self.assertFalse(getattr(new_b, "_unloading", False))
        # old completely finished unloading before new_a was shut down for new_b
        self.assertEqual(unload_order, ["start:old", "end:old", "start:a", "end:a"])

    async def test_unregister_handlers_match_by_instance_identity_not_class_name(self):
        bot_client = _FakeBotClient()
        reg = _make_registry(bot_client=bot_client)

        class SharedClsMod(Module):
            strings = {"name": "SharedCls"}
            __origin__ = "<file>"

            @core_loader.command()
            async def ping(self, message):
                return self

            @core_loader.watcher()
            async def on_msg(self, message):
                pass

            @core_loader.raw_handler(str)
            async def on_raw(self, update):
                pass

            @core_loader.need_update("message")
            async def on_bot_upd(self, event):
                pass

            async def direct_ev(self, event):
                pass

        old_inst = SharedClsMod()
        new_inst = SharedClsMod()
        for inst in (old_inst, new_inst):
            inst.allmodules = reg
            inst.internal_init()

        reg.register_commands(old_inst)
        reg.register_commands(new_inst)
        reg.watchers = [old_inst.on_msg, new_inst.on_msg]
        reg.client.dispatcher.raw_handlers = [old_inst.on_raw, new_inst.on_raw]
        reg.client.add_event_handler(old_inst.direct_ev, "ev")
        reg.client.add_event_handler(functools.partial(old_inst.direct_ev), "ev2")
        reg.client.add_event_handler(new_inst.direct_ev, "ev")
        reg.register_bot_update_handlers(old_inst)
        reg.register_bot_update_handlers(new_inst)

        # Unregistering old_inst must NEVER strip new_inst's handlers!
        reg.unregister_commands(old_inst, "update")
        reg.unregister_watchers(old_inst, "update")
        reg.unregister_raw_handlers(old_inst, "update")
        reg.unregister_event_handlers(old_inst, "update")
        reg.unregister_bot_update_handlers(old_inst, "update")

        self.assertIn("ping", reg.commands)
        self.assertIs(reg.commands["ping"].__self__, new_inst)
        self.assertEqual(reg._command_handlers["ping"], [new_inst.ping])
        self.assertEqual(reg.watchers, [new_inst.on_msg])
        self.assertEqual(reg.client.dispatcher.raw_handlers, [new_inst.on_raw])
        self.assertEqual(
            [cb for cb, _ in reg.client.list_event_handlers()],
            [new_inst.direct_ev],
        )
        # Bot update handler belongs to new_inst, so old_inst must not remove it
        self.assertEqual(len(reg.inline._bot_update_handlers), 1)
        stored_handler = next(iter(reg.inline._bot_update_handlers.values()))[1]
        self.assertIs(stored_handler.__self__, new_inst)

    async def test_core_command_and_name_collision_aborts_before_destroying_old_instance(self):
        tmpdir = tempfile.mkdtemp(prefix="ratko-precheck-")
        self.addCleanup(shutil.rmtree, tmpdir, True)
        db = _FakeDB()
        reg = _make_registry(db, tg_id=77)
        loader_mod = _make_loader_mod(reg, db)

        class CoreHelpMod(Module):
            strings = {"name": "Help"}
            __origin__ = "<core>"

            @core_loader.command()
            async def help(self, message):
                return "core-help"

        core_help = CoreHelpMod()
        core_help.name = "Help"
        await reg.complete_registration(core_help)
        reg.register_commands(core_help)

        v1_src = (
            "from heroku import loader\n"
            "class WorkingExtMod(loader.Module):\n"
            "    strings = {'name': 'WorkingExt'}\n"
            "    unloaded = False\n"
            "    async def on_unload(self):\n"
            "        self.unloaded = True\n"
            "    @loader.command()\n"
            "    async def working(self, message):\n"
            "        return 'v1'\n"
        )
        v2_cmd_collision = (
            "from heroku import loader\n"
            "class WorkingExtMod(loader.Module):\n"
            "    strings = {'name': 'WorkingExt'}\n"
            "    @loader.command()\n"
            "    async def help(self, message):\n"
            "        return 'hijack'\n"
        )
        v2_name_collision = (
            "from heroku import loader\n"
            "class WorkingExtMod(loader.Module):\n"
            "    strings = {'name': 'HELP'}\n"
            "    @loader.command()\n"
            "    async def working(self, message):\n"
            "        return 'v2'\n"
        )

        with patch.object(core_loader, "LOADED_MODULES_DIR", tmpdir):
            self.assertTrue(await loader_mod.load_module(v1_src, None, save_fs=True))
            v1_inst = next(
                m for m in reg.modules if m.__class__.__name__ == "WorkingExtMod"
            )
            v1_py_mod = v1_inst.__python_module__
            self.addCleanup(sys.modules.pop, v1_py_mod.__name__, None)

            for bad_src in (v2_cmd_collision, v2_name_collision):
                with self.subTest(src=bad_src[:60]):
                    ok = await loader_mod.load_module(bad_src, None, save_fs=True)
                    self.assertFalse(ok)
                    self.assertIn(v1_inst, reg.modules)
                    self.assertFalse(v1_inst.unloaded)
                    self.assertFalse(getattr(v1_inst, "_unloading", False))
                    self.assertIs(sys.modules[v1_py_mod.__name__], v1_py_mod)
                    self.assertEqual(await reg.commands["working"](None), "v1")
                    self.assertEqual(await reg.commands["help"](None), "core-help")


class UnloadDuringClientReadyAndLoopTest(unittest.IsolatedAsyncioTestCase):
    async def test_loop_bound_before_client_ready_and_unload_cancels_ready_without_resurrection(self):
        tmpdir = tempfile.mkdtemp(prefix="ratko-mid-ready-")
        self.addCleanup(shutil.rmtree, tmpdir, True)
        db = _FakeDB()
        reg = _make_registry(db, tg_id=88)
        loader_mod = _make_loader_mod(reg, db)
        reg.modules.append(loader_mod)

        events = []
        ready_entered = asyncio.Event()
        loop_ran = asyncio.Event()
        seen_module_instance = []

        src = (
            "import asyncio\n"
            "from heroku import loader\n"
            "class MidReadyMod(loader.Module):\n"
            "    strings = {'name': 'MidReady'}\n"
            "    @loader.loop(interval=0.01, autostart=False)\n"
            "    async def worker(self):\n"
            "        self._on_tick()\n"
            "        await asyncio.sleep(5)\n"
            "    async def client_ready(self):\n"
            "        await self._on_ready()\n"
            "    async def on_unload(self):\n"
            "        self._on_unload()\n"
        )

        orig_send_config = reg.send_config_one

        def hook_config(mod, skip_hook=False):
            orig_send_config(mod, skip_hook)
            if mod.__class__.__name__ == "MidReadyMod":

                def on_tick():
                    loop_ran.set()

                async def on_ready():
                    seen_module_instance.append(mod.worker.module_instance)
                    mod.worker.start()
                    await asyncio.wait_for(loop_ran.wait(), timeout=2.0)
                    ready_entered.set()
                    try:
                        await asyncio.Event().wait()
                    except asyncio.CancelledError:
                        events.append("client_ready_cancelled")
                        raise

                def on_unload():
                    events.append("on_unload")

                mod._on_tick = on_tick
                mod._on_ready = on_ready
                mod._on_unload = on_unload

        reg.send_config_one = hook_config

        with patch.object(core_loader, "LOADED_MODULES_DIR", tmpdir):
            load_task = asyncio.create_task(
                loader_mod.load_module(
                    src,
                    None,
                    origin="https://example.com/midready.py",
                    save_fs=True,
                )
            )
            await asyncio.wait_for(ready_entered.wait(), timeout=2.0)
            mod_inst = next(
                m for m in reg.modules if m.__class__.__name__ == "MidReadyMod"
            )
            self.assertIs(seen_module_instance[0], mod_inst)
            self.assertTrue(mod_inst.worker.status)

            # Unload while client_ready() is suspended
            worked = await reg.unload_module("MidReadyMod")
            self.assertEqual(worked, ["MidReadyMod"])
            result = await load_task

        self.assertFalse(result)
        # client_ready MUST be cancelled BEFORE on_unload runs
        self.assertEqual(events, ["client_ready_cancelled", "on_unload"])
        self.assertFalse(mod_inst.worker.status)
        self.assertIsNone(mod_inst.worker._task)
        self.assertEqual(mod_inst._managed_tasks, set())
        self.assertNotIn(mod_inst, reg.modules)
        # Must NOT resurrect .py on disk or write URL to DB
        self.assertFalse((Path(tmpdir) / "MidReadyMod_88.py").exists())
        self.assertIsNone(db.get("LoaderMod", "loaded_modules"))

    async def test_infinite_loop_sync_stop_then_start_restarts_cleanly(self):
        ticks = []
        first_entered = asyncio.Event()
        second_tick = asyncio.Event()

        class LoopMod(Module):
            strings = {"name": "LoopMod"}

            @core_loader.loop(interval=0.01, autostart=False)
            async def ticker(self):
                ticks.append(len(ticks) + 1)
                if len(ticks) == 1:
                    first_entered.set()
                    await asyncio.Event().wait()
                else:
                    second_tick.set()

        mod = LoopMod()
        mod.ticker.module_instance = mod
        mod.ticker.start()
        await asyncio.wait_for(first_entered.wait(), timeout=2.0)
        first_task = mod.ticker._task
        self.assertIsNotNone(first_task)

        # Synchronous stop() immediately followed by start() without awaiting stop()
        mod.ticker.stop()
        self.assertIsNone(mod.ticker._task)
        mod.ticker.start()
        second_task = mod.ticker._task
        self.assertIsNotNone(second_task)
        self.assertIsNot(second_task, first_task)

        await asyncio.wait_for(second_tick.wait(), timeout=2.0)
        self.assertTrue(first_task.cancelled())
        self.assertTrue(mod.ticker.status)
        self.assertIs(mod.ticker._task, second_task)

        # await stop() cleanly stops the restarted loop
        await asyncio.wait_for(mod.ticker.stop(), timeout=2.0)
        self.assertIsNone(mod.ticker._task)
        self.assertFalse(mod.ticker.status)
        self.assertTrue(second_task.done())

    async def test_stage2_boot_update_rechecks_db_after_install_requirements(self):
        tmpdir = tempfile.mkdtemp(prefix="ratko-boot-pip-race-")
        self.addCleanup(shutil.rmtree, tmpdir, True)
        url = "https://example.com/bootpkg.py"
        src = (
            "# requires: demo-pkg\n"
            "from heroku import loader\n"
            "class BootPkgMod(loader.Module):\n"
            "    strings = {'name': 'BootPkg'}\n"
        )
        db = _FakeDB({"LoaderMod": {"loaded_modules": {"BootPkgMod": url}}})
        reg = _make_registry(db, tg_id=91)
        loader_mod = _make_loader_mod(reg, db, auto_update=True)
        loader_mod._storage = SimpleNamespace(fetch=AsyncMock(return_value=src))

        async def fake_install_reqs(reqs, **kwargs):
            # Simulate user running .ulm BootPkgMod while pip install is in flight
            db.set("LoaderMod", "loaded_modules", {})
            return True

        loader_mod.install_requirements = AsyncMock(side_effect=fake_install_reqs)

        with patch.object(core_loader, "LOADED_MODULES_DIR", tmpdir):
            res = await loader_mod.download_and_install(
                url, name="BootPkgMod", boot_update=True
            )

        self.assertEqual(res, loader_module.MODULE_LOADING_SUCCESS)
        loader_mod.install_requirements.assert_awaited_once()
        self.assertEqual(reg.modules, [])
        self.assertFalse((Path(tmpdir) / "BootPkgMod_91.py").exists())
        self.assertEqual(db.get("LoaderMod", "loaded_modules"), {})

    async def test_self_unload_inside_client_ready_does_not_self_cancel_and_skips_save_fs(self):
        tmpdir = tempfile.mkdtemp(prefix="ratko-self-ulm-ready-")
        self.addCleanup(shutil.rmtree, tmpdir, True)
        db = _FakeDB()
        reg = _make_registry(db, tg_id=92)
        loader_mod = _make_loader_mod(reg, db)
        finished_after_unload = False
        sibling_cancelled = asyncio.Event()

        src = (
            "import asyncio\n"
            "from heroku import loader\n"
            "class SelfUlmReadyMod(loader.Module):\n"
            "    strings = {'name': 'SelfUlmReady'}\n"
            "    async def client_ready(self):\n"
            "        await self._run_self_unload()\n"
        )

        orig_send_config = reg.send_config_one

        def hook_config(mod, skip_hook=False):
            orig_send_config(mod, skip_hook)
            if mod.__class__.__name__ == "SelfUlmReadyMod":

                async def bg():
                    try:
                        await asyncio.Event().wait()
                    finally:
                        sibling_cancelled.set()

                async def run_self_unload():
                    nonlocal finished_after_unload
                    mod.create_task(bg())
                    await asyncio.sleep(0)
                    await reg.unload_module("SelfUlmReadyMod")
                    finished_after_unload = True

                mod._run_self_unload = run_self_unload

        reg.send_config_one = hook_config

        with patch.object(core_loader, "LOADED_MODULES_DIR", tmpdir):
            ok = await loader_mod.load_module(
                src, None, origin="https://example.com/selfulm.py", save_fs=True
            )

        self.assertFalse(ok)
        self.assertTrue(finished_after_unload)
        self.assertTrue(sibling_cancelled.is_set())
        self.assertEqual(reg.modules, [])
        self.assertFalse((Path(tmpdir) / "SelfUlmReadyMod_92.py").exists())


class CoreCollisionAndStableNamespaceTest(unittest.IsolatedAsyncioTestCase):
    async def test_external_module_stable_namespace_never_clobbers_core_and_unloads_cleanly(self):
        tmpdir = tempfile.mkdtemp(prefix="ratko-stable-ns-")
        self.addCleanup(shutil.rmtree, tmpdir, True)
        db = _FakeDB()
        reg = _make_registry(db, tg_id=55)
        loader_mod = _make_loader_mod(reg, db)

        # Simulate core `heroku.modules.test` loaded in sys.modules and registry
        core_py_mod = ModuleType("heroku.modules.test")
        prev_core = sys.modules.get("heroku.modules.test")
        sys.modules["heroku.modules.test"] = core_py_mod
        self.addCleanup(
            lambda: (
                sys.modules.__setitem__("heroku.modules.test", prev_core)
                if prev_core is not None
                else sys.modules.pop("heroku.modules.test", None)
            )
        )

        class CoreTestMod(Module):
            __module__ = "heroku.modules.test"
            strings = {"name": "Tester"}
            __origin__ = "<core heroku.modules.test>"

        core_test = CoreTestMod()
        core_test.__python_module__ = core_py_mod
        core_test.name = "Tester"
        await reg.complete_registration(core_test)

        ext_src = (
            "from heroku import loader\n"
            "class CustomTestMod(loader.Module):\n"
            "    strings = {'name': 'CustomTest'}\n"
            "    @loader.command()\n"
            "    async def mytest(self, message):\n"
            "        return 'ext'\n"
        )

        with patch.object(core_loader, "LOADED_MODULES_DIR", tmpdir):
            ok = await loader_mod.load_module(
                ext_src,
                None,
                name="test",
                origin="https://example.com/test.py",
                save_fs=True,
            )
            self.assertTrue(ok)
            ext_inst = next(
                m for m in reg.modules if m.__class__.__name__ == "CustomTestMod"
            )
            self.addCleanup(sys.modules.pop, ext_inst.__python_module__.__name__, None)

            # Consistent namespace + core sys.modules untouched
            self.assertEqual(
                ext_inst.__class__.__module__, "heroku.modules.CustomTestMod_55"
            )
            self.assertIs(sys.modules["heroku.modules.test"], core_py_mod)
            self.assertFalse(loader_mod._is_core_module(ext_inst))
            self.assertTrue(loader_mod._is_core_module(core_test))

            # Restart from disk produces the EXACT SAME __module__
            saved_path = Path(tmpdir) / "CustomTestMod_55.py"
            self.assertTrue(saved_path.exists())
            fresh_reg = _make_registry(db, tg_id=55)
            restarted = await fresh_reg._register_modules([saved_path], "<file>")
            self.assertEqual(len(restarted), 1)
            self.addCleanup(
                sys.modules.pop, restarted[0].__python_module__.__name__, None
            )
            self.assertEqual(
                restarted[0].__class__.__module__,
                ext_inst.__class__.__module__,
            )

            # .ulm succeeds cleanly on external module without touching core
            msg = await loader_mod.unload_module("CustomTestMod")
            self.assertIn("unloaded", msg)
            self.assertNotIn(ext_inst, reg.modules)
            self.assertIn(core_test, reg.modules)
            self.assertIs(sys.modules["heroku.modules.test"], core_py_mod)

            # Avoids double _{tg_id} suffix and falls back cleanly when tg_id is unavailable
            already_suffixed_src = (
                "from heroku import loader\n"
                "class AlreadySuffixed_55(loader.Module):\n"
                "    strings = {'name': 'AlreadySuffixed'}\n"
            )
            self.assertTrue(
                await loader_mod.load_module(already_suffixed_src, None, save_fs=False)
            )
            suf_inst = next(
                m for m in reg.modules if m.__class__.__name__ == "AlreadySuffixed_55"
            )
            self.addCleanup(sys.modules.pop, suf_inst.__python_module__.__name__, None)
            self.assertEqual(
                suf_inst.__class__.__module__, "heroku.modules.AlreadySuffixed_55"
            )

            no_id_reg = _make_registry(_FakeDB(), tg_id=None)
            no_id_loader = _make_loader_mod(no_id_reg)
            self.assertTrue(
                await no_id_loader.load_module(ext_src, None, name="test", save_fs=False)
            )
            no_id_inst = next(
                m for m in no_id_reg.modules if m.__class__.__name__ == "CustomTestMod"
            )
            self.addCleanup(sys.modules.pop, no_id_inst.__python_module__.__name__, None)
            self.assertEqual(
                no_id_inst.__class__.__module__, "heroku.modules.CustomTestMod"
            )

    async def test_is_core_module_checks_origin_and_honors_remove_core_protection(self):
        db = _FakeDB()
        reg = _make_registry(db, tg_id=56)
        loader_mod = _make_loader_mod(reg, db)

        # External module whose __module__ happens to match a real core file name
        class SpoofedPathExt(Module):
            __module__ = "heroku.modules.test"
            strings = {"name": "SpoofedPathExt"}
            __origin__ = "<file>"

        class RealCoreMod(Module):
            __module__ = "heroku.modules.fake_core_file"
            strings = {"name": "RealCore"}
            __origin__ = "<core heroku.modules.fake_core_file>"

        ext = SpoofedPathExt()
        ext.name = "SpoofedPathExt"
        core_m = RealCoreMod()
        core_m.name = "RealCore"
        reg.modules = [core_m, ext]

        self.assertFalse(loader_mod._is_core_module(ext))
        self.assertTrue(loader_mod._is_core_module(core_m))

        # Core protection active -> refuses unloading core
        res_blocked = await loader_mod.unload_module("RealCore")
        self.assertIn("unload_core", res_blocked)
        self.assertIn(core_m, reg.modules)

        # Core protection disabled -> honors _remove_core_protection
        db.set(heroku.main.__name__, "remove_core_protection", True)
        with patch.object(core_loader, "LOADED_MODULES_DIR", tempfile.gettempdir()):
            res_allowed = await loader_mod.unload_module("RealCore")
        self.assertIn("unloaded", res_allowed)
        self.assertNotIn(core_m, reg.modules)

    async def test_forget_module_namespace_protects_shared_live_module(self):
        reg = _make_registry()
        ns_name = "_ratko_shared_ns_test"
        shared_py_mod = ModuleType(ns_name)
        sys.modules[ns_name] = shared_py_mod
        self.addCleanup(sys.modules.pop, ns_name, None)

        class CoreSurvivor(Module):
            __module__ = ns_name
            __origin__ = "<core>"

        class UnloadingOther(Module):
            __module__ = ns_name
            __origin__ = "<file>"

        core_mod = CoreSurvivor()
        core_mod.__python_module__ = shared_py_mod
        ext_mod = UnloadingOther()
        ext_mod.__python_module__ = shared_py_mod
        ext_mod.allmodules = reg
        reg.modules = [core_mod]

        # Must NOT pop sys.modules[ns_name] while core_mod still uses it
        reg._forget_module_namespace(ext_mod, reg.modules)
        self.assertIs(sys.modules.get(ns_name), shared_py_mod)
        self.assertFalse(hasattr(ext_mod, "__python_module__"))

        # Once core_mod is the last owner and removed, popping succeeds
        reg.modules = []
        reg._forget_module_namespace(core_mod, reg.modules)
        self.assertNotIn(ns_name, sys.modules)

    async def test_case_insensitive_core_collisions_rejected_and_unload_prefers_external(self):
        db = _FakeDB()
        reg = _make_registry(db, tg_id=57)
        loader_mod = _make_loader_mod(reg, db)

        class TranslateMod(Module):
            strings = {"name": "Translate"}
            __origin__ = "<core>"

        class LoaderModStub(Module):
            strings = {"name": "Loader"}
            __origin__ = "<core>"

        core_tr = TranslateMod()
        core_tr.name = "Translate"
        core_ld = LoaderModStub()
        core_ld.name = "Loader"
        await reg.complete_registration(core_tr)
        await reg.complete_registration(core_ld)

        for cls_name, pub_name in (
            ("Translate", "MyTr"),
            ("translatemod", "Other"),
            ("loadermodstub", "Other"),
            ("InnocentMod", "TRANSLATE"),
            ("AnotherMod", "loader"),
        ):
            with self.subTest(cls_name=cls_name, pub_name=pub_name):
                ext_cls = type(
                    cls_name,
                    (Module,),
                    {"strings": {"name": pub_name}, "__origin__": "<string>"},
                )
                ext = ext_cls()
                ext.name = pub_name
                with self.assertRaises(CoreOverwriteError):
                    await reg.complete_registration(ext)

        # If a non-core external module ever coexists with a core module sharing a name,
        # BOTH Modules.unload_module and LoaderMod.unload_module prefer the external module!
        class LegacyExtTranslate(Module):
            strings = {"name": "translate"}
            __origin__ = "<file>"

        ext_tr = LegacyExtTranslate()
        ext_tr.name = "translate"
        ext_tr.allmodules = reg
        ext_tr.internal_init()
        reg.modules.append(ext_tr)

        with patch.object(core_loader, "LOADED_MODULES_DIR", tempfile.gettempdir()):
            res = await loader_mod.unload_module("Translate")

        self.assertIn("unloaded", res)
        self.assertNotIn(ext_tr, reg.modules)
        self.assertIn(core_tr, reg.modules)


class SelfSuspendReloadCoreAndInlineAttachTest(unittest.IsolatedAsyncioTestCase):
    async def test_self_suspend_cleans_up_resources_and_is_not_written_to_db(self):
        tmpdir = tempfile.mkdtemp(prefix="ratko-self-suspend-")
        self.addCleanup(shutil.rmtree, tmpdir, True)
        db = _FakeDB(
            {"LoaderMod": {"loaded_modules": {"ExistingMod": "https://example.com/ok.py"}}}
        )
        reg = _make_registry(db, tg_id=64)
        loader_mod = _make_loader_mod(reg, db)

        bg_cancelled = asyncio.Event()
        loop_started = asyncio.Event()
        on_unload_called = False

        class SuspendMod(Module):
            strings = {"name": "SuspendMod"}
            __origin__ = "https://example.com/suspend.py"

            @core_loader.loop(interval=0.01, autostart=False)
            async def ticker(self):
                loop_started.set()
                await asyncio.Event().wait()

            async def bg(self):
                try:
                    await asyncio.Event().wait()
                finally:
                    bg_cancelled.set()

            async def ev_cb(self, ev):
                pass

            async def ph_cb(self, data=None):
                return "val"

            async def btn_cb(self, call):
                pass

            async def on_unload(self):
                nonlocal on_unload_called
                on_unload_called = True

            async def client_ready(self):
                self.create_task(self.bg())
                self.ticker.start()
                await asyncio.wait_for(loop_started.wait(), timeout=2.0)
                self._client.add_event_handler(self.ev_cb, "ev")
                utils.register_placeholder("susp_ph_test", self.ph_cb, "desc")
                self.inline._custom_map["susp_cb"] = {"handler": self.btn_cb}
                raise SelfSuspend("missing dependency")

        mod = SuspendMod()
        mod.name = "SuspendMod"
        ns_name = "heroku.modules.SuspendMod_64"
        py_mod = ModuleType(ns_name)
        sys.modules[ns_name] = py_mod
        self.addCleanup(sys.modules.pop, ns_name, None)
        self.addCleanup(placeholders_mod.custom_placeholders.pop, "susp_ph_test", None)
        mod.__python_module__ = py_mod

        await reg.complete_registration(mod)
        with self.assertRaises(SelfSuspend):
            await reg.send_ready_one(mod, no_self_unload=True)

        self.assertTrue(bg_cancelled.is_set())
        self.assertEqual(mod._managed_tasks, set())
        self.assertFalse(mod.ticker.status)
        self.assertIsNone(mod.ticker._task)
        self.assertEqual(reg.client.list_event_handlers(), [])
        self.assertNotIn("susp_ph_test", placeholders_mod.custom_placeholders)
        self.assertEqual(reg.inline._custom_map, {})
        # Preserves suspended module semantics: stays in modules + sys.modules, no on_unload
        self.assertFalse(on_unload_called)
        self.assertIn(mod, reg.modules)
        self.assertIs(sys.modules[ns_name], py_mod)
        self.assertFalse(mod._ratko_ready)
        self.assertTrue(mod._ratko_suspended)

        # update_modules_in_db must NOT persist the suspended/unsaved module URL
        loader_mod.update_modules_in_db()
        self.assertEqual(
            db.get("LoaderMod", "loaded_modules"),
            {"ExistingMod": "https://example.com/ok.py"},
        )

    async def test_reload_core_isolates_failures_and_restores_original_core_origins(self):
        db = _FakeDB()
        reg = _make_registry(db, tg_id=65)
        loader_mod = _make_loader_mod(reg, db)

        # Surviving core module whose reload fails before replacement
        class SurvivingCoreMod(Module):
            strings = {"name": "SurvivingCore"}
            __origin__ = "<core heroku.modules.surviving>"

        # Three reloaded core modules: first fails config, second fails ready, third succeeds
        class BadConfigCore(Module):
            strings = {"name": "BadConfigCore"}
            __origin__ = "<core heroku.modules.bad_cfg>"

            def config_complete(self):
                raise RuntimeError("cfg boom")

        class BadReadyCore(Module):
            strings = {"name": "BadReadyCore"}
            __origin__ = "<core heroku.modules.bad_ready>"

            async def client_ready(self):
                raise RuntimeError("ready boom")

        class GoodCore(Module):
            strings = {"name": "GoodCore"}
            __origin__ = "<core heroku.modules.good>"
            ready_called = False

            async def client_ready(self):
                self.ready_called = True

            @core_loader.command()
            async def goodcore(self, message):
                return "alive"

        survivor = SurvivingCoreMod()
        survivor.name = "SurvivingCore"
        bad_cfg = BadConfigCore()
        bad_ready = BadReadyCore()
        good = GoodCore()
        for m in (survivor, bad_cfg, bad_ready, good):
            m.allmodules = reg
            m.internal_init()

        reg.modules = [loader_mod, survivor]

        async def fake_register_all(no_external=False):
            reg.modules.extend([bad_cfg, bad_ready, good])
            return [bad_cfg, bad_ready, good]

        reg.register_all = AsyncMock(side_effect=fake_register_all)

        with patch.object(loader_module.logger, "exception"):
            count = await loader_mod.reload_core()

        # GoodCore still configured & readied despite both prior failures
        self.assertEqual(count, 1)
        self.assertTrue(good.ready_called)
        self.assertTrue(good._ratko_ready)
        self.assertIn("goodcore", reg.commands)
        self.assertNotIn(bad_cfg, reg.modules)
        self.assertNotIn(bad_ready, reg.modules)
        # Surviving core modules restored their exact original <core ...> origins!
        self.assertEqual(survivor.__origin__, "<core heroku.modules.surviving>")
        self.assertEqual(loader_mod.__origin__, "<core>")

    async def test_inline_manager_no_double_attach_during_bot_client_start_window(self):
        mgr = object.__new__(InlineManager)
        mgr._token = "12345:abc"
        mgr._client = _FakeClient(tg_id=100)
        mgr._db = _FakeDB()
        mgr._allmodules = SimpleNamespace(modules=[])
        mgr.translator = SimpleNamespace()
        mgr._units = {}
        mgr._custom_map = {}
        mgr.fsm = {}
        mgr._error_events = {}
        mgr._rev_lookup_cache = {}
        mgr._callback_index = None
        mgr._callback_index_built_at = 0.0
        mgr._markup_ttl = 3600
        mgr.init_complete = False
        mgr._bot_handlers_attached = False
        mgr._me = None
        mgr._name = None
        mgr._bot_client = None
        mgr._bot_prewarm = None
        mgr._task = None
        mgr._cleaner_task = None
        mgr._post_init_task = None
        mgr._bot = None
        mgr.bot_id = None
        mgr.bot_username = None
        mgr._bot_entity = None
        mgr._bot_update_handlers = {}
        mgr._bot_handler_refs = {}

        mgr._assert_token = AsyncMock(return_value=True)
        mgr._cleanup_stale_bot_sessions = Mock()
        mgr._ping_bot = AsyncMock(return_value=True)
        mgr._cleaner = AsyncMock()
        mgr._ensure_bot_folder = AsyncMock()

        start_entered = asyncio.Event()
        release_start = asyncio.Event()
        bot_client = _FakeBotClient()

        async def slow_start(bot_token=None):
            start_entered.set()
            await release_start.wait()
            bot_client.started = True
            return bot_client

        bot_client.start = slow_start

        class UpdateMod(Module):
            strings = {"name": "UpdateMod"}

            async def on_bot_msg(self, event):
                pass

        mod = UpdateMod()

        with (
            patch("heroku.inline.core.TelegramClient", return_value=bot_client),
            patch("heroku.inline.core.SQLiteSession", return_value=object()),
            patch("heroku.inline.core.TelethonBot"),
            patch("heroku.inline.core.get_display_name", return_value="Tester"),
        ):
            reg_task = asyncio.create_task(mgr.register_manager())
            await asyncio.wait_for(start_entered.wait(), timeout=2.0)

            # While start() is awaiting: init_complete is False, registering a handler queues it
            self.assertFalse(mgr.init_complete)
            mgr.register_bot_update_handler("hid_race", "message", mod.on_bot_msg)
            self.assertEqual(bot_client.handlers, [])
            self.assertEqual(bot_client.add_calls, [])

            release_start.set()
            await reg_task
            if mgr._post_init_task is not None:
                await mgr._post_init_task

        self.assertTrue(mgr.init_complete)
        # 4 builtin handlers + EXACTLY 1 custom handler for hid_race (no double attach!)
        custom_calls = [
            cb
            for cb, _ in bot_client.add_calls
            if getattr(cb, "__wrapped__", None) == mod.on_bot_msg
        ]
        self.assertEqual(len(custom_calls), 1)
        custom_live = [
            cb
            for cb, _ in bot_client.handlers
            if getattr(cb, "__wrapped__", None) == mod.on_bot_msg
        ]
        self.assertEqual(len(custom_live), 1)

        # Re-registering the same handler_id replaces cleanly without leaking a duplicate
        mgr.register_bot_update_handler("hid_race", "message", mod.on_bot_msg)
        custom_live_after = [
            cb
            for cb, _ in bot_client.handlers
            if getattr(cb, "__wrapped__", None) == mod.on_bot_msg
        ]
        self.assertEqual(len(custom_live_after), 1)

        # Unregistering removes it completely
        mgr.unregister_bot_update_handler("hid_race")
        custom_live_final = [
            cb
            for cb, _ in bot_client.handlers
            if getattr(cb, "__wrapped__", None) == mod.on_bot_msg
        ]
        self.assertEqual(custom_live_final, [])

        await mgr._stop()

    async def test_infinite_loop_repeated_stop_waits_for_cleanup_completion(self):
        db = _FakeDB()
        reg = _make_registry(db, tg_id=71)
        entered = asyncio.Event()
        release_finally = asyncio.Event()
        cleanup_done = False

        class SlowCleanupLoopMod(Module):
            strings = {"name": "SlowCleanupLoop"}

            @core_loader.loop(interval=10, autostart=False)
            async def worker(self):
                nonlocal cleanup_done
                try:
                    entered.set()
                    await asyncio.Event().wait()
                finally:
                    await release_finally.wait()
                    cleanup_done = True

        mod = SlowCleanupLoopMod()
        mod.allmodules = reg
        mod.internal_init()
        mod.worker.module_instance = mod
        mod.worker.start()
        t1 = mod.worker._task
        await asyncio.wait_for(entered.wait(), timeout=2.0)

        # First stop cancels t1; second await stop() must STILL wait for t1's finally block!
        mod.worker.stop()
        second_stop = mod.worker.stop()
        await asyncio.sleep(0.02)
        self.assertFalse(second_stop.done())
        self.assertFalse(cleanup_done)
        self.assertFalse(mod.worker._wait_for_stop.is_set())

        release_finally.set()
        await asyncio.wait_for(second_stop, timeout=2.0)
        self.assertTrue(t1.done())
        self.assertTrue(cleanup_done)
        self.assertTrue(mod.worker._wait_for_stop.is_set())
        self.assertEqual(mod.worker._stopping_tasks, set())

    async def test_infinite_loop_self_stop_stays_tracked_for_unload_and_external_stop(self):
        db = _FakeDB()
        reg = _make_registry(db, tg_id=72)
        after_self_stop = asyncio.Event()
        cancelled_on_unload = asyncio.Event()

        class SelfStopLoopMod(Module):
            strings = {"name": "SelfStopLoop"}

            @core_loader.loop(interval=10, autostart=False)
            async def worker(self):
                self.worker.stop()
                after_self_stop.set()
                try:
                    await asyncio.Event().wait()
                except asyncio.CancelledError:
                    cancelled_on_unload.set()
                    raise

        mod = SelfStopLoopMod()
        mod.allmodules = reg
        mod.internal_init()
        await reg.complete_registration(mod)
        mod.worker.module_instance = mod
        mod.worker.start()
        loop_task = mod.worker._task
        await asyncio.wait_for(after_self_stop.wait(), timeout=2.0)

        # Task must remain tracked in _stopping_tasks and NOT have marked _wait_for_stop
        self.assertIsNone(mod.worker._task)
        self.assertIn(loop_task, mod.worker._stopping_tasks)
        self.assertFalse(mod.worker._wait_for_stop.is_set())

        # Unload cancels and awaits the self-stopped task cleanly
        await reg._shutdown_module(mod, "unload")
        self.assertTrue(cancelled_on_unload.is_set())
        self.assertTrue(loop_task.done())
        self.assertEqual(mod.worker._stopping_tasks, set())
        self.assertTrue(mod.worker._wait_for_stop.is_set())

    async def test_reload_core_does_not_deadlock_when_settings_fails_before_loader(self):
        db = _FakeDB()
        db.set("CoreMod", "aliases", {"p": "ping"})
        reg = _make_registry(db, tg_id=73)
        old_loader = _make_loader_mod(reg, db)

        class FailingSettings(Module):
            strings = {"name": "Settings"}
            __origin__ = "<core heroku.modules.settings>"

            async def client_ready(self):
                raise RuntimeError("settings failed during reload")

        class AfterLoaderCore(Module):
            strings = {"name": "AfterLoaderCore"}
            __origin__ = "<core heroku.modules.after_loader>"
            ready_ran = False

            async def client_ready(self):
                self.ready_ran = True

        failing_settings = FailingSettings()
        new_loader = loader_module.LoaderMod()
        new_loader._db = db
        new_loader._client = reg.client
        new_loader.allmodules = reg
        new_loader.__origin__ = "<core heroku.modules.loader>"
        after_mod = AfterLoaderCore()
        self.addAsyncCleanup(reg._shutdown_module, new_loader, "cleanup")

        for m in (failing_settings, new_loader, after_mod):
            m.allmodules = reg
            m.internal_init()

        reg.modules = [old_loader]

        async def fake_register_all(no_external=False):
            reg.modules.extend([failing_settings, new_loader, after_mod])
            return [failing_settings, new_loader, after_mod]

        reg.register_all = AsyncMock(side_effect=fake_register_all)

        with (
            patch.object(loader_module.logger, "exception"),
            patch.object(loader_module, "RemoteStorage", return_value=SimpleNamespace()),
        ):
            count = await asyncio.wait_for(old_loader.reload_core(), timeout=2.0)

        self.assertEqual(count, 2)
        self.assertTrue(after_mod.ready_ran)
        self.assertEqual(reg.aliases.get("p"), "ping")
        self.assertTrue(new_loader.fully_loaded)
        self.assertEqual(old_loader.__origin__, "<core>")


if __name__ == "__main__":
    unittest.main()
