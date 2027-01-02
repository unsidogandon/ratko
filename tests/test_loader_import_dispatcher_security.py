"""Regression tests for Batch 3 fixes:
1. patched_import relative-import preservation and exact package boundaries.
2. Boot # requires: handling without appending raw import names to explicit specs.
3. Module.import_lib(): Library base exclusion, venv detection, mixed version comparison,
   and 2-part / flexible whitespace # scope: heroku_min.
4. Dispatcher/loader fixes: reaction-edit LRU recency check, disabled_watchers safe names,
   _rebuild_alias_index over shadowed commands, per-chat ratelimit accumulation, and
   command-conflict picker owner authorization in channels/anonymous-admin posts.
5. SecurityManager & HerokuSecurityMod: multi-char prefix extraction, check_tsec module
   rule matching by class name & mod.name, and timed sgroup expiry/pruning/display.
"""

import asyncio
import collections
from datetime import datetime, timedelta, timezone
import functools
import importlib.machinery
import os
import sys
import time
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, Mock, patch

from herokutl.tl.types import Message, PeerChannel

# inline.core participates in a pre-existing import cycle that is only
# resolved when heroku.main is imported first (as the entry point does)
import heroku.main  # noqa: F401
from heroku import loader as core_loader
from heroku import main as main_mod
from heroku import security, version
from heroku.dispatcher import CommandDispatcher
from heroku.modules.heroku_security import HerokuSecurityMod
from heroku.modules.heroku_settings import HerokuSettingsMod
from heroku.security import SecurityGroup, SecurityManager
from heroku.types import Library, Module, StringLoader


class _FakeDB(dict):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.set_calls = []

    def get(self, owner, key, default=None):
        return super().get(owner, {}).get(key, default)

    def get_nocopy(self, owner, key, default=None):
        return self.get(owner, key, default)

    def set(self, owner, key, value):
        self.set_calls.append((owner, key, value))
        self.setdefault(owner, {})[key] = value
        return True

    def pointer(self, owner, key, default=None, item_type=None):
        section = self.setdefault(owner, {})
        if key not in section:
            section[key] = {} if default is None else default
        return section[key]


def _make_modules_registry(db=None, tg_id=77):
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
        getkey=lambda k: k,
        db=reg._db,
        raw_data={},
        load_module_translations=AsyncMock(return_value={}),
    )
    reg.client = SimpleNamespace(
        tg_id=tg_id,
        dispatcher=SimpleNamespace(raw_handlers=[]),
        list_event_handlers=lambda: [],
    )
    reg.inline = SimpleNamespace(
        _reset_reverse_lookup_cache=Mock(),
        register_bot_update_handler=Mock(),
        unregister_bot_update_handler=Mock(),
        form=AsyncMock(),
    )
    reg.register_inline_stuff = Mock()
    reg.register_watchers = Mock()
    reg.register_raw_handlers = Mock()
    reg.register_bot_update_handlers = Mock()
    reg.unregister_watchers = Mock()
    reg.unregister_raw_handlers = Mock()
    reg.unregister_bot_update_handlers = Mock()
    reg.unregister_inline_stuff = Mock()
    reg.unregister_event_handlers = Mock()
    return reg


class PatchedImportTest(unittest.TestCase):
    def test_rewrites_exact_packages_and_submodules_only(self):
        calls = []

        def fake_native(name, *args, **kwargs):
            calls.append((name, args, kwargs))
            return f"imported:{name}"

        with patch.object(core_loader, "native_import", side_effect=fake_native):
            expected_rewrites = [
                ("telethon", "herokutl"),
                ("telethon.tl", "herokutl.tl"),
                ("telethon.tl.types", "herokutl.tl.types"),
                ("hikkatl", "herokutl"),
                ("hikkatl.errors", "herokutl.errors"),
                ("hikka", "heroku"),
                ("hikka.utils", "heroku.utils"),
            ]
            for src, dst in expected_rewrites:
                with self.subTest(rewrite=src):
                    calls.clear()
                    res = core_loader.patched_import(src)
                    self.assertEqual(res, f"imported:{dst}")
                    self.assertEqual(calls[0][0], dst)

            unchanged_packages = [
                "telethon_secret_chat",
                "telethon_tgcrypto",
                "hikkatl_extra",
                "hikka_api",
                "hikkalls",
                "json",
            ]
            for pkg in unchanged_packages:
                with self.subTest(unchanged=pkg):
                    calls.clear()
                    res = core_loader.patched_import(pkg)
                    self.assertEqual(res, f"imported:{pkg}")
                    self.assertEqual(calls[0][0], pkg)

    def test_relative_imports_are_never_rewritten(self):
        calls = []

        def fake_native(name, *args, **kwargs):
            calls.append((name, args, kwargs))
            return f"imported:{name}"

        with patch.object(core_loader, "native_import", side_effect=fake_native):
            # Positional level=1 (from .telethon import X)
            core_loader.patched_import("telethon", {}, {}, ("X",), 1)
            self.assertEqual(calls[-1][0], "telethon")
            self.assertEqual(calls[-1][1][3], 1)

            # Positional level=2 (from ..hikka.utils import Y)
            core_loader.patched_import("hikka.utils", {}, {}, ("Y",), 2)
            self.assertEqual(calls[-1][0], "hikka.utils")
            self.assertEqual(calls[-1][1][3], 2)

            # Keyword level=1
            core_loader.patched_import("hikkatl.errors", level=1)
            self.assertEqual(calls[-1][0], "hikkatl.errors")
            self.assertEqual(calls[-1][2]["level"], 1)

            # Keyword level=0 STILL rewrites
            core_loader.patched_import("telethon.tl", level=0)
            self.assertEqual(calls[-1][0], "herokutl.tl")


class BootRequiresImportTest(unittest.IsolatedAsyncioTestCase):
    def _cleanup_mod(self, mod_name):
        sys.modules.pop(mod_name, None)

    async def test_explicit_requires_pyyaml_does_not_append_raw_yaml(self):
        reg = _make_modules_registry()
        pip_calls = []

        mod_name = "heroku.modules._test_boot_pyyaml_batch3"
        self.addCleanup(self._cleanup_mod, mod_name)
        src = (
            "# requires: pyyaml\n"
            "import builtins\n"
            "if not getattr(builtins, '_ratko_b3_yaml_ready', False):\n"
            "    raise ModuleNotFoundError(\"No module named 'yaml'\", name='yaml')\n"
            "from heroku import loader\n"
            "class BootYamlMod(loader.Module):\n"
            "    strings = {'name': 'BootYaml'}\n"
        )

        async def fake_install_and_flag(reqs, *, force=False):
            pip_calls.append((list(reqs), force))
            __import__("builtins")._ratko_b3_yaml_ready = True
            return True

        reg.lookup = lambda name: SimpleNamespace(
            install_requirements=fake_install_and_flag
        )
        try:
            spec = importlib.machinery.ModuleSpec(
                mod_name, StringLoader(src, "<file>")
            )
            mod = await reg.register_module(spec, mod_name, "<file>")
        finally:
            if hasattr(__import__("builtins"), "_ratko_b3_yaml_ready"):
                delattr(__import__("builtins"), "_ratko_b3_yaml_ready")

        self.assertIsNotNone(mod)
        self.assertEqual(mod.__class__.__name__, "BootYamlMod")
        self.assertEqual(pip_calls, [(["pyyaml"], True)])
        self.assertNotIn("yaml", pip_calls[0][0])

    async def test_explicit_requires_does_not_retry_aliased_package_if_still_missing(self):
        reg = _make_modules_registry()
        pip_calls = []

        async def fake_install(reqs, *, force=False):
            pip_calls.append((list(reqs), force))
            return True

        reg.lookup = lambda name: SimpleNamespace(install_requirements=fake_install)
        mod_name = "heroku.modules._test_boot_cv2_still_missing_batch3"
        self.addCleanup(self._cleanup_mod, mod_name)
        src = (
            "# requires: opencv-python\n"
            "raise ModuleNotFoundError(\"No module named 'cv2'\", name='cv2')\n"
        )
        spec = importlib.machinery.ModuleSpec(mod_name, StringLoader(src, "<file>"))
        with self.assertRaises(ModuleNotFoundError):
            await reg.register_module(spec, mod_name, "<file>")

        # Only installed explicit # requires:, never passed raw "cv2" and never looped
        self.assertEqual(pip_calls, [(["opencv-python"], True)])

    async def test_explicit_requires_then_undeclared_second_import_falls_back(self):
        reg = _make_modules_registry()
        pip_calls = []

        async def fake_install(reqs, *, force=False):
            pip_calls.append((list(reqs), force))
            b = __import__("builtins")
            if "pyyaml" in reqs:
                b._ratko_b3_step1 = True
            if "extra_undeclared_dep" in reqs:
                b._ratko_b3_step2 = True
            return True

        reg.lookup = lambda name: SimpleNamespace(install_requirements=fake_install)
        mod_name = "heroku.modules._test_boot_two_step_batch3"
        self.addCleanup(self._cleanup_mod, mod_name)
        src = (
            "# requires: pyyaml\n"
            "import builtins\n"
            "if not getattr(builtins, '_ratko_b3_step1', False):\n"
            "    raise ModuleNotFoundError(\"No module named 'yaml'\", name='yaml')\n"
            "if not getattr(builtins, '_ratko_b3_step2', False):\n"
            "    raise ModuleNotFoundError(\"No module named 'extra_undeclared_dep'\", name='extra_undeclared_dep')\n"
            "from heroku import loader\n"
            "class BootTwoStepMod(loader.Module):\n"
            "    strings = {'name': 'BootTwoStep'}\n"
        )
        try:
            spec = importlib.machinery.ModuleSpec(
                mod_name, StringLoader(src, "<file>")
            )
            mod = await reg.register_module(spec, mod_name, "<file>")
        finally:
            b = __import__("builtins")
            for attr in ("_ratko_b3_step1", "_ratko_b3_step2"):
                if hasattr(b, attr):
                    delattr(b, attr)

        self.assertIsNotNone(mod)
        self.assertEqual(
            pip_calls,
            [(["pyyaml"], True), (["extra_undeclared_dep"], True)],
        )

    async def test_undeclared_import_without_requires_installs_via_resolve_missing_requirement(self):
        reg = _make_modules_registry()
        pip_calls = []

        async def fake_install(reqs, *, force=False):
            pip_calls.append((list(reqs), force))
            __import__("builtins")._ratko_b3_undecl_ready = True
            return True

        reg.lookup = lambda name: SimpleNamespace(install_requirements=fake_install)
        mod_name = "heroku.modules._test_boot_undecl_batch3"
        self.addCleanup(self._cleanup_mod, mod_name)
        src = (
            "import builtins\n"
            "if not getattr(builtins, '_ratko_b3_undecl_ready', False):\n"
            "    raise ModuleNotFoundError(\"No module named 'some_undeclared_mod'\", name='some_undeclared_mod')\n"
            "from heroku import loader\n"
            "class BootUndeclaredMod(loader.Module):\n"
            "    strings = {'name': 'BootUndeclared'}\n"
        )
        try:
            spec = importlib.machinery.ModuleSpec(
                mod_name, StringLoader(src, "<file>")
            )
            mod = await reg.register_module(spec, mod_name, "<file>")
        finally:
            if hasattr(__import__("builtins"), "_ratko_b3_undecl_ready"):
                delattr(__import__("builtins"), "_ratko_b3_undecl_ready")

        self.assertIsNotNone(mod)
        self.assertEqual(pip_calls, [(["some_undeclared_mod"], True)])

        # Alias mapping also works for common mismatched imports
        for raw, expected in (
            ("yaml", "PyYAML"),
            ("cv2", "opencv-python"),
            ("dateutil", "python-dateutil"),
            ("dotenv", "python-dotenv"),
            ("jwt", "PyJWT"),
            ("git", "GitPython"),
        ):
            self.assertEqual(
                core_loader.resolve_missing_requirement(
                    ModuleNotFoundError(f"No module named '{raw}'", name=raw)
                ),
                expected,
            )


class ImportLibFixesTest(unittest.IsolatedAsyncioTestCase):
    def _make_host_mod(self):
        reg = _make_modules_registry()
        host = Module()
        host.allmodules = reg
        host.internal_init()
        host.translator = reg.translator
        return host, reg

    def _lib_mod_name(self, url):
        return f"heroku.libraries.{url.replace('%', '%%').replace('.', '%d')}"

    async def test_import_lib_excludes_imported_library_base_class(self):
        host, reg = self._make_host_mod()
        url = "https://example.com/direct_library_import.py"
        self.addCleanup(sys.modules.pop, self._lib_mod_name(url), None)
        code = (
            "from heroku.loader import Library\n"
            "class DirectImportLib(Library):\n"
            "    developer = '@tester'\n"
            "    version = (1, 0, 0)\n"
        )
        with patch("heroku.types.fetch_text", return_value=code):
            lib = await host.import_lib(url)

        self.assertIsInstance(lib, Library)
        self.assertEqual(lib.__class__.__name__, "DirectImportLib")
        self.assertIn(lib, reg.libraries)

    async def test_import_lib_venv_detection_omits_user_flag_without_virtual_env_var(self):
        host, _ = self._make_host_mod()
        url = "https://example.com/venv_dep_lib.py"
        self.addCleanup(sys.modules.pop, self._lib_mod_name(url), None)
        code = (
            "# requires: demo-venv-pkg\n"
            "import _ratko_missing_venv_lib_pkg\n"
            "from heroku.loader import Library\n"
            "class VenvDepLib(Library):\n"
            "    pass\n"
        )
        pip_cmds = []

        async def fake_spawn(*cmd, **kwargs):
            pip_cmds.append(cmd)
            return SimpleNamespace(wait=AsyncMock(return_value=1))

        clean_env = {k: v for k, v in os.environ.items() if k != "VIRTUAL_ENV"}
        # 1. Inside unactivated venv (sys.prefix != sys.base_prefix, no VIRTUAL_ENV) -> NO --user
        with (
            patch.dict(os.environ, clean_env, clear=True),
            patch.object(core_loader, "USER_INSTALL", True),
            patch("heroku.types.sys.prefix", "/opt/app/.venv"),
            patch("heroku.types.sys.base_prefix", "/usr"),
            patch("heroku.types.fetch_text", return_value=code),
            patch("heroku.types.asyncio.create_subprocess_exec", side_effect=fake_spawn),
            patch("heroku.utils.ensure_child_watcher"),
        ):
            with self.assertRaises(ModuleNotFoundError):
                await host.import_lib(url)
        self.assertEqual(len(pip_cmds), 1)
        self.assertNotIn("--user", pip_cmds[0])

        # 2. Outside venv (sys.prefix == sys.base_prefix, no VIRTUAL_ENV) -> HAS --user
        pip_cmds.clear()
        with (
            patch.dict(os.environ, clean_env, clear=True),
            patch.object(core_loader, "USER_INSTALL", True),
            patch("heroku.types.sys.prefix", "/usr"),
            patch("heroku.types.sys.base_prefix", "/usr"),
            patch("heroku.types.fetch_text", return_value=code),
            patch("heroku.types.asyncio.create_subprocess_exec", side_effect=fake_spawn),
            patch("heroku.utils.ensure_child_watcher"),
        ):
            with self.assertRaises(ModuleNotFoundError):
                await host.import_lib(url)
        self.assertEqual(len(pip_cmds), 1)
        self.assertIn("--user", pip_cmds[0])

    async def test_import_lib_mixed_version_comparisons_do_not_crash(self):
        host, reg = self._make_host_mod()

        # 1. Existing unversioned lib upgraded by versioned lib (no AttributeError)
        url1 = "https://example.com/ver_mix_1.py"
        url2 = "https://example.com/ver_mix_2.py"
        url3 = "https://example.com/ver_mix_3.py"
        url4 = "https://example.com/ver_mix_4.py"
        for u in (url1, url2, url3, url4):
            self.addCleanup(sys.modules.pop, self._lib_mod_name(u), None)

        code_unversioned = (
            "from heroku.loader import Library\n"
            "class MixedVerLib(Library):\n"
            "    tag = 'unversioned'\n"
        )
        code_v1 = (
            "from heroku.loader import Library\n"
            "class MixedVerLib(Library):\n"
            "    version = (1, 0, 0)\n"
            "    tag = 'v1'\n"
        )
        code_v1_str_tuple = (
            "from heroku.loader import Library\n"
            "class MixedVerLib(Library):\n"
            "    version = (1, 'beta')\n"
            "    tag = 'v1beta'\n"
        )
        code_v2 = (
            "from heroku.loader import Library\n"
            "class MixedVerLib(Library):\n"
            "    version = (2, 0, 0)\n"
            "    tag = 'v2'\n"
        )

        with patch("heroku.types.fetch_text", return_value=code_unversioned):
            lib_old = await host.import_lib(url1)
        self.assertEqual(lib_old.tag, "unversioned")

        # Versioned (1, 0, 0) replaces unversioned cleanly
        with patch("heroku.types.fetch_text", return_value=code_v1):
            lib_v1 = await host.import_lib(url2)
        self.assertEqual(lib_v1.tag, "v1")
        self.assertIsNot(lib_v1, lib_old)

        # Unversioned does NOT replace versioned (1, 0, 0) and does NOT crash
        with patch("heroku.types.fetch_text", return_value=code_unversioned):
            lib_reused = await host.import_lib(url1)
        self.assertIs(lib_reused, lib_v1)

        # Mixed tuple element types ((1, 0, 0) vs (1, 'beta')) do NOT raise TypeError
        with patch("heroku.types.fetch_text", return_value=code_v1_str_tuple):
            lib_beta = await host.import_lib(url3)
        self.assertEqual(lib_beta.__class__.__name__, "MixedVerLib")

        # Higher tuple version upgrades cleanly
        with patch("heroku.types.fetch_text", return_value=code_v2):
            lib_v2 = await host.import_lib(url4)
        self.assertEqual(lib_v2.tag, "v2")

    async def test_import_lib_heroku_min_supports_two_part_three_part_and_whitespace(self):
        host, _ = self._make_host_mod()

        # 2-part compatible, 3-part with flexible whitespace, and bare directive
        for idx, header in enumerate(
            (
                "# scope: heroku_min 1.7",
                "#   scope:   heroku_min\t1.7.0",
                "# scope: heroku_min",
            )
        ):
            url = f"https://example.com/minver_ok_{idx}.py"
            self.addCleanup(sys.modules.pop, self._lib_mod_name(url), None)
            code = (
                f"{header}\n"
                "from heroku.loader import Library\n"
                f"class MinVerOk{idx}Lib(Library):\n"
                "    pass\n"
            )
            with (
                patch.object(version, "__version__", (1, 7, 0)),
                patch("heroku.types.fetch_text", return_value=code),
            ):
                lib = await host.import_lib(url)
            self.assertEqual(lib.__class__.__name__, f"MinVerOk{idx}Lib")

        # 2-part incompatible version normalizes (99, 9) -> (99, 9, 0) and raises RuntimeError
        url_hi = "https://example.com/minver_too_high.py"
        self.addCleanup(sys.modules.pop, self._lib_mod_name(url_hi), None)
        code_hi = (
            "# scope: heroku_min 99.9\n"
            "from heroku.loader import Library\n"
            "class TooNewLib(Library):\n"
            "    pass\n"
        )
        with (
            patch.object(version, "__version__", (1, 7, 0)),
            patch("heroku.types.fetch_text", return_value=code_hi),
        ):
            with self.assertRaisesRegex(RuntimeError, r"99\.9\.0\+"):
                await host.import_lib(url_hi)


class ReactionEditAndDispatcherFixesTest(unittest.IsolatedAsyncioTestCase):
    def _make_reaction_dispatcher(self, keep_state=True):
        dispatcher = object.__new__(CommandDispatcher)
        dispatcher._message_states = collections.OrderedDict()
        dispatcher._modules = SimpleNamespace(
            lookup=lambda name: SimpleNamespace(
                config={"keep_message_state": keep_state}
            )
        )
        return dispatcher

    def test_is_reaction_update_distinguishes_fresh_edits_from_old_or_unedited(self):
        dispatcher = self._make_reaction_dispatcher()
        now_utc = datetime.now(timezone.utc)

        # 1. Fresh text edit (aware UTC, 2s ago) on uncached reacted-to message -> NOT reaction-only
        fresh_aware_msg = SimpleNamespace(
            chat_id=123, id=1, message=".ping", edit_date=now_utc - timedelta(seconds=2)
        )
        fresh_aware_ev = SimpleNamespace(
            message=fresh_aware_msg, reactions=True, edit_date=fresh_aware_msg.edit_date
        )
        self.assertFalse(dispatcher._is_reaction_update(fresh_aware_ev))

        # 2. Fresh text edit (naive UTC, 2s ago) on uncached reacted-to message -> NOT reaction-only
        fresh_naive_dt = (now_utc - timedelta(seconds=2)).replace(tzinfo=None)
        fresh_naive_msg = SimpleNamespace(
            chat_id=123, id=2, message=".ping", edit_date=fresh_naive_dt
        )
        fresh_naive_ev = SimpleNamespace(message=fresh_naive_msg, reactions=True)
        self.assertFalse(dispatcher._is_reaction_update(fresh_naive_ev))

        # 3. Old previously-edited message receiving reaction (60s old) -> IS reaction-only (ignored)
        old_msg = SimpleNamespace(
            chat_id=123, id=3, message=".ping", edit_date=now_utc - timedelta(seconds=60)
        )
        old_ev = SimpleNamespace(message=old_msg, reactions=True, edit_date=old_msg.edit_date)
        self.assertTrue(dispatcher._is_reaction_update(old_ev))

        # 4. Unedited message receiving reaction (edit_date=None) -> IS reaction-only (ignored)
        unedited_msg = SimpleNamespace(chat_id=123, id=4, message=".ping", edit_date=None)
        unedited_ev = SimpleNamespace(message=unedited_msg, reactions=True, edit_date=None)
        self.assertTrue(dispatcher._is_reaction_update(unedited_ev))

        # 5. Once state is remembered, another reaction within 10s with same text IS ignored
        dispatcher._remember_state(fresh_aware_msg)
        self.assertTrue(dispatcher._is_reaction_update(fresh_aware_ev))

    async def test_disabled_watchers_safe_names_in_dispatcher_and_settings(self):
        class EmptyStringsMod(Module):
            strings = {}
            name = "EmptyDisplay"

            async def watcher(self, message):
                pass

        class NoneStringsNamedMod(Module):
            strings = None
            name = "NoneDisplay"

            async def watcher(self, message):
                pass

        class NoneStringsUnnamedMod(Module):
            strings = None

            async def watcher(self, message):
                pass

        m_empty = EmptyStringsMod()
        m_none_named = NoneStringsNamedMod()
        m_none_unnamed = NoneStringsUnnamedMod()
        watchers = [m_empty.watcher, m_none_named.watcher, m_none_unnamed.watcher]

        db = _FakeDB(
            {
                main_mod.__name__: {
                    "disabled_watchers": {
                        "EmptyDisplay": ["*"],
                        "NoneStringsUnnamedMod": ["*"],
                    }
                }
            }
        )

        # 1. HerokuSettingsMod.get_watchers() handles empty/None strings without crashing
        settings_mod = object.__new__(HerokuSettingsMod)
        settings_mod._db = db
        settings_mod.allmodules = SimpleNamespace(watchers=watchers)
        names, disabled = settings_mod.get_watchers()
        self.assertEqual(
            names, ["EmptyDisplay", "NoneDisplay", "NoneStringsUnnamedMod"]
        )
        self.assertIn("EmptyDisplay", disabled)

        # 2. CommandDispatcher.handle_incoming skips disabled watchers cleanly without KeyError/TypeError
        dispatcher = object.__new__(CommandDispatcher)
        dispatcher._db = db
        dispatcher._modules = SimpleNamespace(watchers=watchers)
        dispatcher._handle_tags = AsyncMock(return_value=False)
        dispatcher._patch_message_emoji_methods = lambda msg: msg
        dispatcher.watcher_exc = lambda *a, **kw: None
        dispatched = []

        async def fake_future(func, msg, exc_handler):
            dispatched.append(func.__self__.__class__.__name__)

        dispatcher.future_dispatcher = fake_future

        msg = Message(id=1, peer_id=PeerChannel(12345), message="hello", out=False)
        await dispatcher.handle_incoming(SimpleNamespace(message=msg))
        await asyncio.sleep(0)
        # Only NoneStringsNamedMod is enabled; the two disabled ones were safely skipped
        self.assertEqual(dispatched, ["NoneStringsNamedMod"])

    def test_rebuild_alias_index_preserves_decorator_aliases_of_shadowed_commands(self):
        reg = _make_modules_registry()

        class FirstMod(Module):
            strings = {"name": "First"}
            __origin__ = "<file>"

            @core_loader.command(alias="fa")
            async def foo(self, message):
                return "first"

        class SecondMod(Module):
            strings = {"name": "Second"}
            __origin__ = "<file>"

            @core_loader.command(alias="fb")
            async def foo(self, message):
                return "second"

        class ThirdMod(Module):
            strings = {"name": "Third"}
            __origin__ = "<file>"

            @core_loader.command()
            async def foo(self, message):
                return "third"

        m1, m2, m3 = FirstMod(), SecondMod(), ThirdMod()
        reg.register_commands(m1)
        reg.register_commands(m2)
        reg.register_commands(m3)

        # self.commands["foo"] is shadowed by ThirdMod.foo (no alias),
        # yet both shadowed aliases "fa" and "fb" MUST still resolve strictly
        # to the handler(s) that declared them (never unaffiliated handlers)!
        self.assertIs(reg.commands["foo"].__self__, m3)
        self.assertEqual(reg.find_alias("fa"), "foo")
        self.assertEqual(reg.find_alias("fb"), "foo")
        txt, handlers = reg.dispatch_candidates("fa")
        self.assertEqual(txt, "foo")
        self.assertEqual(handlers, [m1.foo])
        self.assertEqual(reg.dispatch("fa"), ("foo", m1.foo))

        txt_b, handlers_b = reg.dispatch_candidates("fb")
        self.assertEqual(txt_b, "foo")
        self.assertEqual(handlers_b, [m2.foo])
        self.assertEqual(reg.dispatch("fb"), ("foo", m2.foo))

        # Direct command name still returns all conflicting handlers
        txt_direct, handlers_direct = reg.dispatch_candidates("foo")
        self.assertEqual(txt_direct, "foo")
        self.assertEqual(handlers_direct, [m1.foo, m2.foo, m3.foo])

        # Unloading FirstMod drops "fa" while keeping "fb"
        reg.unregister_commands(m1, "unload")
        self.assertIsNone(reg.find_alias("fa"))
        self.assertEqual(reg.dispatch_candidates("fa"), ("fa", []))
        self.assertEqual(reg.find_alias("fb"), "foo")
        self.assertEqual(reg.dispatch("fb"), ("foo", m2.foo))

    async def test_handle_ratelimit_accumulates_per_chat_counter(self):
        dispatcher = object.__new__(CommandDispatcher)
        dispatcher.security = SimpleNamespace(check=AsyncMock(return_value=False))
        dispatcher._ratelimit_storage_user = collections.defaultdict(int)
        dispatcher._ratelimit_storage_chat = collections.defaultdict(int)
        dispatcher._ratelimit_max_user = 1000
        dispatcher._ratelimit_max_chat = 6

        async def normal_cmd(message):
            pass

        with patch("heroku.dispatcher._decrement_ratelimit"):
            # Distinct users in the same chat accumulate per-chat counter
            msg1 = SimpleNamespace(chat_id=-1001, sender_id=101)
            msg2 = SimpleNamespace(chat_id=-1001, sender_id=102)
            msg3 = SimpleNamespace(chat_id=-1001, sender_id=103)
            msg4 = SimpleNamespace(chat_id=-1001, sender_id=104)

            self.assertTrue(await dispatcher._handle_ratelimit(msg1, normal_cmd))
            self.assertEqual(dispatcher._ratelimit_storage_chat[-1001], 2)

            self.assertTrue(await dispatcher._handle_ratelimit(msg2, normal_cmd))
            self.assertEqual(dispatcher._ratelimit_storage_chat[-1001], 4)

            self.assertTrue(await dispatcher._handle_ratelimit(msg3, normal_cmd))
            self.assertEqual(dispatcher._ratelimit_storage_chat[-1001], 6)

            # 4th call pushes chat counter to 8 > _ratelimit_max_chat (6) -> blocked!
            self.assertFalse(await dispatcher._handle_ratelimit(msg4, normal_cmd))
            self.assertEqual(dispatcher._ratelimit_storage_chat[-1001], 8)

            # Also accumulates when sender_id is None
            msg_anon = SimpleNamespace(chat_id=-1002, sender_id=None)
            self.assertTrue(await dispatcher._handle_ratelimit(msg_anon, normal_cmd))
            self.assertEqual(dispatcher._ratelimit_storage_chat[-1002], 2)
            self.assertTrue(await dispatcher._handle_ratelimit(msg_anon, normal_cmd))
            self.assertEqual(dispatcher._ratelimit_storage_chat[-1002], 4)

    async def test_conflict_picker_allows_owner_in_channel_and_anon_admin_and_denies_non_owner(self):
        dispatcher = object.__new__(CommandDispatcher)
        dispatcher._client = SimpleNamespace(tg_id=42)
        dispatcher.security = SimpleNamespace(owner=[42, 43])
        form_mock = AsyncMock(return_value=True)
        dispatcher._modules = SimpleNamespace(
            inline=SimpleNamespace(form=form_mock),
            translator=SimpleNamespace(getkey=lambda k: k.split(".")[-1]),
        )
        dispatcher.command_exc = AsyncMock()
        dispatcher.future_dispatcher = AsyncMock()

        class ModA(Module):
            strings = {"name": "ModA"}

            async def pingcmd(self, message):
                return "a"

        class ModB(Module):
            strings = {"name": "ModB"}

            async def pingcmd(self, message):
                return "b"

        ha, hb = ModA().pingcmd, ModB().pingcmd

        for label, sender_id, chat_id, is_private in (
            ("broadcast_channel_none_sender", None, -100999, False),
            ("anon_admin_negative_sender", -100999, -100999, False),
            ("channel_positive_equal_chat_id", 100999, 100999, False),
        ):
            with self.subTest(case=label):
                form_mock.reset_mock()
                msg = SimpleNamespace(id=77, chat_id=chat_id, is_private=is_private)
                event = SimpleNamespace(
                    sender_id=sender_id,
                    chat_id=chat_id,
                    is_private=is_private,
                    message=msg,
                )
                await dispatcher._choose_command(event, "ping", [ha, hb])
                form_mock.assert_awaited_once()
                kwargs = form_mock.await_args.kwargs
                self.assertEqual(kwargs["always_allow"], [42, 43])
                btn_args = kwargs["reply_markup"][0][0]["args"]
                _, chosen_handler, state = btn_args

                # Non-owner is denied
                non_owner_call = SimpleNamespace(
                    from_user=SimpleNamespace(id=999),
                    answer=AsyncMock(),
                    edit=AsyncMock(),
                    delete=AsyncMock(),
                )
                await dispatcher._run_chosen_command(
                    non_owner_call, event, chosen_handler, state
                )
                non_owner_call.answer.assert_awaited_once_with(
                    "denied", show_alert=True
                )
                self.assertFalse(state["used"])

                # Owner (42 or 43) is allowed!
                dispatcher._handle_command = AsyncMock(
                    return_value=(msg, ".", "ping", chosen_handler)
                )
                owner_call = SimpleNamespace(
                    from_user=SimpleNamespace(id=42),
                    answer=AsyncMock(),
                    edit=AsyncMock(),
                    delete=AsyncMock(),
                )
                with patch("heroku.dispatcher.asyncio.ensure_future") as mock_ef:
                    await dispatcher._run_chosen_command(
                        owner_call, event, chosen_handler, state
                    )
                    # Close unawaited coroutine argument cleanly
                    if mock_ef.call_args:
                        mock_ef.call_args.args[0].close()
                owner_call.answer.assert_not_awaited()
                owner_call.delete.assert_awaited_once()
                self.assertTrue(state["used"])

        # Normal PM with non-owner (sender_id == chat_id, is_private=True): ONLY sender 555 allowed
        form_mock.reset_mock()
        pm_msg = SimpleNamespace(id=88, chat_id=555, is_private=True)
        pm_event = SimpleNamespace(
            sender_id=555, chat_id=555, is_private=True, message=pm_msg
        )
        await dispatcher._choose_command(pm_event, "ping", [ha, hb])
        self.assertEqual(form_mock.await_args.kwargs["always_allow"], [555])


class SecurityManagerAndTsecFixesTest(unittest.IsolatedAsyncioTestCase):
    def _make_sec_env(self, *, prefix="!!", owner_id=42, mod_cls=None):
        db = _FakeDB(
            {
                main_mod.__name__: {"command_prefix": prefix},
                security.__name__: {"bounding_mask": security.ALL},
            }
        )
        if mod_cls is None:

            class PingToolMod(Module):
                strings = {"name": "Pinger"}

                async def pingcmd(self, message):
                    return "pong"

            mod_cls = PingToolMod

        mod_inst = mod_cls()
        mod_inst.name = "Pinger"
        handler = mod_inst.pingcmd
        loader_stub = SimpleNamespace(
            commands={"ping": handler},
            _command_handlers={"ping": [handler]},
            find_alias=lambda cmd, include_legacy=True: (
                "ping" if cmd and cmd.lower() == "p" else None
            ),
            get_prefix=lambda ent_id=None: prefix,
            get_prefixes=lambda: {prefix},
        )
        client = SimpleNamespace(
            tg_id=owner_id,
            loader=loader_stub,
            dispatcher=SimpleNamespace(),
        )
        sec = SecurityManager(client, db)
        client.dispatcher.security = sec
        return sec, db, client, mod_inst, handler

    async def test_multichar_prefix_matches_tsec_and_sgroup_command_rules(self):
        sec, db, client, _, handler = self._make_sec_env(prefix="!!")

        # 1. sgroup command rule with global multi-char prefix "!!"
        sec.apply_sgroups(
            {
                "testers": SecurityGroup(
                    "testers",
                    [500],
                    [{"rule_type": "command", "rule": "ping", "expires": 0}],
                )
            }
        )
        msg_sgroup = SimpleNamespace(
            sender_id=500,
            peer_id=500,
            chat_id=500,
            raw_text="!!ping arg1",
            out=False,
            is_channel=False,
            is_group=False,
            is_private=True,
        )
        self.assertTrue(await sec.check(msg_sgroup, handler))

        # With @username mention and alias
        msg_mention = SimpleNamespace(
            sender_id=500,
            peer_id=-100123,
            chat_id=-100123,
            raw_text="!!p@MyBot arg1",
            out=False,
            is_channel=False,
            is_group=True,
            is_private=False,
        )
        self.assertTrue(
            await sec.check(msg_mention, handler, usernames={"mybot"})
        )

        # Unrelated command is still denied
        msg_other = SimpleNamespace(
            sender_id=500,
            peer_id=500,
            chat_id=500,
            raw_text="!!other",
            out=False,
            is_channel=False,
            is_group=False,
            is_private=True,
        )
        self.assertFalse(await sec.check(msg_other, handler))

        # 2. tsec_user rule with personal multi-char prefix ">>"
        db.set(main_mod.__name__, "command_prefixes", {"600": ">>"})
        sec._tsec_user.append(
            {
                "target": 600,
                "rule_type": "command",
                "rule": "ping",
                "expires": 0,
                "entity_name": "User600",
                "entity_url": "",
            }
        )
        msg_personal = SimpleNamespace(
            sender_id=600,
            peer_id=600,
            chat_id=600,
            raw_text=">>ping",
            out=False,
            is_channel=False,
            is_group=False,
            is_private=True,
        )
        self.assertTrue(await sec.check(msg_personal, handler))

        # 3. Fallback to dispatcher.get_prefix() ONLY when DB prefix lookup is unavailable
        client.dispatcher.get_prefix = lambda uid=None: "::"
        msg_disp_prefix = SimpleNamespace(
            sender_id=600,
            peer_id=600,
            chat_id=600,
            raw_text="::ping",
            out=False,
            is_channel=False,
            is_group=False,
            is_private=True,
        )
        # While DB has user 600's prefix ">>", "::ping" does NOT match and is denied!
        self.assertFalse(await sec.check(msg_disp_prefix, handler))
        # When DB prefix lookup is unavailable, dispatcher.get_prefix() is used
        with patch.object(
            security.utils,
            "user_prefixes",
            side_effect=RuntimeError("db unavailable"),
        ):
            self.assertTrue(await sec.check(msg_disp_prefix, handler))

    async def test_extract_command_cross_user_prefix_isolation_and_non_matching_prefix(self):
        sec, db, client, _, handler = self._make_sec_env(prefix=".")

        class EvalMod(Module):
            strings = {"name": "EvalMod"}

            async def evalcmd(self, message):
                return "eval"

            async def echocmd(self, message):
                return "echo"

        eval_inst = EvalMod()
        eval_inst.name = "EvalMod"
        client.loader.commands["eval"] = eval_inst.evalcmd
        client.loader.commands["echo"] = eval_inst.echocmd
        client.loader.get_prefixes = lambda: {".", ".e", ".p", "!e", "!"}

        # 1. Co-owner 100 has personal prefix ".e", user 500 uses global "." and only
        #    has permission for "val". Co-owner's ".e" MUST NOT leak to user 500!
        sec._owner.append(100)
        db.set(main_mod.__name__, "command_prefixes", {"100": ".e"})
        sec._tsec_user.append(
            {
                "target": 500,
                "rule_type": "command",
                "rule": "val",
                "expires": 0,
                "entity_name": "User500",
                "entity_url": "",
            }
        )
        msg_escalate = SimpleNamespace(
            sender_id=500,
            peer_id=500,
            chat_id=500,
            raw_text=".eval 1+1",
            out=False,
            is_channel=False,
            is_group=False,
            is_private=True,
        )
        self.assertEqual(sec._extract_command(msg_escalate, user_id=500), "eval")
        self.assertFalse(await sec.check(msg_escalate, eval_inst.evalcmd))

        # 2. Global prefix is "!e", user 600 has personal prefix "!".
        #    Global "!e" MUST NOT leak to user 600 (no escalation on !eval, no false denial on !echo).
        db.set(main_mod.__name__, "command_prefix", "!e")
        db.set(main_mod.__name__, "command_prefixes", {"600": "!"})
        sec._tsec_user.extend(
            [
                {
                    "target": 600,
                    "rule_type": "command",
                    "rule": "val",
                    "expires": 0,
                    "entity_name": "User600",
                    "entity_url": "",
                },
                {
                    "target": 600,
                    "rule_type": "command",
                    "rule": "echo",
                    "expires": 0,
                    "entity_name": "User600",
                    "entity_url": "",
                },
            ]
        )
        msg_600_eval = SimpleNamespace(
            sender_id=600,
            peer_id=600,
            chat_id=600,
            raw_text="!eval 1+1",
            out=False,
            is_channel=False,
            is_group=False,
            is_private=True,
        )
        msg_600_echo = SimpleNamespace(
            sender_id=600,
            peer_id=600,
            chat_id=600,
            raw_text="!echo hi",
            out=False,
            is_channel=False,
            is_group=False,
            is_private=True,
        )
        self.assertEqual(sec._extract_command(msg_600_eval, user_id=600), "eval")
        self.assertFalse(await sec.check(msg_600_eval, eval_inst.evalcmd))
        self.assertEqual(sec._extract_command(msg_600_echo, user_id=600), "echo")
        self.assertTrue(await sec.check(msg_600_echo, eval_inst.echocmd))

        # 3. Non-matching prefix returns "" instead of slicing raw_text[1:]
        db.set(main_mod.__name__, "command_prefix", "!!")
        db.set(main_mod.__name__, "command_prefixes", {})
        sec._tsec_user.append(
            {
                "target": 700,
                "rule_type": "command",
                "rule": "ping",
                "expires": 0,
                "entity_name": "User700",
                "entity_url": "",
            }
        )
        msg_wrong_prefix = SimpleNamespace(
            sender_id=700,
            peer_id=700,
            chat_id=700,
            raw_text="!ping",
            out=False,
            is_channel=False,
            is_group=False,
            is_private=True,
        )
        self.assertEqual(sec._extract_command(msg_wrong_prefix, user_id=700), "")
        self.assertFalse(await sec.check(msg_wrong_prefix, handler))

        # 4. Only when NO prefix list can be resolved at all does it fall back to raw_text[1:]
        bare_client = SimpleNamespace(tg_id=42)
        bare_sec = object.__new__(SecurityManager)
        bare_sec._db = None
        bare_sec._client = bare_client
        self.assertEqual(
            bare_sec._extract_command(msg_wrong_prefix, user_id=700), "ping"
        )

    async def test_alias_precedence_matches_dispatch_candidates_in_check_and_check_tsec(self):
        db = _FakeDB(
            {
                main_mod.__name__: {"command_prefix": "."},
                security.__name__: {"bounding_mask": security.ALL},
            }
        )
        reg = _make_modules_registry(db=db, tg_id=42)

        class PingMod(Module):
            strings = {"name": "PingMod"}
            __origin__ = "<file>"

            @core_loader.command(aliases=["eval", "x"])
            async def ping(self, message):
                return "pong"

        class EvalMod(Module):
            strings = {"name": "EvalMod"}
            __origin__ = "<file>"

            @core_loader.command()
            async def eval(self, message):
                return "eval"

        ping_mod = PingMod()
        ping_mod.name = "PingMod"
        eval_mod = EvalMod()
        eval_mod.name = "EvalMod"
        reg.register_commands(ping_mod)
        reg.register_commands(eval_mod)
        # User alias "eval" -> "ping" AND user alias "x" -> "eval"
        reg.aliases["eval"] = "ping"
        reg.aliases["x"] = "eval"

        client = SimpleNamespace(tg_id=42, loader=reg, dispatcher=SimpleNamespace())
        sec = SecurityManager(client, db)
        # User 500 ONLY has permission for "ping" (NOT "eval")
        sec._tsec_user.append(
            {
                "target": 500,
                "rule_type": "command",
                "rule": "ping",
                "expires": 0,
                "entity_name": "User500",
                "entity_url": "",
            }
        )

        # 1. Direct command "eval" wins over BOTH user alias "eval -> ping" and
        #    decorator alias "eval -> ping" in dispatch_candidates, check_tsec, AND check!
        self.assertEqual(reg.dispatch_candidates("eval"), ("eval", [eval_mod.eval]))
        self.assertFalse(sec.check_tsec(500, "eval"))
        msg_eval = SimpleNamespace(
            sender_id=500,
            peer_id=500,
            chat_id=500,
            raw_text=".eval 1+1",
            out=False,
            is_channel=False,
            is_group=False,
            is_private=True,
        )
        self.assertFalse(await sec.check(msg_eval, eval_mod.eval))

        # 2. User alias "x -> eval" takes precedence over decorator alias "x -> ping"
        self.assertEqual(reg.dispatch_candidates("x"), ("eval", [eval_mod.eval]))
        self.assertFalse(sec.check_tsec(500, "x"))
        msg_x = SimpleNamespace(
            sender_id=500,
            peer_id=500,
            chat_id=500,
            raw_text=".x 1+1",
            out=False,
            is_channel=False,
            is_group=False,
            is_private=True,
        )
        self.assertFalse(await sec.check(msg_x, eval_mod.eval))

        # User 501 with permission for "eval" IS allowed for ".x" (user alias -> eval)
        sec._tsec_user.append(
            {
                "target": 501,
                "rule_type": "command",
                "rule": "eval",
                "expires": 0,
                "entity_name": "User501",
                "entity_url": "",
            }
        )
        self.assertTrue(sec.check_tsec(501, "x"))
        msg_x_501 = SimpleNamespace(
            sender_id=501,
            peer_id=501,
            chat_id=501,
            raw_text=".x 1+1",
            out=False,
            is_channel=False,
            is_group=False,
            is_private=True,
        )
        self.assertTrue(await sec.check(msg_x_501, eval_mod.eval))

    async def test_check_tsec_inline_supports_sgroups_module_rules_expiry_and_returns_bool(self):
        sec, _, client, mod_inst, _ = self._make_sec_env(prefix=".")

        async def my_inline(query):
            return "ok"

        mod_inst.my_inline = my_inline.__get__(mod_inst, type(mod_inst))
        client.loader.inline_handlers = {"myinl": mod_inst.my_inline}
        now = time.time()

        # Empty/falsy command returns strict bool False (never "" or None)
        res_empty = sec._check_tsec_inline(500, "")
        res_none = sec._check_tsec_inline(500, None)
        self.assertIs(res_empty, False)
        self.assertIs(res_none, False)

        # sgroup inline rule (case-insensitive) + expired inline rule + module rule
        sec.apply_sgroups(
            {
                "inl_group": SecurityGroup(
                    "inl_group",
                    [801],
                    [{"rule_type": "inline", "rule": "MyInl", "expires": 0}],
                ),
                "mod_group": SecurityGroup(
                    "mod_group",
                    [802],
                    [{"rule_type": "module", "rule": "pinger", "expires": 0}],
                ),
                "exp_group": SecurityGroup(
                    "exp_group",
                    [803],
                    [
                        {
                            "rule_type": "inline",
                            "rule": "myinl",
                            "expires": int(now - 5),
                        }
                    ],
                ),
            }
        )
        sec._tsec_user.extend(
            [
                {
                    "target": 804,
                    "rule_type": "module",
                    "rule": "PingToolMod",
                    "expires": 0,
                    "entity_name": "U804",
                    "entity_url": "",
                },
                {
                    "target": 805,
                    "rule_type": "inline",
                    "rule": "MYINL",
                    "expires": int(now + 120),
                    "entity_name": "U805",
                    "entity_url": "",
                },
                {
                    "target": 806,
                    "rule_type": "inline",
                    "rule": "myinl",
                    "expires": int(now - 5),
                    "entity_name": "U806",
                    "entity_url": "",
                },
            ]
        )

        # sgroup inline rule
        self.assertIs(sec._check_tsec_inline(801, "myinl", func=mod_inst.my_inline), True)
        self.assertTrue(
            await sec.check(None, mod_inst.my_inline, user_id=801, inline_cmd="myinl")
        )
        # sgroup module rule (via func passed from check())
        self.assertTrue(
            await sec.check(None, mod_inst.my_inline, user_id=802, inline_cmd="myinl")
        )
        # Expired sgroup inline rule -> denied
        self.assertFalse(
            await sec.check(None, mod_inst.my_inline, user_id=803, inline_cmd="myinl")
        )
        # tsec_user module rule
        self.assertTrue(
            await sec.check(None, mod_inst.my_inline, user_id=804, inline_cmd="myinl")
        )
        # tsec_user case-insensitive inline rule
        self.assertTrue(
            await sec.check(None, mod_inst.my_inline, user_id=805, inline_cmd="myinl")
        )
        # Expired tsec_user inline rule -> denied
        self.assertFalse(
            await sec.check(None, mod_inst.my_inline, user_id=806, inline_cmd="myinl")
        )

    async def test_non_numeric_and_corrupt_expires_fail_closed_without_crashing(self):
        sec, db, client, _, handler = self._make_sec_env(prefix=".")
        now = time.time()

        # Direct unit checks for _is_rule_expired
        for perm_val in (None, 0, 0.0, False):
            self.assertFalse(SecurityManager._is_rule_expired({"expires": perm_val}, now))
        self.assertFalse(SecurityManager._is_rule_expired({}, now))
        for corrupt_val in ("bad", "9999999999", True, float("nan"), float("inf"), float("-inf")):
            self.assertTrue(SecurityManager._is_rule_expired({"expires": corrupt_val}, now))

        corrupt_rules = [
            {"target": "vip", "rule_type": "command", "rule": "bad_str", "expires": "bad", "entity_name": "vip", "entity_url": ""},
            {"target": "vip", "rule_type": "command", "rule": "bad_bool", "expires": True, "entity_name": "vip", "entity_url": ""},
            {"target": "vip", "rule_type": "command", "rule": "bad_nan", "expires": float("nan"), "entity_name": "vip", "entity_url": ""},
        ]
        perm_rules = [
            {"target": "vip", "rule_type": "command", "rule": "perm_none", "expires": None, "entity_name": "vip", "entity_url": ""},
            {"target": "vip", "rule_type": "command", "rule": "perm_false", "expires": False, "entity_name": "vip", "entity_url": ""},
            {"target": "vip", "rule_type": "command", "rule": "perm_zero", "expires": 0, "entity_name": "vip", "entity_url": ""},
            {"target": "vip", "rule_type": "command", "rule": "perm_missing", "entity_name": "vip", "entity_url": ""},
        ]

        group = SecurityGroup("vip", [900], list(corrupt_rules) + list(perm_rules))
        sec.apply_sgroups({"vip": group})
        sec._tsec_user.append(
            {
                "target": 901,
                "rule_type": "command",
                "rule": "ping",
                "expires": "bad",
                "entity_name": "U901",
                "entity_url": "",
            }
        )

        # Corrupt rules fail closed in check_tsec and check BEFORE _reload_rights runs
        self.assertFalse(sec.check_tsec(900, "bad_str"))
        self.assertFalse(sec.check_tsec(900, "bad_bool"))
        self.assertFalse(sec.check_tsec(900, "bad_nan"))
        self.assertFalse(sec.check_tsec(901, "ping"))
        # Permanent variants stay allowed
        self.assertTrue(sec.check_tsec(900, "perm_none"))
        self.assertTrue(sec.check_tsec(900, "perm_false"))
        self.assertTrue(sec.check_tsec(900, "perm_zero"))
        self.assertTrue(sec.check_tsec(900, "perm_missing"))

        # _reload_rights prunes all corrupt rules without crashing and preserves permanent rules
        sec._reload_rights(force=True)
        self.assertEqual(
            [r["rule"] for r in group.permissions],
            ["perm_none", "perm_false", "perm_zero", "perm_missing"],
        )
        self.assertEqual(sec._tsec_user, [])
        self.assertIsNotNone(db.get("HerokuSecurityMod", "sgroups"))

        # HerokuSecurityMod formatting & commands (.tsec, .sgroup, .sgroups) survive corrupt expires
        sec_mod = object.__new__(HerokuSecurityMod)
        sec_mod._client = client
        sec_mod._sgroups = {
            "vip": SecurityGroup("vip", [], list(corrupt_rules) + list(perm_rules))
        }
        sec_mod.strings = {
            "rules": "RULES:\n{}",
            "sgroups_list": "SGROUPS:\n{}",
            "sgroup_li": "{}:{}:{}",
            "sgroup_info": "INFO:{}:{}:{}",
            "no_users": "no_users",
            "permissions_list": "PERMS:\n{}",
            "no_permissions": "no_perms",
            "until": "until",
            "forever": "forever",
            "for": "for",
            "command": "command",
            "module": "module",
            "inline": "inline",
            "day": "day",
            "days": "days",
            "hour": "hour",
            "hours": "hours",
            "minute": "minute",
            "minutes": "minutes",
            "second": "second",
            "seconds": "seconds",
        }

        # Direct _format_rule_expiry checks
        self.assertEqual(sec_mod._format_rule_expiry({"expires": "bad"}, now), "0 seconds")
        self.assertEqual(sec_mod._format_rule_expiry({"expires": True}, now), "0 seconds")
        self.assertEqual(sec_mod._format_rule_expiry({"expires": float("nan")}, now), "0 seconds")
        self.assertEqual(sec_mod._format_rule_expiry({"expires": None}, now), "forever")
        self.assertEqual(sec_mod._format_rule_expiry({"expires": False}, now), "forever")
        self.assertEqual(sec_mod._format_rule_expiry({"expires": 0}, now), "forever")

        answers = []

        async def fake_answer(m, text, **kwargs):
            answers.append(text)

        with patch("heroku.modules.heroku_security.utils.answer", side_effect=fake_answer):
            await sec_mod.tsec(SimpleNamespace(message=".tsec"))
            await sec_mod.sgroups(SimpleNamespace(message=".sgroups"))
            await sec_mod.sgroup(SimpleNamespace(message=".sgroup vip"))

        self.assertEqual(len(answers), 3)
        # .tsec filters out corrupt rules and renders permanent ones
        self.assertNotIn("bad_str", answers[0])
        self.assertNotIn("bad_bool", answers[0])
        self.assertNotIn("bad_nan", answers[0])
        self.assertIn("perm_missing", answers[0])
        # .sgroups counts only the 4 valid active permissions
        self.assertIn("vip:0:4", answers[1])
        # .sgroup renders missing/None/0/False expires as "forever" without KeyError/TypeError
        self.assertNotIn("bad_str", answers[2])
        self.assertIn("perm_missing", answers[2])

    async def test_security_check_and_get_flags_unwrap_functools_partial(self):
        sec, db, _, _, handler = self._make_sec_env(prefix=".")
        sec.apply_sgroups(
            {
                "testers": SecurityGroup(
                    "testers",
                    [500],
                    [{"rule_type": "command", "rule": "ping", "expires": 0}],
                )
            }
        )
        partial_handler = functools.partial(handler)
        # get_flags unwraps partial cleanly and honors DB masks
        mask_key = f"{handler.__module__}.{handler.__name__}"
        db.set(security.__name__, "masks", {mask_key: security.OWNER | security.PM})
        self.assertEqual(sec.get_flags(partial_handler), security.OWNER | security.PM)

        msg = SimpleNamespace(
            sender_id=500,
            peer_id=500,
            chat_id=500,
            raw_text=".ping",
            out=False,
            is_channel=False,
            is_group=False,
            is_private=True,
        )
        self.assertTrue(await sec.check(msg, partial_handler))

    async def test_check_tsec_module_rule_matches_class_name_and_mod_name_case_insensitively(self):
        sec, _, _, _, handler = self._make_sec_env(prefix=".")

        # sgroup module rule matching class name case-insensitively
        sec.apply_sgroups(
            {
                "cls_group": SecurityGroup(
                    "cls_group",
                    [701],
                    [{"rule_type": "module", "rule": "pingtoolmod", "expires": 0}],
                ),
                "name_group": SecurityGroup(
                    "name_group",
                    [702],
                    [{"rule_type": "module", "rule": "PINGER", "expires": 0}],
                ),
                "wrong_group": SecurityGroup(
                    "wrong_group",
                    [703],
                    [{"rule_type": "module", "rule": "ping", "expires": 0}],
                ),
            }
        )

        # User 701: class name match (both command name and alias)
        self.assertTrue(sec.check_tsec(701, "ping"))
        self.assertTrue(sec.check_tsec(701, "p"))
        # User 702: mod.name match
        self.assertTrue(sec.check_tsec(702, "ping"))
        # User 703: rule="ping" is NOT the module name/class -> MUST be False!
        self.assertFalse(sec.check_tsec(703, "ping"))
        # Explicit func argument (including partial and Mock safety) also works
        self.assertTrue(sec.check_tsec(702, "anycmd", func=handler))
        self.assertTrue(
            sec.check_tsec(702, "anycmd", func=functools.partial(handler))
        )
        self.assertEqual(SecurityManager._handler_module_names(Mock()), set())

        # Same check via SecurityManager.check()
        msg_702 = SimpleNamespace(
            sender_id=702,
            peer_id=702,
            chat_id=702,
            raw_text=".ping",
            out=False,
            is_channel=False,
            is_group=False,
            is_private=True,
        )
        self.assertTrue(await sec.check(msg_702, handler))

    async def test_timed_sgroup_rule_lifecycle_pruning_and_tsec_display(self):
        sec, db, client, _, handler = self._make_sec_env(prefix=".")
        now = time.time()

        active_rule = {
            "target": "vip",
            "rule_type": "command",
            "rule": "ping",
            "expires": int(now + 300),
            "entity_name": "vip",
            "entity_url": "",
        }
        expiring_soon_rule = {
            "target": "vip",
            "rule_type": "command",
            "rule": "soon",
            "expires": now + 0.4,
            "entity_name": "vip",
            "entity_url": "",
        }
        perm_rule = {
            "target": "vip",
            "rule_type": "command",
            "rule": "permcmd",
            "expires": 0,
            "entity_name": "vip",
            "entity_url": "",
        }

        group = SecurityGroup("vip", [800], [active_rule])
        sec.apply_sgroups({"vip": group})

        msg_800 = SimpleNamespace(
            sender_id=800,
            peer_id=800,
            chat_id=800,
            raw_text=".ping",
            out=False,
            is_channel=False,
            is_group=False,
            is_private=True,
        )

        # 1. Before expiry: allowed by check_tsec and check
        self.assertTrue(sec.check_tsec(800, "ping"))
        self.assertTrue(await sec.check(msg_800, handler))

        # 2. Expire the rule WITHOUT waiting for _reload_rights throttle window
        active_rule["expires"] = int(now - 10)
        sec._rights_last_reload = time.monotonic()  # force _reload_rights() to throttle-skip!

        # Immediately denied live by BOTH check_tsec() and check()!
        self.assertFalse(sec.check_tsec(800, "ping"))
        self.assertFalse(await sec.check(msg_800, handler))
        # Rule is still in list prior to forced _reload_rights()
        self.assertEqual(len(group.permissions), 1)

        # 3. _reload_rights(force=True) prunes expired rule and persists cleaned sgroups to DB
        group.permissions.extend([expiring_soon_rule, perm_rule])
        sec._reload_rights(force=True)
        self.assertEqual([r["rule"] for r in group.permissions], ["soon", "permcmd"])
        persisted_sgroups = db.get("HerokuSecurityMod", "sgroups")
        self.assertIsNotNone(persisted_sgroups)
        self.assertEqual(
            [r["rule"] for r in persisted_sgroups["vip"]["permissions"]],
            ["soon", "permcmd"],
        )

        # 4. .tsec listing does NOT display expired sgroup rule as "forever"
        expired_stale_rule = {
            "target": "vip",
            "rule_type": "command",
            "rule": "expired_cmd",
            "expires": int(now - 50),
            "entity_name": "vip",
            "entity_url": "",
        }
        sec_mod = object.__new__(HerokuSecurityMod)
        sec_mod._client = client
        # Include an expired rule even in a separate dict (independent of sec._sgroups)
        sec_mod._sgroups = {
            "vip": SecurityGroup(
                "vip", [800], [expired_stale_rule, expiring_soon_rule, perm_rule]
            )
        }
        sec_mod.strings = {
            "rules": "RULES:\n{}",
            "forever": "forever",
            "for": "for",
            "command": "command",
            "module": "module",
            "inline": "inline",
            "day": "day",
            "days": "days",
            "hour": "hour",
            "hours": "hours",
            "minute": "minute",
            "minutes": "minutes",
            "second": "second",
            "seconds": "seconds",
        }
        answers = []

        async def fake_answer(m, text, **kwargs):
            answers.append(text)

        with patch("heroku.modules.heroku_security.utils.answer", side_effect=fake_answer):
            await sec_mod.tsec(SimpleNamespace(message=".tsec"))

        self.assertEqual(len(answers), 1)
        rendered = answers[0]
        # Expired rule must NOT appear at all
        self.assertNotIn("expired_cmd", rendered)
        # Sub-second remaining timed rule must NOT appear as "forever"
        self.assertIn("<code>soon</code>", rendered)
        self.assertIn("1 second", rendered)
        # Permanent rule (expires=0) still shows "forever"
        self.assertIn("<code>permcmd</code>", rendered)
        self.assertIn("<b>forever for command</b> <code>permcmd</code>", rendered)


if __name__ == "__main__":
    unittest.main()
