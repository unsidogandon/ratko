"""Module, inline and terminal lifecycle tests without application startup."""

import ast
import asyncio
import collections
import codecs
import contextlib
import copy
import functools
import hashlib
import html
import importlib.abc
import importlib.machinery
import importlib.util
import inspect
import io
import itertools
import json
import logging
import math
import os
import random
import re
import shlex
import shutil
import signal
import sys
import tempfile
import time
import tokenize
import traceback
import typing
import unittest
from pathlib import Path
from types import ModuleType, SimpleNamespace
from unittest.mock import AsyncMock, Mock, patch
from urllib.parse import urlparse

from test_runtime_performance import ROOT, load_definition


def bind_methods(cls, path, prefix, names, namespace, static=()):
    for name in names:
        method = load_definition(path, f"{prefix}.{name}", namespace)
        setattr(cls, name, staticmethod(method) if name in static else method)


class ModuleUidTest(unittest.TestCase):
    def setUp(self):
        self.uid = load_definition(
            "heroku/modules/loader.py", "LoaderMod._get_module_uid",
            {"ast": ast, "hashlib": hashlib},
        )

    def test_standard_loader_base_uses_class_name(self):
        self.assertEqual(self.uid("class ExampleMod(loader.Module): pass"), "ExampleMod")

    def test_direct_and_aliased_base_imports_are_supported(self):
        for source in (
            "class ExampleMod(Module): pass",
            "from package import Module as Base\nclass ExampleMod(Base): pass",
            "class ExampleMod(package.loader.Module): pass",
        ):
            with self.subTest(source=source):
                self.assertEqual(self.uid(source), "ExampleMod")

    def test_unrelated_classes_do_not_hide_the_module(self):
        self.assertEqual(
            self.uid("class Helper(other.Base): pass\nclass ExampleMod(loader.Module): pass"),
            "ExampleMod",
        )

    def test_fallback_is_stable_for_indirect_bases(self):
        source = "class ExampleMod(SomeOtherBase): pass"
        self.assertEqual(self.uid(source), self.uid(source))
        self.assertTrue(self.uid(source).startswith("__extmod_"))
        self.assertNotEqual(self.uid(source), self.uid(source + "\nvalue = 1"))

    def test_syntax_errors_have_stable_names_for_failure_cleanup(self):
        self.assertEqual(self.uid("class broken("), self.uid("class broken("))


class RegistryNamespaceTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        class Module:
            strings = {"name": "Example"}

            def internal_init(self):
                pass

            def config_complete(self):
                pass

            async def on_unload(self):
                pass

            async def on_dlmod(self):
                pass

            async def client_ready(self):
                pass

        atomic_write_text = load_definition(
            "heroku/main.py",
            "_atomic_write_text",
            {"os": os, "Path": Path, "tempfile": tempfile},
        )
        self.namespace = {
            "asyncio": asyncio, "contextlib": contextlib, "copy": copy,
            "importlib": importlib, "inspect": inspect, "io": io, "sys": sys, "os": os,
            "re": re, "tokenize": tokenize, "typing": typing,
            "Path": Path, "Module": Module, "logger": Mock(),
            "main": SimpleNamespace(_atomic_write_text=atomic_write_text),
            "utils": SimpleNamespace(iter_module_attrs=lambda obj: []),
            "save_module_config": Mock(),
            "InfiniteLoop": type("InfiniteLoop", (), {}),
            "MODULES_LANGPACKS_PATH": Path("unused"),
        }
        for name in (
            "VALID_PIP_PACKAGES",
            "IMPORT_PIP_ALIASES",
            "INTERNAL_IMPORT_PACKAGES",
            "_callable_accepts_kwarg",
            "parse_pip_requirements",
            "resolve_missing_requirement",
        ):
            load_definition("heroku/loader.py", name, self.namespace)
        for name in (
            "LoadError",
            "CoreOverwriteError",
            "CoreUnloadError",
            "SelfUnload",
            "SelfSuspend",
        ):
            load_definition("heroku/types.py", name, self.namespace)
        Module.create_task = load_definition(
            "heroku/types.py", "Module.create_task", self.namespace,
        )
        stub = ModuleType("_ratko_lifecycle_stub")
        stub.Module = Module
        stub.ImportedMod = type("ImportedMod", (Module,), {})
        self.stub = stub
        self.module_patch = patch.dict(sys.modules, {stub.__name__: stub})
        self.module_patch.start()
        self.addCleanup(self.module_patch.stop)
        registry_type = type("Registry", (), {})
        bind_methods(
            registry_type, "heroku/loader.py", "Modules",
            (
                "register_module", "save_module_fs", "complete_registration",
                "_forget_module_namespace", "_shutdown_module", "_finish_shutdown",
                "_finish_shutdown_handlers", "_wait_module_tasks",
                "_consume_shutdown_result", "send_ready_one", "_send_ready_one",
                "find_alias", "_rebuild_alias_index", "unregister_event_handlers",
                "unload_module",
            ), self.namespace,
            static=("_forget_module_namespace", "_consume_shutdown_result"),
        )
        self.registry = registry_type()
        self.registry.modules = []
        self.registry.client = SimpleNamespace(
            tg_id=1, list_event_handlers=lambda: []
        )
        self.registry.allclients = []
        self.registry._db = {}
        self.registry._remove_core_protection = False
        self.registry._alias_index = {}
        self.registry.translator = SimpleNamespace(
            load_module_translations=AsyncMock(return_value={"hello": "translated"})
        )
        for name in (
            "unregister_raw_handlers", "unregister_bot_update_handlers",
            "unregister_commands", "unregister_watchers", "unregister_inline_stuff",
            "register_commands", "register_watchers", "register_raw_handlers",
            "register_bot_update_handlers",
        ):
            setattr(self.registry, name, Mock())
        # StringLoader.get_code now calls the module-level
        # _cached_compile; provide the real one to the exec namespace
        from heroku.types import _cached_compile

        self.StringLoader = load_definition(
            "heroku/types.py",
            "StringLoader",
            {
                "SourceLoader": importlib.abc.SourceLoader,
                "_cached_compile": _cached_compile,
            },
        )
        self.name = "_ratko_lifecycle_example"

    async def asyncTearDown(self):
        for module in self.registry.modules.copy():
            await self.registry._shutdown_module(module, "test teardown")

    async def register(self, source=None, *, origin="<string>"):
        source = source or (
            "from _ratko_lifecycle_stub import Module\n"
            "class ExampleMod(Module): pass\n"
        )
        spec = importlib.machinery.ModuleSpec(self.name, self.StringLoader(source, "<test>"))
        return await self.registry.register_module(spec, self.name, origin)

    async def test_imported_module_base_is_not_instantiated(self):
        module = await self.register()
        self.assertEqual(module.__class__.__name__, "ExampleMod")
        self.assertIs(module.__python_module__, sys.modules[self.name])

    async def test_local_subclass_is_preferred_to_an_imported_helper(self):
        module = await self.register(
            "from _ratko_lifecycle_stub import ImportedMod\n"
            "class ExampleMod(ImportedMod): pass\n"
        )
        self.assertEqual(module.__class__.__name__, "ExampleMod")

    async def test_legacy_reexported_modules_remain_supported(self):
        module = await self.register("from _ratko_lifecycle_stub import ImportedMod\n")
        self.assertIsInstance(module, self.stub.ImportedMod)

    async def test_legacy_register_factory_and_version_remain_supported(self):
        module = await self.register(
            "from _ratko_lifecycle_stub import Module\n"
            "__version__ = (1, 2, 3)\n"
            "def register(name): return Module()\n"
        )
        self.assertIsInstance(module, self.stub.Module)
        self.assertEqual(module.__version__, (1, 2, 3))

    async def test_import_failure_does_not_leave_a_namespace(self):
        with self.assertRaises(RuntimeError):
            await self.register("raise RuntimeError('synthetic import failure')")
        self.assertNotIn(self.name, sys.modules)
        self.assertEqual(self.registry.modules, [])

    async def test_constructor_failure_does_not_leave_a_namespace(self):
        with self.assertRaises(ValueError):
            await self.register(
                "from _ratko_lifecycle_stub import Module\n"
                "class ExampleMod(Module):\n"
                "    def __init__(self): raise ValueError('synthetic constructor failure')"
            )
        self.assertNotIn(self.name, sys.modules)

    async def test_source_decode_failure_is_also_cleaned_up(self):
        spec = importlib.machinery.ModuleSpec(self.name, self.StringLoader(b"\xff", "<test>"))
        with self.assertRaises(UnicodeDecodeError):
            await self.registry.register_module(spec, self.name)
        self.assertNotIn(self.name, sys.modules)

    async def test_failed_replacement_restores_the_live_namespace(self):
        module = await self.register()
        previous = sys.modules[self.name]
        with self.assertRaises(RuntimeError):
            await self.register("raise RuntimeError('synthetic replacement failure')")
        self.assertIs(sys.modules[self.name], previous)
        self.assertEqual(self.registry.modules, [module])

    async def test_core_rejection_does_not_unload_the_live_core_module(self):
        module = await self.register(origin="<core>")
        previous = sys.modules[self.name]
        with self.assertRaises(self.namespace["CoreOverwriteError"]):
            await self.register()
        self.assertIs(sys.modules[self.name], previous)
        self.assertFalse(getattr(module, "_unloading", False))

    async def test_failure_after_update_does_not_resurrect_the_unloaded_namespace(self):
        old = await self.register()
        complete = self.registry.complete_registration

        async def fail(instance):
            await complete(instance)
            raise ValueError("synthetic failure after registration")

        self.registry.complete_registration = fail
        with self.assertRaises(ValueError):
            await self.register()
        self.assertEqual(self.registry.modules, [])
        self.assertNotIn(self.name, sys.modules)
        self.assertTrue(old._unloading)

    async def test_repeated_updates_keep_one_namespace_and_instance(self):
        for _ in range(40):
            module = await self.register()
        self.assertEqual(self.registry.modules, [module])
        self.assertEqual([name for name in sys.modules if name == self.name], [self.name])
        await self.registry._shutdown_module(module, "test unload")
        self.assertNotIn(self.name, sys.modules)

    async def test_unloading_an_old_owner_does_not_remove_its_replacement(self):
        old = await self.register()
        old_namespace = old.__python_module__
        new_namespace = ModuleType(self.name)
        sys.modules[self.name] = new_namespace
        self.registry._forget_module_namespace(old)
        self.assertIs(sys.modules[self.name], new_namespace)
        self.assertIsNot(old_namespace, new_namespace)
        self.assertFalse(hasattr(old, "__python_module__"))

    async def test_namespace_is_released_even_if_shutdown_itself_fails(self):
        module = await self.register()
        self.registry._finish_shutdown_handlers = AsyncMock(side_effect=ValueError("failure"))
        with self.assertRaises(ValueError):
            await self.registry._finish_shutdown(module, "test", asyncio.current_task())
        self.assertNotIn(self.name, sys.modules)
        self.registry.modules.clear()

    async def test_ready_cancellation_cleans_the_instance_and_namespace(self):
        module = await self.register()
        entered = asyncio.Event()

        async def ready():
            entered.set()
            await asyncio.Event().wait()

        module.client_ready = ready
        task = asyncio.create_task(self.registry.send_ready_one(module))
        await entered.wait()
        task.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await task
        self.assertNotIn(self.name, sys.modules)
        self.assertEqual(self.registry.modules, [])

    async def test_failure_after_client_ready_is_cleaned_up(self):
        module = await self.register()
        self.registry.register_commands.side_effect = ValueError("synthetic command failure")
        with self.assertRaises(ValueError):
            await self.registry.send_ready_one(module)
        self.assertNotIn(self.name, sys.modules)
        self.assertEqual(self.registry.modules, [])

    async def test_suspended_modules_keep_their_namespace(self):
        module = await self.register()

        async def ready():
            raise self.namespace["SelfSuspend"]()

        module.client_ready = ready
        with self.assertRaises(self.namespace["SelfSuspend"]):
            await self.registry.send_ready_one(module, no_self_unload=True)
        self.assertIs(sys.modules[self.name], module.__python_module__)
        self.assertEqual(self.registry.modules, [module])

    async def test_manual_self_unload_is_left_to_the_installer(self):
        module = await self.register()

        async def ready():
            raise self.namespace["SelfUnload"]()

        module.client_ready = ready
        with self.assertRaises(self.namespace["SelfUnload"]):
            await self.registry.send_ready_one(module, no_self_unload=True)
        self.assertEqual(self.registry.modules, [module])
        self.assertIn(self.name, sys.modules)

    async def test_startup_self_unload_releases_instance_and_namespace(self):
        module = await self.register()

        async def ready():
            raise self.namespace["SelfUnload"]()

        module.client_ready = ready
        await self.registry.send_ready_one(module)
        self.assertEqual(self.registry.modules, [])
        self.assertNotIn(self.name, sys.modules)

    async def test_packurl_is_fetched_once_during_manual_loading(self):
        module = await self.register()
        module.__source__ += "\n  # pack url : https://example.invalid/pack.yml"
        module.strings = SimpleNamespace()
        await self.registry.send_ready_one(module, from_dlmod=True)
        fetch = self.registry.translator.load_module_translations
        fetch.assert_awaited_once()
        self.assertFalse(fetch.call_args.kwargs["cache_only"])
        self.assertEqual(module.strings.external_strings, {"hello": "translated"})

    async def test_startup_uses_the_cache_and_one_managed_refresh(self):
        module = await self.register()
        module.__source__ += "\n#packurl: https://example.invalid/pack.yml"
        module.strings = SimpleNamespace()
        await self.registry.send_ready_one(module)
        await asyncio.gather(*module._managed_tasks)
        fetch = self.registry.translator.load_module_translations
        self.assertEqual(fetch.await_count, 2)
        self.assertTrue(fetch.call_args_list[0].kwargs["cache_only"])
        self.assertNotIn("cache_only", fetch.call_args_list[1].kwargs)

    def make_external_loader(self):
        self.namespace.update({
            "ast": ast, "hashlib": hashlib, "re": re, "shutil": shutil,
            "ModuleSpec": importlib.machinery.ModuleSpec,
            "loader": SimpleNamespace(
                StringLoader=self.StringLoader,
                LoadError=self.namespace["LoadError"],
                SelfUnload=self.namespace["SelfUnload"],
                SelfSuspend=self.namespace["SelfSuspend"],
                IMPORT_PIP_ALIASES=self.namespace["IMPORT_PIP_ALIASES"],
                INTERNAL_IMPORT_PACKAGES=self.namespace["INTERNAL_IMPORT_PACKAGES"],
                VALID_PIP_PACKAGES=self.namespace["VALID_PIP_PACKAGES"],
                _callable_accepts_kwarg=self.namespace["_callable_accepts_kwarg"],
                parse_pip_requirements=self.namespace["parse_pip_requirements"],
                resolve_missing_requirement=self.namespace["resolve_missing_requirement"],
            ),
            "Message": type("Message", (), {}),
            "Channel": type("Channel", (), {}),
            "ScamDetectionError": type("ScamDetectionError", (Exception,), {}),
        })
        external_type = type("ExternalLoader", (), {})
        bind_methods(
            external_type, "heroku/modules/loader.py", "LoaderMod",
            ("_get_module_uid", "load_module"), self.namespace,
            static=("_get_module_uid",),
        )
        external = external_type()
        external.allmodules = self.registry
        external.config = {"MODULES_REPO": "https://example.invalid"}
        external.strings = {"load_failed": "failed"}
        external.lookup = Mock(return_value={})
        return external

    async def test_config_failure_cleans_the_external_module(self):
        external = self.make_external_loader()
        self.registry.send_config_one = Mock(side_effect=ValueError("synthetic config failure"))
        result = await external.load_module(
            "from _ratko_lifecycle_stub import Module\nclass ExampleMod(Module): pass",
            None, name=self.name, save_fs=False, did_requires=True, did_packages=True,
        )
        self.assertFalse(result)
        self.assertNotIn(f"heroku.modules.{self.name}", sys.modules)
        self.assertEqual(self.registry.modules, [])

    async def test_cancelled_external_install_joins_the_approval_poller(self):
        external = self.make_external_loader()
        entered = asyncio.Event()

        async def ready():
            entered.set()
            await asyncio.Event().wait()

        def config(module):
            module.client_ready = ready

        self.registry.send_config_one = config
        before = asyncio.all_tasks()
        task = asyncio.create_task(external.load_module(
            "from _ratko_lifecycle_stub import Module\nclass ExampleMod(Module): pass",
            None, name=self.name, save_fs=False, did_requires=True, did_packages=True,
        ))
        await entered.wait()
        task.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await task
        self.assertEqual(self.registry.modules, [])
        self.assertNotIn(f"heroku.modules.{self.name}", sys.modules)
        self.assertEqual(asyncio.all_tasks(), before)

    def test_plural_only_command_aliases_work(self):
        self.registry.commands = {"example": SimpleNamespace(aliases=["first", "SECOND"])}
        self.registry._core_commands = set()
        self.registry.aliases = {}
        self.registry._rebuild_alias_index()
        self.assertEqual(self.registry.find_alias("second"), "example")
        self.assertIsNone(self.registry.find_alias("missing"))

    def test_single_and_legacy_aliases_and_core_protection_are_preserved(self):
        self.registry.commands = {"example": SimpleNamespace(alias="single")}
        self.registry._core_commands = {"protected"}
        self.registry.aliases = {"legacy": "example arguments"}
        self.registry._rebuild_alias_index()
        self.assertEqual(self.registry.find_alias("SINGLE"), "example")
        self.assertIsNone(self.registry.find_alias("legacy"))
        self.assertEqual(self.registry.find_alias("legacy", True), "example arguments")
        self.registry.commands["example"].aliases = ["protected"]
        self.registry._rebuild_alias_index()
        self.assertIsNone(self.registry.find_alias("protected"))

    async def test_fheta_and_custom_origins_persist_to_disk_and_reload(self):
        source = (
            "from _ratko_lifecycle_stub import Module\n"
            "class FhetaSampleMod(Module):\n"
            "    strings = {'name': 'FhetaSample'}\n"
            "    async def fhetapingcmd(self, message):\n"
            "        return 'pong'\n"
        )
        tmpdir = tempfile.mkdtemp(prefix="ratko-fheta-")
        self.addCleanup(shutil.rmtree, tmpdir, True)
        self.namespace["LOADED_MODULES_DIR"] = tmpdir
        expected_file = Path(tmpdir) / "FhetaSampleMod_1.py"

        # 1. fheta:// with save_fs=False -> must NOT write file
        spec = importlib.machinery.ModuleSpec(
            self.name, self.StringLoader(source, "<external>"), origin="<external>",
        )
        await self.registry.register_module(
            spec, self.name, origin="fheta://test/sha", save_fs=False
        )
        self.assertFalse(expected_file.exists())

        # 2. <core> and <file> with save_fs=True -> must NOT write file
        for skipped_origin in ("<core>", "<file>"):
            await self.registry.register_module(
                spec, self.name, origin=skipped_origin, save_fs=True
            )
            self.assertFalse(expected_file.exists())
            await self.registry._shutdown_module(self.registry.modules.pop(), "reset")

        # 2b. https:// and http:// with save_fs=True -> write file & preserve origin
        for url_origin in ("https://example.org/mod.py", "http://example.org/mod.py"):
            mod_url = await self.registry.register_module(
                spec, self.name, origin=url_origin, save_fs=True
            )
            self.assertEqual(mod_url.__origin__, url_origin)
            self.assertTrue(expected_file.exists())
            self.assertEqual(expected_file.read_text(encoding="utf-8"), source)
            expected_file.unlink()

        # 3. <string> with save_fs=True -> writes file
        await self.registry.register_module(
            spec, self.name, origin="<string>", save_fs=True
        )
        self.assertTrue(expected_file.exists())
        self.assertEqual(expected_file.read_text(encoding="utf-8"), source)
        expected_file.unlink()

        # 4. fheta:// with save_fs=True -> writes file & preserves origin in memory
        mod = await self.registry.register_module(
            spec, self.name, origin="fheta://test/sha", save_fs=True
        )
        self.assertEqual(mod.__origin__, "fheta://test/sha")
        self.assertTrue(expected_file.exists())
        self.assertEqual(expected_file.read_text(encoding="utf-8"), source)

        # 5. Simulate restart: fresh registry loads saved file from disk without duplicates
        iter_files = load_definition(
            "heroku/loader.py", "_iter_module_files", self.namespace
        )
        fresh_ns = dict(self.namespace)
        fresh_ns["__package__"] = "heroku"
        fresh_ns["MODULES_NAME"] = "modules"
        fresh_ns["StringLoader"] = self.StringLoader
        fresh_type = type("FreshRegistry", (), {})
        bind_methods(
            fresh_type, "heroku/loader.py", "Modules",
            (
                "_get_saved_module_origins",
                "_register_modules",
                "register_module",
                "save_module_fs",
                "complete_registration",
            ),
            fresh_ns,
        )
        fresh = fresh_type()
        fresh.modules = []
        fresh.commands = {}
        fresh.client = SimpleNamespace(tg_id=1, list_event_handlers=lambda: [])
        fresh.allclients = []
        fresh._db = {}
        fresh._remove_core_protection = False
        fresh.register_commands = lambda inst: fresh.commands.update(
            {
                name[:-3].lower(): getattr(inst, name)
                for name in dir(inst)
                if name.endswith("cmd") and callable(getattr(inst, name))
            }
        )
        fresh.register_watchers = Mock()
        fresh.register_raw_handlers = Mock()
        fresh.register_bot_update_handlers = Mock()
        fresh.register_inline_stuff = Mock()

        saved_files = [
            Path(p).resolve()
            for p in iter_files(tmpdir, include=lambda name: name.endswith("1.py"))
        ]
        self.assertEqual(len(saved_files), 1)
        loaded = await fresh._register_modules(saved_files, "<file>")
        self.assertEqual(len(loaded), 1)
        self.assertEqual(len(fresh.modules), 1)
        self.assertEqual(loaded[0].__origin__, "<file>")
        self.assertEqual(
            sys.modules[type(loaded[0]).__module__].__loader__.get_source(None),
            source,
        )
        fresh.register_commands(loaded[0])
        self.assertIn("fhetaping", fresh.commands)
        self.assertEqual(await fresh.commands["fhetaping"](None), "pong")
        sys.modules.pop(loaded[0].__python_module__.__name__, None)

        # 6. Restart with URL recorded in DB restores __origin__ and preserves get_source(None)
        fresh.modules.clear()
        fresh._db = SimpleNamespace(
            get=lambda owner, key, default=None: (
                {"FhetaSampleMod": "https://example.org/mod.py"}
                if (owner, key) == ("LoaderMod", "loaded_modules")
                else default
            )
        )
        loaded_url = await fresh._register_modules(saved_files, "<file>")
        self.assertEqual(len(loaded_url), 1)
        self.assertEqual(loaded_url[0].__origin__, "https://example.org/mod.py")
        self.assertEqual(
            sys.modules[type(loaded_url[0]).__module__].__loader__.get_source(None),
            source,
        )
        sys.modules.pop(loaded_url[0].__python_module__.__name__, None)

        # 7. None, non-dict, or corrupt Database-like entries do not crash _register_modules
        class CorruptDatabaseLike(dict):
            def get(self, owner, key, default=None):
                try:
                    return self[owner][key]
                except KeyError:
                    return default

        corrupt_db = CorruptDatabaseLike({"LoaderMod": "corrupt-not-a-dict"})
        for bad_db in (
            None,
            SimpleNamespace(get=lambda owner, key, default=None: ["not", "a", "dict"]),
            {"LoaderMod": "corrupt-plain-dict"},
            corrupt_db,
        ):
            fresh.modules.clear()
            fresh._db = bad_db
            loaded_safe = await fresh._register_modules(saved_files, "<file>")
            self.assertEqual(len(loaded_safe), 1)
            self.assertEqual(loaded_safe[0].__origin__, "<file>")
            sys.modules.pop(loaded_safe[0].__python_module__.__name__, None)

    def test_register_watchers_removes_all_previous_watchers_on_reload(self):
        register_watchers = load_definition(
            "heroku/loader.py", "Modules.register_watchers", self.namespace
        )
        registry = SimpleNamespace(
            watchers=[],
            _tables_dirty=False,
            client=SimpleNamespace(tg_id=1),
            _is_module_disabled=lambda inst: False,
        )

        class MultiWatchMod:
            async def w1(self, msg): ...
            async def w2(self, msg): ...
            async def w3(self, msg): ...

        class OtherWatchMod:
            async def ow(self, msg): ...

        old_inst = MultiWatchMod()
        old_inst.heroku_watchers = {"w1": old_inst.w1, "w2": old_inst.w2, "w3": old_inst.w3}
        other_inst = OtherWatchMod()
        other_inst.heroku_watchers = {"ow": other_inst.ow}

        register_watchers(registry, old_inst)
        register_watchers(registry, other_inst)
        self.assertEqual(len(registry.watchers), 4)

        new_inst = MultiWatchMod()
        new_inst.heroku_watchers = {"w1": new_inst.w1}
        register_watchers(registry, new_inst)

        self.assertEqual(registry.watchers, [other_inst.ow, new_inst.w1])

    async def test_load_module_does_not_pip_install_internal_or_dotted_existing_submodules(self):
        external = self.make_external_loader()
        external.install_requirements = AsyncMock(return_value=True)
        external.lookup = Mock(return_value=None)
        external.strings["requirements_installing"] = "installing {}"
        external.strings["requirements_failed"] = "req failed"
        external.config["command_emoji"] = "•"

        # 1. Missing symbol from internal package (herokutl.*) must NOT trigger pip install
        result1 = await external.load_module(
            "from herokutl.tl.functions.channels import _DefinitelyMissingReq\n"
            "from _ratko_lifecycle_stub import Module\n"
            "class BadInternalMod(Module): pass",
            None, name=self.name, save_fs=False, did_requires=True, did_packages=True,
        )
        self.assertFalse(result1)
        external.install_requirements.assert_not_awaited()

        # 2. Missing submodule of an already-installed stdlib/third-party package (json.*)
        result2 = await external.load_module(
            "import json.definitely_missing_submodule\n"
            "from _ratko_lifecycle_stub import Module\n"
            "class BadSubmodMod(Module): pass",
            None, name=self.name, save_fs=False, did_requires=True, did_packages=True,
        )
        self.assertFalse(result2)
        external.install_requirements.assert_not_awaited()

    async def test_failed_update_preserves_v1_on_disk_and_restart_restores_v1(self):
        class CallableStrings(dict):
            def __call__(self, key):
                return self[key]

        v1_source = (
            "from _ratko_lifecycle_stub import Module\n"
            "class FhetaUpdateMod(Module):\n"
            "    strings = {'name': 'FhetaUpdate'}\n"
            "    async def fhetavercmd(self, message):\n"
            "        return 'v1'\n"
        )
        v2_config_fail = (
            "from _ratko_lifecycle_stub import Module\n"
            "class FhetaUpdateMod(Module):\n"
            "    strings = {'name': 'FhetaUpdate'}\n"
            "    def config_complete(self):\n"
            "        raise ValueError('v2 config failure')\n"
            "    async def fhetavercmd(self, message):\n"
            "        return 'v2-config-fail'\n"
        )
        v2_ready_error = (
            "from _ratko_lifecycle_stub import Module\n"
            "class FhetaUpdateMod(Module):\n"
            "    strings = {'name': 'FhetaUpdate'}\n"
            "    async def client_ready(self):\n"
            "        raise RuntimeError('v2 ready failure')\n"
            "    async def fhetavercmd(self, message):\n"
            "        return 'v2-ready-error'\n"
        )
        v2_load_error = (
            "from _ratko_lifecycle_stub import LoadError, Module\n"
            "class FhetaUpdateMod(Module):\n"
            "    strings = {'name': 'FhetaUpdate'}\n"
            "    async def client_ready(self):\n"
            "        raise LoadError('v2 load error')\n"
            "    async def fhetavercmd(self, message):\n"
            "        return 'v2-load-error'\n"
        )
        v2_self_unload = (
            "from _ratko_lifecycle_stub import Module, SelfUnload\n"
            "class FhetaUpdateMod(Module):\n"
            "    strings = {'name': 'FhetaUpdate'}\n"
            "    async def client_ready(self):\n"
            "        raise SelfUnload('v2 self unload')\n"
            "    async def fhetavercmd(self, message):\n"
            "        return 'v2-self-unload'\n"
        )
        v2_self_suspend = (
            "from _ratko_lifecycle_stub import Module, SelfSuspend\n"
            "class FhetaUpdateMod(Module):\n"
            "    strings = {'name': 'FhetaUpdate'}\n"
            "    async def client_ready(self):\n"
            "        raise SelfSuspend('v2 self suspend')\n"
            "    async def fhetavercmd(self, message):\n"
            "        return 'v2-self-suspend'\n"
        )
        v2_ok_source = (
            "from _ratko_lifecycle_stub import Module\n"
            "class FhetaUpdateMod(Module):\n"
            "    strings = {'name': 'FhetaUpdate'}\n"
            "    async def fhetavercmd(self, message):\n"
            "        return 'v2'\n"
        )

        self.stub.LoadError = self.namespace["LoadError"]
        self.stub.SelfUnload = self.namespace["SelfUnload"]
        self.stub.SelfSuspend = self.namespace["SelfSuspend"]
        tmpdir = tempfile.mkdtemp(prefix="ratko-atomic-update-")
        self.addCleanup(shutil.rmtree, tmpdir, True)
        self.namespace["LOADED_MODULES_DIR"] = tmpdir
        expected_file = Path(tmpdir) / "FhetaUpdateMod_1.py"

        external = self.make_external_loader()

        def send_config_one(mod, skip_hook=False):
            mod.strings = CallableStrings(getattr(mod, "strings", {"name": "FhetaUpdate"}))
            if not skip_hook:
                mod.config_complete()

        self.registry.send_config_one = send_config_one
        self.registry.register_inline_stuff = Mock()

        iter_files = load_definition(
            "heroku/loader.py", "_iter_module_files", self.namespace
        )

        async def simulate_restart_and_run_cmd():
            fresh_ns = dict(self.namespace)
            fresh_ns["__package__"] = "heroku"
            fresh_ns["MODULES_NAME"] = "modules"
            fresh_ns["StringLoader"] = self.StringLoader
            fresh_type = type("FreshRegistry", (), {})
            bind_methods(
                fresh_type, "heroku/loader.py", "Modules",
                (
                    "_get_saved_module_origins",
                    "_register_modules",
                    "register_module",
                    "save_module_fs",
                    "complete_registration",
                ),
                fresh_ns,
            )
            fresh = fresh_type()
            fresh.modules = []
            fresh.commands = {}
            fresh.client = SimpleNamespace(tg_id=1, list_event_handlers=lambda: [])
            fresh.allclients = []
            fresh._db = {}
            fresh._remove_core_protection = False
            fresh.register_commands = lambda inst: fresh.commands.update(
                {
                    attr[:-3].lower(): getattr(inst, attr)
                    for attr in dir(inst)
                    if attr.endswith("cmd") and callable(getattr(inst, attr))
                }
            )
            fresh.register_watchers = Mock()
            fresh.register_raw_handlers = Mock()
            fresh.register_bot_update_handlers = Mock()
            fresh.register_inline_stuff = Mock()

            saved_files = [
                Path(p).resolve()
                for p in iter_files(tmpdir, include=lambda fname: fname.endswith("1.py"))
            ]
            self.assertEqual(len(saved_files), 1)
            loaded = await fresh._register_modules(saved_files, "<file>")
            self.assertEqual(len(loaded), 1)
            fresh.register_commands(loaded[0])
            try:
                return await fresh.commands["fhetaver"](None)
            finally:
                sys.modules.pop(loaded[0].__python_module__.__name__, None)

        # 1. Install v1 via external.load_module -> saved atomically to disk
        ok_v1 = await external.load_module(
            v1_source,
            None,
            origin="fheta://test/v1",
            save_fs=True,
            did_requires=True,
            did_packages=True,
        )
        self.assertTrue(ok_v1)
        self.assertEqual([p.name for p in Path(tmpdir).iterdir()], ["FhetaUpdateMod_1.py"])
        self.assertEqual(expected_file.read_text(encoding="utf-8"), v1_source)

        # 2. Failed v2 updates must preserve v1 verbatim on disk with no leftover .tmp files
        for label, bad_source in (
            ("config_complete", v2_config_fail),
            ("client_ready_runtime_error", v2_ready_error),
            ("client_ready_load_error", v2_load_error),
            ("client_ready_self_unload", v2_self_unload),
            ("client_ready_self_suspend", v2_self_suspend),
        ):
            with self.subTest(failure=label):
                ok_v2 = await external.load_module(
                    bad_source,
                    None,
                    origin=f"fheta://test/{label}",
                    save_fs=True,
                    did_requires=True,
                    did_packages=True,
                )
                self.assertFalse(ok_v2)
                self.assertEqual(
                    [p.name for p in Path(tmpdir).iterdir()],
                    ["FhetaUpdateMod_1.py"],
                )
                self.assertEqual(expected_file.read_text(encoding="utf-8"), v1_source)
                self.assertEqual(await simulate_restart_and_run_cmd(), "v1")

        # 2b. OSError during atomic disk save cleans up v2 from memory and keeps v1 on disk
        with patch.object(
            self.namespace["main"],
            "_atomic_write_text",
            side_effect=OSError("disk full"),
        ):
            ok_v2_io = await external.load_module(
                v2_ok_source,
                None,
                origin="fheta://test/io-error",
                save_fs=True,
                did_requires=True,
                did_packages=True,
            )
        self.assertFalse(ok_v2_io)
        self.assertEqual(self.registry.modules, [])
        self.assertEqual([p.name for p in Path(tmpdir).iterdir()], ["FhetaUpdateMod_1.py"])
        self.assertEqual(expected_file.read_text(encoding="utf-8"), v1_source)
        self.assertEqual(await simulate_restart_and_run_cmd(), "v1")

        # 2c. Symlink target refuses save_module_fs, cleans up v2 from memory, and leaves target untouched
        symdir = tempfile.mkdtemp(prefix="ratko-atomic-symlink-")
        self.addCleanup(shutil.rmtree, symdir, True)
        real_target = Path(symdir) / "outside.py"
        real_target.write_text("# sentinel", encoding="utf-8")
        symlink_path = Path(symdir) / "FhetaUpdateMod_1.py"
        symlink_path.symlink_to(real_target)
        self.namespace["LOADED_MODULES_DIR"] = symdir
        try:
            ok_v2_sym = await external.load_module(
                v2_ok_source,
                None,
                origin="fheta://test/symlink",
                save_fs=True,
                did_requires=True,
                did_packages=True,
            )
            self.assertFalse(ok_v2_sym)
            self.assertEqual(self.registry.modules, [])
            self.assertEqual(real_target.read_text(encoding="utf-8"), "# sentinel")
        finally:
            self.namespace["LOADED_MODULES_DIR"] = tmpdir

        # 3. Succeeding v2 update atomically replaces the file on disk with v2
        ok_v2 = await external.load_module(
            v2_ok_source,
            None,
            origin="fheta://test/v2",
            save_fs=True,
            did_requires=True,
            did_packages=True,
        )
        self.assertTrue(ok_v2)
        self.assertEqual([p.name for p in Path(tmpdir).iterdir()], ["FhetaUpdateMod_1.py"])
        self.assertEqual(expected_file.read_text(encoding="utf-8"), v2_ok_source)
        self.assertEqual(await simulate_restart_and_run_cmd(), "v2")

        # 4. ScamDetectionError raised during register_module (before instance is bound)
        #    must NOT fail with UnboundLocalError
        scam_err = self.namespace["ScamDetectionError"]("scam")
        answer = AsyncMock()
        self.namespace["utils"] = SimpleNamespace(
            iter_module_attrs=lambda obj: [],
            answer=answer,
            escape_html=html.escape,
        )
        external.strings["scam_module"] = "scam {name} {prefix}"
        external.get_prefix = Mock(return_value=".")
        with patch.object(
            self.registry, "register_module", AsyncMock(side_effect=scam_err)
        ):
            result_scam = await external.load_module(
                v2_ok_source,
                SimpleNamespace(),
                name="ScamProbe",
                origin="fheta://test/scam",
                save_fs=True,
                did_requires=True,
                did_packages=True,
            )
        self.assertFalse(result_scam)
        answer.assert_awaited_once()
        self.assertIn("ScamProbe", answer.call_args.args[1])

    async def test_case_sensitive_find_spec_for_pil_and_internal_requires(self):
        self.assertIsNotNone(importlib.util.find_spec("PIL"))

        resolve = self.namespace["resolve_missing_requirement"]
        # Direct unit tests for resolve_missing_requirement
        self.assertEqual(
            resolve(ModuleNotFoundError("No module named 'PIL'", name="PIL")),
            "Pillow",
        )
        self.assertIsNone(
            resolve(
                ModuleNotFoundError(
                    "No module named 'PIL.MissingSub'", name="PIL.MissingSub"
                )
            )
        )
        with patch("importlib.util.find_spec", return_value=None):
            self.assertEqual(
                resolve(
                    ModuleNotFoundError(
                        "No module named 'PIL.MissingSub'", name="PIL.MissingSub"
                    )
                ),
                "Pillow",
            )
        self.assertIsNone(
            resolve(
                ModuleNotFoundError(
                    "No module named 'herokutl.missing'", name="herokutl.missing"
                )
            )
        )
        self.assertIsNone(
            resolve(ImportError("cannot import name 'x' from 'PIL'", name="PIL"))
        )

        # 1. register_module (_exec_module) with # requires: somepkg + PIL.DefinitelyMissingSubmodule:
        #    install_requirements must NOT receive "Pillow"
        install_reqs = AsyncMock(return_value=False)
        self.registry.lookup = Mock(
            return_value=SimpleNamespace(install_requirements=install_reqs)
        )
        pil_with_req = (
            "# requires: somepkg\n"
            "import PIL.DefinitelyMissingSubmodule\n"
            "from _ratko_lifecycle_stub import Module\n"
            "class PilSubmodReqMod(Module): pass\n"
        )
        spec1 = importlib.machinery.ModuleSpec(
            self.name, self.StringLoader(pil_with_req, "<test>")
        )
        with self.assertRaises(ModuleNotFoundError):
            await self.registry.register_module(spec1, self.name)
        install_reqs.assert_awaited_once_with(["somepkg"], force=True)
        self.assertNotIn("Pillow", install_reqs.call_args.args[0])

        # 2. register_module (_exec_module) with invalid # requires: + PIL.DefinitelyMissingSubmodule:
        #    install_requirements must NOT be called at all
        install_reqs.reset_mock()
        pil_no_valid_req = (
            "# requires: --invalid-flag\n"
            "import PIL.DefinitelyMissingSubmodule\n"
            "from _ratko_lifecycle_stub import Module\n"
            "class PilSubmodNoValidReqMod(Module): pass\n"
        )
        spec2 = importlib.machinery.ModuleSpec(
            self.name, self.StringLoader(pil_no_valid_req, "<test>")
        )
        with self.assertRaises(ModuleNotFoundError):
            await self.registry.register_module(spec2, self.name)
        install_reqs.assert_not_awaited()

        # 3. register_module (_exec_module) with # requires: somepkg + missing internal symbol:
        #    install_requirements must NOT be called at all
        install_reqs.reset_mock()
        internal_with_req = (
            "# requires: somepkg\n"
            "from herokutl.tl.functions.channels import _DefinitelyMissingReq\n"
            "from _ratko_lifecycle_stub import Module\n"
            "class InternalWithReqMod(Module): pass\n"
        )
        spec3 = importlib.machinery.ModuleSpec(
            self.name, self.StringLoader(internal_with_req, "<test>")
        )
        with self.assertRaises(ImportError):
            await self.registry.register_module(spec3, self.name)
        install_reqs.assert_not_awaited()

        # 4. LoaderMod.load_module with import PIL.DefinitelyMissingSubmodule:
        #    returns False and does NOT await install_requirements (does NOT try to install Pillow)
        external = self.make_external_loader()
        external.install_requirements = AsyncMock(return_value=True)
        external.strings["requirements_installing"] = "installing {}"
        external.strings["requirements_failed"] = "req failed"
        external.config["command_emoji"] = "•"

        result_pil = await external.load_module(
            "import PIL.DefinitelyMissingSubmodule\n"
            "from _ratko_lifecycle_stub import Module\n"
            "class BadPilSubmodMod(Module): pass",
            None,
            name=self.name,
            save_fs=False,
            did_requires=True,
            did_packages=True,
        )
        self.assertFalse(result_pil)
        external.install_requirements.assert_not_awaited()

        # 5. LoaderMod.load_module with # requires: somepkg (did_requires=True) +
        #    PIL.DefinitelyMissingSubmodule must NOT trigger duplicate install_requirements
        install_reqs.reset_mock()
        external.install_requirements.reset_mock()
        result_pil_req = await external.load_module(
            "# requires: somepkg\n"
            "import PIL.DefinitelyMissingSubmodule\n"
            "from _ratko_lifecycle_stub import Module\n"
            "class BadPilWithReqMod(Module): pass",
            None,
            name=self.name,
            save_fs=False,
            did_requires=True,
            did_packages=True,
        )
        self.assertFalse(result_pil_req)
        external.install_requirements.assert_not_awaited()
        install_reqs.assert_not_awaited()

        # 6. Case-insensitive deduplication in _exec_module:
        #    # requires: pillow + missing top-level PIL must not duplicate ["pillow", "Pillow"]
        install_reqs.reset_mock()
        pil_dedup_src = (
            "# requires: pillow\n"
            "raise ModuleNotFoundError(\"No module named 'PIL'\", name='PIL')\n"
        )
        spec_dedup = importlib.machinery.ModuleSpec(
            self.name, self.StringLoader(pil_dedup_src, "<test>")
        )
        with self.assertRaises(ModuleNotFoundError):
            await self.registry.register_module(spec_dedup, self.name)
        install_reqs.assert_awaited_once_with(["pillow"], force=True)

    async def test_shutdown_module_supports_sync_and_async_on_unload(self):
        events = []
        base_mod = self.namespace["Module"]

        class SyncUnloadMod(base_mod):
            strings = {"name": "SyncUnloadMod"}

            def on_unload(self):
                events.append("sync")

        class AsyncUnloadMod(base_mod):
            strings = {"name": "AsyncUnloadMod"}

            async def on_unload(self):
                events.append("async")

        sync_mod = SyncUnloadMod()
        async_mod = AsyncUnloadMod()
        sync_mod.__origin__ = "<file>"
        async_mod.__origin__ = "<file>"
        self.registry.unregister_event_handlers = Mock()
        self.registry.modules.extend([sync_mod, async_mod])
        self.namespace["logger"].reset_mock()

        await self.registry._shutdown_module(sync_mod, "unload")
        await self.registry._shutdown_module(async_mod, "unload")

        self.assertEqual(events, ["sync", "async"])
        self.namespace["logger"].error.assert_not_called()
        self.namespace["logger"].exception.assert_not_called()


class InlineWaitTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.namespace = {
            "asyncio": asyncio, "inspect": inspect, "logger": Mock(),
            "Message": type("Message", (), {}),
            "utils": SimpleNamespace(get_chat_id=lambda message: message.chat_id),
        }
        manager_type = type("Manager", (), {})
        bind_methods(
            manager_type, "heroku/inline/core.py", "InlineManager",
            ("_invoke_unit", "_wait_for_unit"), self.namespace,
        )
        bind_methods(
            manager_type, "heroku/inline/utils.py", "Utils", ("_unload_unit",),
            self.namespace,
        )
        self.manager = manager_type()
        self.manager._units = {"unit": {"future": asyncio.Event()}}
        self.manager._custom_map = {"button": {"unit_id": "unit"}}
        self.manager._error_events = {}
        self.manager.bot_username = "test_bot"
        self.click = AsyncMock(return_value="sent")
        self.manager._client = SimpleNamespace(
            inline_query=AsyncMock(return_value=[SimpleNamespace(click=self.click)])
        )

    def shorten_timeouts(self):
        async def wait_for(awaitable, timeout):
            return await asyncio.wait_for(awaitable, min(timeout, 0.02))

        self.namespace["asyncio"] = SimpleNamespace(
            Event=asyncio.Event, ensure_future=asyncio.ensure_future,
            wait=asyncio.wait, gather=asyncio.gather, wait_for=wait_for,
            FIRST_COMPLETED=asyncio.FIRST_COMPLETED,
            TimeoutError=asyncio.TimeoutError, CancelledError=asyncio.CancelledError,
        )

    async def test_chosen_result_releases_the_wait_event(self):
        unit = self.manager._units["unit"]
        unit["inline_message_id"] = "chosen"
        unit["future"].set()
        self.assertTrue(await self.manager._wait_for_unit("unit"))
        self.assertNotIn("future", unit)
        self.assertIn("button", self.manager._custom_map)

    async def test_timeout_releases_unit_callbacks_and_calls_on_unload(self):
        callback = AsyncMock()
        self.manager._units["unit"]["on_unload"] = callback
        self.assertFalse(await self.manager._wait_for_unit("unit", timeout=0.001))
        self.assertEqual(self.manager._units, {})
        self.assertEqual(self.manager._custom_map, {})
        callback.assert_awaited_once()

    async def test_cancellation_releases_the_unit_and_propagates(self):
        task = asyncio.create_task(self.manager._wait_for_unit("unit"))
        await asyncio.sleep(0)
        task.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await task
        self.assertEqual(self.manager._units, {})
        self.assertEqual(self.manager._custom_map, {})

    async def test_unloading_a_pending_unit_wakes_its_waiter(self):
        task = asyncio.create_task(self.manager._wait_for_unit("unit"))
        await asyncio.sleep(0)
        await self.manager._unload_unit("unit")
        self.assertFalse(await asyncio.wait_for(task, timeout=0.5))

    async def test_missing_unit_fails_and_keyboardless_result_is_accepted(self):
        self.assertFalse(await self.manager._wait_for_unit("missing"))
        self.manager._units["unit"]["future"].set()
        self.assertTrue(await self.manager._wait_for_unit("unit"))
        self.assertIn("unit", self.manager._units)
        self.assertNotIn("future", self.manager._units["unit"])

    async def test_stalled_unload_callback_is_cancelled_and_cleanup_still_runs(self):
        self.shorten_timeouts()
        cancelled = asyncio.Event()

        async def callback():
            try:
                await asyncio.Event().wait()
            finally:
                cancelled.set()

        self.manager._units["unit"]["on_unload"] = callback
        self.assertTrue(await self.manager._unload_unit("unit"))
        self.assertTrue(cancelled.is_set())
        self.assertEqual(self.manager._units, {})
        self.assertEqual(self.manager._custom_map, {})

    async def test_invoke_preserves_chat_and_reply_arguments(self):
        message = self.namespace["Message"]()
        message.chat_id = 123
        message.reply_to_msg_id = 456
        self.assertEqual(await self.manager._invoke_unit("unit", message), "sent")
        self.click.assert_awaited_once_with(123, reply_to=456)
        self.assertEqual(self.manager._error_events, {})

    async def test_invoke_accepts_explicit_reply_and_integer_chat(self):
        await self.manager._invoke_unit("unit", 123, reply_to=789)
        self.click.assert_awaited_once_with(123, reply_to=789)

    async def test_failed_query_releases_error_state(self):
        self.manager._client.inline_query.side_effect = ValueError("synthetic query failure")
        with self.assertRaisesRegex(Exception, "No query results"):
            await self.manager._invoke_unit("unit", 123)
        self.assertEqual(self.manager._error_events, {})

    async def test_bot_error_is_preserved_and_query_task_is_joined(self):
        entered = asyncio.Event()
        cancelled = asyncio.Event()

        async def query(*args):
            entered.set()
            try:
                await asyncio.Event().wait()
            finally:
                cancelled.set()

        self.manager._client.inline_query = query
        task = asyncio.create_task(self.manager._invoke_unit("unit", 123))
        await entered.wait()
        event = self.manager._error_events["unit"]
        self.manager._error_events["unit"] = ValueError("synthetic bot error")
        event.set()
        with self.assertRaisesRegex(ValueError, "synthetic bot error"):
            await task
        self.assertTrue(cancelled.is_set())
        self.assertEqual(self.manager._error_events, {})

    async def test_cancelled_invoke_joins_query_and_poller_tasks(self):
        before = asyncio.all_tasks()
        entered = asyncio.Event()
        cancelled = asyncio.Event()

        async def query(*args):
            entered.set()
            try:
                await asyncio.Event().wait()
            finally:
                cancelled.set()

        self.manager._client.inline_query = query
        task = asyncio.create_task(self.manager._invoke_unit("unit", 123))
        await entered.wait()
        task.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await task
        self.assertTrue(cancelled.is_set())
        self.assertEqual(self.manager._error_events, {})
        self.assertEqual(asyncio.all_tasks(), before)

    async def test_query_and_click_have_timeouts(self):
        self.shorten_timeouts()
        self.manager._client.inline_query = AsyncMock(
            side_effect=lambda *args: None
        )

        async def never(*args, **kwargs):
            await asyncio.Event().wait()

        self.manager._client.inline_query.side_effect = never
        with self.assertRaisesRegex(Exception, "No query results"):
            await self.manager._invoke_unit("unit", 123)
        self.manager._client.inline_query.side_effect = None
        self.manager._client.inline_query.return_value = [SimpleNamespace(click=never)]
        with self.assertRaises(asyncio.TimeoutError):
            await self.manager._invoke_unit("unit", 123)
        self.assertEqual(self.manager._error_events, {})


class InlineConstructorTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        InlineWaitTest.setUp(self)
        self.manager._units.clear()
        self.manager._custom_map.clear()
        ids = itertools.count()
        self.namespace.update({
            "contextlib": contextlib, "copy": copy, "functools": functools,
            "os": os, "time": time, "traceback": traceback, "urlparse": urlparse,
            "Event": asyncio.Event, "Placeholder": type("Placeholder", (), {}),
            "ChatSendInlineForbiddenError": type("InlineForbidden", (Exception,), {}),
            "main": SimpleNamespace(__name__="heroku.main"),
            "InlineMessage": lambda *args, **kwargs: SimpleNamespace(
                unit_id=kwargs["unit_id"] if kwargs else args[1]
            ),
            "utils": SimpleNamespace(
                rand=lambda length: f"id{next(ids)}",
                get_chat_id=lambda message: message.chat_id,
                get_topic=lambda message: None, escape_html=html.escape,
            ),
        })
        load_definition("heroku/inline/gallery.py", "ListGalleryHelper", self.namespace)
        for path, prefix, names in (
            ("heroku/inline/utils.py", "Utils", ("_normalize_markup", "_validate_markup")),
            ("heroku/inline/form.py", "Form", ("form",)),
            ("heroku/inline/list.py", "List", ("list",)),
            ("heroku/inline/gallery.py", "Gallery", ("gallery",)),
        ):
            bind_methods(type(self.manager), path, prefix, names, self.namespace)
        self.namespace.pop("list")  # Restore builtin list after extracting List.list.
        self.manager._markup_ttl = 86400
        self.manager._needs_premium_emoji_pre_edit = lambda text: False
        self.manager.sanitise_text = lambda text: text
        self.manager._find_caller_sec_map = lambda: 7
        self.manager._list_page = self.manager._gallery_page = AsyncMock()
        self.manager.translator = SimpleNamespace(getkey=lambda key: key)
        self.manager._db = SimpleNamespace(get=lambda *args: False)
        self.manager._client.send_message = AsyncMock()
        self.callback = AsyncMock()

    def construct(self, kind):
        kwargs = {"message": 123, "on_unload": self.callback, "force_me": True, "always_allow": [1]}
        if kind == "form":
            kwargs.update(text="test", reply_markup=[[{"text": "button", "callback": Mock()}]])
        elif kind == "list":
            kwargs["strings"] = ["first", "second"]
        else:
            kwargs["next_handler"] = ["https://example.invalid/image.jpg"]
        return getattr(self.manager, kind)(**kwargs)

    async def test_all_constructors_release_units_after_chosen_result_timeout(self):
        InlineWaitTest.shorten_timeouts(self)
        self.manager._invoke_unit = AsyncMock(return_value=SimpleNamespace(chat_id=1, id=2))
        for kind in ("form", "list", "gallery"):
            with self.subTest(kind=kind):
                self.assertFalse(await self.construct(kind))
                self.assertEqual(self.manager._units, {})
                self.assertEqual(self.manager._custom_map, {})
        self.assertEqual(self.callback.await_count, 3)

    async def test_all_constructors_release_units_after_invocation_cancellation(self):
        self.manager._invoke_unit = AsyncMock(side_effect=asyncio.CancelledError())
        for kind in ("form", "list", "gallery"):
            with self.subTest(kind=kind), self.assertRaises(asyncio.CancelledError):
                await self.construct(kind)
            self.assertEqual(self.manager._units, {})
            self.assertEqual(self.manager._custom_map, {})
        self.assertEqual(self.callback.await_count, 3)

    async def test_forbidden_inline_cleans_up_even_when_error_delivery_fails(self):
        self.manager._invoke_unit = AsyncMock(side_effect=self.namespace["ChatSendInlineForbiddenError"]())
        self.manager._client.send_message.side_effect = ValueError("synthetic response failure")
        for kind in ("form", "list", "gallery"):
            with self.subTest(kind=kind), self.assertRaisesRegex(ValueError, "response failure"):
                await self.construct(kind)
            self.assertEqual(self.manager._units, {})
            self.assertEqual(self.manager._custom_map, {})

    async def test_successful_constructors_keep_security_and_owned_callbacks(self):
        async def invoke(unit_id, message, **kwargs):
            unit = self.manager._units[unit_id]
            unit["inline_message_id"] = "chosen"
            unit["future"].set()
            return SimpleNamespace(chat_id=1, id=2)

        self.manager._invoke_unit = invoke
        for kind in ("form", "list", "gallery"):
            with self.subTest(kind=kind):
                result = await self.construct(kind)
                unit = self.manager._units[result.unit_id]
                self.assertEqual((unit["chat"], unit["message_id"]), (1, 2))
                self.assertEqual(unit["inline_message_id"], "chosen")
                self.assertEqual(unit["always_allow"], [1])
                self.assertTrue(unit["force_me"])
                self.assertEqual(unit["perms_map"], 7)
                self.assertNotIn("future", unit)
                for callback in self.manager._custom_map.values():
                    self.assertEqual(callback["unit_id"], result.unit_id)
                await self.manager._unload_unit(result.unit_id)
                self.assertEqual(self.manager._custom_map, {})


class TagsExtTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.Message = type("Message", (), {})
        self.namespace = {
            "re": re,
            "utils": SimpleNamespace(
                mime_type=lambda m: getattr(m, "_mime", "text/plain"),
                get_chat_id=lambda m: getattr(m, "chat_id", 0),
            ),
            "Message": self.Message,
        }
        self.tag_checks = load_definition(
            "heroku/dispatcher.py", "_TAG_CHECKS", self.namespace
        )
        self.namespace["_TAG_CHECKS"] = self.tag_checks
        self.namespace["ALL_TAGS"] = load_definition(
            "heroku/dispatcher.py", "ALL_TAGS", self.namespace
        )
        dispatcher_type = type("CommandDispatcher", (), {})
        dispatcher_type._handle_tags_ext = load_definition(
            "heroku/dispatcher.py",
            "CommandDispatcher._handle_tags_ext",
            self.namespace,
        )
        self.dispatcher = dispatcher_type()
        self.dispatcher._handle_command = AsyncMock()

    def message(self, **attrs):
        message = self.Message()
        message.raw_text = "hello world"
        for key, value in attrs.items():
            setattr(message, key, value)
        return message

    async def test_untagged_handlers_pass_without_command_pipeline(self):
        event = self.message(out=True)
        self.assertIsNone(
            await self.dispatcher._handle_tags_ext(event, SimpleNamespace())
        )
        self.dispatcher._handle_command.assert_not_awaited()

    async def test_out_tag_matches_only_outgoing_messages(self):
        handler = SimpleNamespace(out=True)
        outgoing = self.message(out=True)
        incoming = self.message(out=False)
        self.assertIsNone(await self.dispatcher._handle_tags_ext(outgoing, handler))
        self.assertEqual(
            await self.dispatcher._handle_tags_ext(incoming, handler), "out"
        )

    async def test_content_tags_use_the_module_level_checks(self):
        handler = SimpleNamespace(contains="world")
        matching = self.message(out=True)
        mismatching = self.message(out=True)
        mismatching.raw_text = "nope"
        self.assertIsNone(await self.dispatcher._handle_tags_ext(matching, handler))
        self.assertEqual(
            await self.dispatcher._handle_tags_ext(mismatching, handler), "contains"
        )

    async def test_mime_type_tags_are_evaluated(self):
        handler = SimpleNamespace(only_photos=True)
        photo = self.message(out=True)
        photo._mime = "image/jpeg"
        document = self.message(out=True)
        document._mime = "application/pdf"
        self.assertIsNone(await self.dispatcher._handle_tags_ext(photo, handler))
        self.assertEqual(
            await self.dispatcher._handle_tags_ext(document, handler), "only_photos"
        )

    async def test_no_commands_and_only_commands_delegate_to_the_pipeline(self):
        event = self.message(out=True)
        self.dispatcher._handle_command = AsyncMock(return_value=True)
        self.assertEqual(
            await self.dispatcher._handle_tags_ext(
                event, SimpleNamespace(no_commands=True)
            ),
            "no_commands",
        )
        self.dispatcher._handle_command.assert_awaited_once_with(event, watcher=True)

        self.dispatcher._handle_command = AsyncMock(return_value=False)
        self.assertEqual(
            await self.dispatcher._handle_tags_ext(
                event, SimpleNamespace(only_commands=True)
            ),
            "only_commands",
        )
        self.dispatcher._handle_command.assert_awaited_once_with(event, watcher=True)


class ApiProtectionTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.poison = Mock(
            side_effect=AssertionError("time.sleep must never block the event loop")
        )
        self.namespace = {
            "asyncio": asyncio,
            "collections": collections,
            "functools": functools,
            "io": io,
            "json": json,
            "logging": logging,
            "random": random,
            "re": re,
            "sys": sys,
            "time": SimpleNamespace(
                perf_counter=time.perf_counter, sleep=self.poison
            ),
            "typing": typing,
            "is_list_like": lambda value: isinstance(value, (list, tuple)),
            "find_call_chain": lambda: "test-chain",
            "logger": Mock(),
            "utils": SimpleNamespace(escape_html=html.escape),
            "TLRequest": object,
            "loader": SimpleNamespace(
                SelfUnload=type("SelfUnload", (Exception,), {})
            ),
        }
        self.module_type = type("APIRatelimiterMod", (), {})
        self.module_type._protected_call = load_definition(
            "heroku/modules/api_protection.py",
            "APIRatelimiterMod._protected_call",
            self.namespace,
        )
        self.mod = self.module_type()
        self.mod._ratelimiter = collections.deque()
        self.mod._suspend_until = 0
        self.mod._gate_until = 0
        self.mod._lock = False
        self.mod.config = {"time_sample": 15, "threshold": 100, "local_floodwait": 30}
        self.mod._db = SimpleNamespace(
            get_nocopy=lambda owner, key, default=None: False
        )
        self.mod.inline = SimpleNamespace(
            bot=SimpleNamespace(send_document=AsyncMock()),
            sanitise_text=lambda text: text,
        )
        self.mod.tg_id = 1
        self.mod.strings = {"warning": "Warning: {} prefix={prefix}"}
        self.mod.get_prefix = lambda: "."
        self.old_call = AsyncMock(return_value="response")

    @staticmethod
    def request():
        return type(
            "SendMessageRequest",
            (),
            {"__module__": "herokutl.tl.functions.messages"},
        )()

    async def call(self, request=None):
        return await self.mod._protected_call(
            self.old_call,
            object(),
            request or self.request(),
        )

    async def test_requests_are_tracked_without_blocking_sleep(self):
        self.assertEqual(await self.call(), "response")
        self.old_call.assert_awaited_once()
        self.assertEqual(len(self.mod._ratelimiter), 1)
        self.assertEqual(self.mod._ratelimiter[0][0], "SendMessageRequest")
        self.poison.assert_not_called()

    async def test_expired_samples_are_pruned_from_the_left(self):
        self.mod._ratelimiter.append(
            ("OldRequest", time.perf_counter() - 100, "old")
        )
        await self.call()
        self.assertEqual(len(self.mod._ratelimiter), 1)
        self.assertEqual(self.mod._ratelimiter[0][0], "SendMessageRequest")

    async def test_disabled_protection_skips_tracking(self):
        self.mod._db = SimpleNamespace(
            get_nocopy=lambda owner, key, default=None: True
        )
        await self.call()
        self.assertEqual(len(self.mod._ratelimiter), 0)
        self.old_call.assert_awaited_once()

    async def test_gate_waits_for_the_deadline_without_freezing_the_loop(self):
        self.mod._gate_until = time.perf_counter() + 0.05
        loop = asyncio.get_running_loop()
        started = loop.time()
        await self.call()
        self.assertGreaterEqual(loop.time() - started, 0.05)
        self.old_call.assert_awaited_once()

    async def test_threshold_triggers_the_report_and_the_local_gate(self):
        self.mod.config = {"time_sample": 15, "threshold": 0, "local_floodwait": 0}
        await self.call()
        self.mod.inline.bot.send_document.assert_awaited_once()
        self.assertFalse(self.mod._lock)
        self.old_call.assert_awaited_once()
        self.poison.assert_not_called()

    async def test_install_wraps_the_call_with_a_partial(self):
        namespace = dict(
            self.namespace, asyncio=SimpleNamespace(sleep=AsyncMock())
        )
        module_type = type("APIRatelimiterModInstall", (), {})
        module_type._install_protection = load_definition(
            "heroku/modules/api_protection.py",
            "APIRatelimiterMod._install_protection",
            namespace,
        )
        mod = module_type()
        mod._protected_call = Mock()

        # A plain function: Mock auto-creates the _heroku_overwritten
        # attribute and would falsely trigger the "already installed" guard
        async def plain_old_call(sender, request, ordered=False, **kwargs):
            return "response"

        client = SimpleNamespace(_call=plain_old_call)
        mod._client = client
        await mod._install_protection()
        wrapper = client._call
        self.assertIsInstance(wrapper, functools.partial)
        self.assertIs(wrapper.func, mod._protected_call)
        self.assertEqual(wrapper.args, (plain_old_call,))
        self.assertTrue(wrapper._heroku_overwritten)
        self.assertIs(client._old_call_rewritten, plain_old_call)


class ExceptionReportingTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.logger = Mock()
        self.namespace = {
            "sys": sys,
            "logger": self.logger,
            "contextlib": contextlib,
            "traceback": traceback,
            "utils": SimpleNamespace(escape_html=html.escape),
            "redact": lambda text: text,
            "main": SimpleNamespace(__name__="heroku.main"),
            "Message": type("Message", (), {}),
            "RPCError": type("RPCError", (Exception,), {}),
            "FloodWaitError": type("FloodWaitError", (Exception,), {}),
            # Guards against reintroducing an eager stack build: the caller
            # stack is captured cheaply inside find_caller instead
            "inspect": SimpleNamespace(
                stack=Mock(
                    side_effect=AssertionError(
                        "eager inspect.stack() is forbidden on this path"
                    )
                )
            ),
        }

    def load(self, name):
        dispatcher_type = type("CommandDispatcher", (), {})
        setattr(
            dispatcher_type,
            name,
            load_definition(
                "heroku/dispatcher.py", f"CommandDispatcher.{name}", self.namespace
            ),
        )
        dispatcher = dispatcher_type()
        return dispatcher, getattr(dispatcher, name)

    async def test_watcher_exc_reports_without_building_the_caller_stack(self):
        _, watcher_exc = self.load("watcher_exc")
        await watcher_exc(object())
        self.logger.exception.assert_called_once_with("Error running watcher")

    async def test_command_exc_reports_without_building_the_caller_stack(self):
        dispatcher, command_exc = self.load("command_exc")
        dispatcher._db = SimpleNamespace(
            get=lambda owner, key, default=None: False
        )  # inlinelogs off -> the plain-text branch
        message = SimpleNamespace(out=False, message=".cmd", reply=AsyncMock())
        await command_exc(None, message)
        self.logger.exception.assert_called_once_with("Command failed")
        message.reply.assert_awaited_once()


class ReverseLookupTest(unittest.TestCase):
    def setUp(self):
        self.namespace = {"itertools": itertools}
        utils_type = type("Utils", (), {})
        for name in ("_reverse_method_lookup", "_reset_reverse_lookup_cache"):
            setattr(
                utils_type,
                name,
                load_definition(
                    "heroku/inline/utils.py", f"Utils.{name}", self.namespace
                ),
            )
        self.manager = utils_type()
        self.manager._rev_lookup_cache = {}
        self.inline_handler = lambda: None
        self.callback_handler = lambda: None
        self.manager._allmodules = SimpleNamespace(
            inline_handlers={"inl": self.inline_handler},
            callback_handlers={"cb": self.callback_handler},
        )

    def empty_tables(self):
        self.manager._allmodules = SimpleNamespace(
            inline_handlers={}, callback_handlers={}
        )

    def test_lookups_resolve_names_from_both_tables(self):
        self.assertEqual(
            self.manager._reverse_method_lookup(self.inline_handler), "inl"
        )
        self.assertEqual(
            self.manager._reverse_method_lookup(self.callback_handler), "cb"
        )
        self.assertIsNone(self.manager._reverse_method_lookup(lambda: None))

    def test_repeated_lookups_are_served_from_the_cache(self):
        self.manager._reverse_method_lookup(self.inline_handler)
        # The tables are gone, but the cached identity still resolves
        self.empty_tables()
        self.assertEqual(
            self.manager._reverse_method_lookup(self.inline_handler), "inl"
        )

    def test_cache_reset_forgets_resolved_names(self):
        self.manager._reverse_method_lookup(self.inline_handler)
        self.manager._reset_reverse_lookup_cache()
        self.empty_tables()
        self.assertIsNone(self.manager._reverse_method_lookup(self.inline_handler))

    def test_cache_size_stays_bounded(self):
        for _ in range(600):
            self.manager._reverse_method_lookup(lambda: None)
        self.assertLessEqual(len(self.manager._rev_lookup_cache), 513)


class TopicGuesserTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.Message = type("Message", (), {})
        self.TopicDeletedError = type("TopicDeletedError", (Exception,), {})
        self.namespace = {
            "asyncio": asyncio,
            "inspect": inspect,
            "sys": sys,
            "typing": typing,
            "logger": Mock(),
            "Message": self.Message,
            "TopicDeletedError": self.TopicDeletedError,
            "EntityLike": object,
        }
        client_type = type("CustomTelegramClient", (), {})
        bind_methods(
            client_type,
            "heroku/tl_cache.py",
            "CustomTelegramClient",
            (
                "_capture_caller_frames",
                "_find_message_obj_in_frame",
                "_find_message_obj_in_stack",
                "_find_topic_in_stack",
                "_topic_guesser",
            ),
            self.namespace,
            static=("_capture_caller_frames", "_find_message_obj_in_frame"),
        )
        self.client = client_type()
        self.client.get_entity = AsyncMock(return_value=SimpleNamespace(id=42))

    def forum_message(self, channel_id=42, topic_id=77):
        message = self.Message()
        message.reply_to = SimpleNamespace(
            forum_topic=True,
            reply_to_top_id=None,
            reply_to_msg_id=topic_id,
        )
        message.peer_id = SimpleNamespace(channel_id=channel_id)
        return message

    @staticmethod
    def frame_with(**locals_):
        return SimpleNamespace(f_locals=locals_)

    def test_capture_caller_frames_returns_plain_frames(self):
        captured = {}

        def command_like():
            local_marker = object()
            captured["frames"] = self.client._capture_caller_frames()
            captured["marker"] = local_marker

        command_like()
        frames = captured["frames"]
        self.assertTrue(frames)
        self.assertEqual(frames[0].f_code.co_name, "command_like")
        self.assertIs(frames[0].f_locals["local_marker"], captured["marker"])
        self.assertTrue(frames[1].f_code.co_name.startswith("test_"))
        for frame in frames:
            self.assertNotIsInstance(frame, inspect.FrameInfo)

    def test_find_message_obj_in_frame_matches_only_topic_messages(self):
        message = self.forum_message()
        frame = self.frame_with(message=message, noise="value")
        self.assertIs(self.client._find_message_obj_in_frame(42, frame), message)
        self.assertIsNone(self.client._find_message_obj_in_frame(43, frame))
        message.reply_to = SimpleNamespace(forum_topic=False)
        self.assertIsNone(self.client._find_message_obj_in_frame(42, frame))

    async def test_find_message_in_stack_returns_first_match(self):
        first = self.forum_message(topic_id=1)
        second = self.forum_message(topic_id=2)
        stack = [
            self.frame_with(),
            self.frame_with(message=first),
            self.frame_with(message=second),
        ]
        self.assertIs(await self.client._find_message_obj_in_stack(42, stack), first)
        self.client.get_entity.assert_awaited_once()

    async def test_find_topic_in_stack_resolves_the_reply_target(self):
        message = self.forum_message(topic_id=77)
        message.reply_to.reply_to_top_id = 99
        stack = [self.frame_with(message=message)]
        self.assertEqual(await self.client._find_topic_in_stack(42, stack), 99)
        message.reply_to.reply_to_top_id = None
        self.assertEqual(await self.client._find_topic_in_stack(42, stack), 77)

    async def test_successful_send_never_touches_the_stack(self):
        class Poison(list):
            def __iter__(self):
                raise AssertionError("stack must not be touched on success")

            def __len__(self):
                raise AssertionError("stack must not be touched on success")

        native = AsyncMock(return_value="sent")
        self.assertEqual(
            await self.client._topic_guesser(native, Poison(), 42, message="hi"),
            "sent",
        )
        native.assert_awaited_once_with(42, message="hi")

    async def test_topic_deleted_retries_with_the_guessed_topic(self):
        native = AsyncMock(side_effect=[self.TopicDeletedError(), "sent"])
        seen = {}

        async def find_topic(chat, stack):
            seen["chat"] = chat
            seen["stack"] = stack
            return 55

        self.client._find_topic_in_stack = find_topic
        self.assertEqual(
            await self.client._topic_guesser(native, [self.frame_with()], 42),
            "sent",
        )
        self.assertEqual(native.await_count, 2)
        self.assertEqual(seen["chat"], 42)
        self.assertEqual(native.call_args.kwargs["reply_to"], 55)

    async def test_topic_deleted_without_topic_reraises(self):
        native = AsyncMock(side_effect=self.TopicDeletedError())
        self.client._find_topic_in_stack = AsyncMock(return_value=None)
        with self.assertRaises(self.TopicDeletedError):
            await self.client._topic_guesser(native, [], 42)

    async def test_no_retry_guard_skips_the_lookup(self):
        native = AsyncMock(side_effect=self.TopicDeletedError())
        self.client._find_topic_in_stack = AsyncMock()
        with self.assertRaises(self.TopicDeletedError):
            await self.client._topic_guesser(native, [], 42, _topic_no_retry=True)
        self.client._find_topic_in_stack.assert_not_awaited()

    async def test_full_retry_finds_the_message_in_captured_frames(self):
        async def command_like():
            message = self.forum_message(topic_id=77)

            async def native(chat, **kwargs):
                if "reply_to" not in kwargs:
                    raise self.TopicDeletedError()
                return "sent"

            return await self.client._topic_guesser(
                native,
                self.client._capture_caller_frames(),
                42,
            )

        self.assertEqual(await command_like(), "sent")


class TerminalLifecycleTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        platform_ns = {"math": math}
        load_definition("heroku/utils/platform.py", "format_duration", platform_ns)
        load_definition("heroku/utils/platform.py", "get_duration_units", platform_ns)
        self.clock = SimpleNamespace(
            monotonic=Mock(return_value=100),
            time=time.time,
            perf_counter=time.perf_counter,
        )
        self.namespace = {
            "__name__": "_ratko_terminal_tests", "asyncio": asyncio, "codecs": codecs,
            "contextlib": contextlib, "functools": functools, "inspect": inspect,
            "os": os, "re": re, "shlex": shlex, "signal": signal,
            "time": self.clock, "logger": Mock(), "STREAM_BUFFER_LIMIT": 64 * 1024,
            "utils": SimpleNamespace(
                rand=Mock(return_value="password-token"), escape_html=html.escape,
                get_chat_id=lambda message: message.chat_id,
                ensure_child_watcher=Mock(), get_base_dir=lambda: str(ROOT),
                answer=AsyncMock(),
                format_duration=platform_ns["format_duration"],
                get_duration_units=platform_ns["get_duration_units"],
            ),
            "loader": SimpleNamespace(
                Module=type("Module", (), {}),
                ModuleConfig=lambda *args: {"FLOOD_WAIT_PROTECT": 0, "command_protect": True},
                ConfigValue=lambda *args, **kwargs: None,
                validators=SimpleNamespace(Integer=Mock(), Boolean=Mock()),
            ),
        }
        for name in (
            "hash_msg", "sudo_stdin_command", "read_stream", "MessageEditor",
            "SudoMessageEditor", "InlineMessageEditor", "TerminalMod",
        ):
            load_definition("heroku/modules/terminal.py", name, self.namespace)
        self.terminal = self.namespace["TerminalMod"]()
        manager_type = type("InlineManager", (), {})
        bind_methods(
            manager_type, "heroku/inline/utils.py", "Utils", ("_unload_unit",),
            self.namespace,
        )
        self.terminal.inline = manager_type()
        self.terminal.inline._units = {}
        self.terminal.inline._custom_map = {}
        self.terminal.inline._markup_ttl = 86400
        self.terminal.strings = {
            "running": "{}", "finished": "{}", "stdout": " stdout: ",
            "stderr": " stderr: ", "end": " end", "time_exec": "{}",
            "sudo_password_retry": "retry", "sudo_password_required": "required",
            "exec_error": "error: {}", "exec_running": "running",
        }

    def editor(self):
        return self.namespace["InlineMessageEditor"](
            SimpleNamespace(edit=AsyncMock()), "example", self.terminal.strings,
            self.terminal.config,
        )

    async def test_output_keeps_only_a_bounded_tail(self):
        stream = asyncio.StreamReader()
        stream.feed_data(b"x" * 200000 + b"end")
        stream.feed_eof()
        snapshots = []

        async def update(data, **kwargs):
            snapshots.append((data, kwargs))

        await self.namespace["read_stream"](update, stream, 0, report_offset=True)
        output, metadata = snapshots[-1]
        self.assertEqual(len(output), 64 * 1024)
        self.assertTrue(output.endswith("end"))
        self.assertEqual(metadata["offset"] + len(output), 200003)

    async def test_utf8_characters_split_between_reads_are_preserved(self):
        stream = SimpleNamespace(read=AsyncMock(side_effect=[b"a\xd0", b"\xb1\xf0\x9f", b"\x98\x80", b""]))
        update = AsyncMock()
        await self.namespace["read_stream"](update, stream, 0)
        update.assert_awaited_once_with("aб😀")

    async def test_truncated_utf8_at_eof_is_reported(self):
        stream = SimpleNamespace(read=AsyncMock(side_effect=[b"a\xd0", b""]))
        update = AsyncMock()
        await self.namespace["read_stream"](update, stream, 0)
        update.assert_awaited_once_with("a�")

    def test_pending_commands_have_a_ttl_and_count_limit(self):
        self.terminal.INLINE_PENDING_LIMIT = 2
        for uid in ("old", "second", "third"):
            self.terminal._remember_inline_command(uid, "example")
        self.assertEqual(list(self.terminal._inline_pending), ["second", "third"])
        self.assertNotIn("old", self.terminal._inline_pending_deadlines)
        self.clock.monotonic.return_value = 401
        self.terminal._prune_inline_pending()
        self.assertEqual(self.terminal._inline_pending, {})
        self.assertEqual(self.terminal._inline_pending_deadlines, {})

    async def test_unit_unload_releases_the_editor_and_output(self):
        editor = self.editor()
        editor.stdout = editor.stderr = "retained output"
        self.terminal._register_inline_session("unit", "inline-id")
        self.terminal._track_inline_session("unit", editor)
        self.assertIn("ttl", self.terminal.inline._units["unit"])
        await self.terminal.inline._unload_unit("unit")
        self.assertEqual(self.terminal._inline_sessions, {})
        self.assertIsNone(editor.form)
        self.assertEqual(editor.stdout + editor.stderr, "")

    async def test_idle_session_limit_preserves_active_and_recent_sessions(self):
        self.terminal.INLINE_IDLE_LIMIT = 1
        for uid, rc, age in (("old", 0, 1), ("recent", 0, 2), ("active", None, 0)):
            editor = self.editor()
            editor.rc, editor.last_activity = rc, age
            self.terminal._register_inline_session(uid, uid)
            self.terminal._track_inline_session(uid, editor)
        await self.terminal._cleanup_terminal_state()
        self.assertEqual(set(self.terminal._inline_sessions), {"recent", "active"})
        self.assertNotIn("old", self.terminal.inline._units)

    async def test_orphaned_sessions_are_released(self):
        editor = self.editor()
        self.terminal._track_inline_session("orphan", editor)
        await self.terminal._cleanup_terminal_state()
        self.assertEqual(self.terminal._inline_sessions, {})
        self.assertIsNone(editor.form)

    def test_password_prompt_position_uses_the_absolute_stream_offset(self):
        editor = self.editor()
        editor.process = SimpleNamespace(returncode=None)
        editor.stderr = "[heroku-sudo] password:"
        editor.observe_password_prompt(offset=100000)
        self.assertEqual(editor._auth_notice, "required")
        editor.waiting_password = False
        editor.observe_password_prompt(offset=100000)
        self.assertFalse(editor.waiting_password)
        editor.observe_password_prompt(offset=100100)
        self.assertTrue(editor.waiting_password)
        self.assertEqual(editor._auth_notice, "retry")

    async def test_running_session_cannot_be_started_twice(self):
        editor = self.editor()
        self.terminal._inline_sessions["unit"] = editor
        self.terminal.create_task = Mock()
        await self.terminal.inline__continue_input(None, "more", "unit")
        self.terminal.create_task.assert_not_called()
        editor.rc = 0
        editor.process = SimpleNamespace(returncode=0)
        await self.terminal.inline__continue_input(None, "more", "unit")
        self.terminal.create_task.assert_not_called()

    async def test_completed_session_can_still_be_continued(self):
        editor = self.editor()
        editor.rc = 0
        self.terminal._inline_sessions["unit"] = editor
        coroutines = []
        self.terminal.create_task = lambda coroutine: coroutines.append(coroutine)
        await self.terminal.inline__continue_input(None, "more", "unit")
        self.assertEqual(editor.command, "example more")
        self.assertIsNone(editor.rc)
        self.assertEqual(len(coroutines), 1)
        coroutines[0].close()

    async def test_failed_continuation_does_not_leave_a_stranded_session(self):
        editor = self.editor()
        editor.rc = 0
        editor.form.edit.side_effect = ValueError("synthetic edit failure")
        self.terminal._register_inline_session("unit", "inline-id")
        self.terminal._track_inline_session("unit", editor)
        with self.assertRaisesRegex(ValueError, "synthetic edit failure"):
            await self.terminal.inline__continue_input(None, "more", "unit")
        self.assertEqual(self.terminal._inline_sessions, {})
        self.assertEqual(self.terminal.inline._units, {})

    async def test_stop_process_escalates_from_term_to_kill(self):
        process = SimpleNamespace(pid=123, returncode=None, wait=AsyncMock())
        process.wait.side_effect = [asyncio.TimeoutError(), -9]
        with patch.object(os, "killpg") as kill:
            await self.terminal._stop_process(process)
        self.assertEqual([call.args[1] for call in kill.call_args_list], [signal.SIGTERM, signal.SIGKILL])

    async def test_stop_group_also_stops_children_after_the_shell_exits(self):
        process = SimpleNamespace(pid=123, returncode=0, wait=AsyncMock(return_value=0))
        with patch.object(os, "killpg") as kill:
            await self.terminal._stop_process(process, stop_group=True)
        self.assertEqual([call.args[1] for call in kill.call_args_list], [signal.SIGTERM, signal.SIGKILL])

    async def test_finished_process_is_not_signalled_during_normal_cleanup(self):
        process = SimpleNamespace(pid=123, returncode=0)
        with patch.object(os, "killpg") as kill:
            await self.terminal._stop_process(process)
        kill.assert_not_called()

    async def test_reader_failure_cancels_and_joins_the_other_stream(self):
        entered = asyncio.Event()
        cancelled = asyncio.Event()

        async def read(callback, stream, delay, **kwargs):
            if stream == "stdout":
                await entered.wait()
                raise ValueError("synthetic reader failure")
            entered.set()
            try:
                await asyncio.Event().wait()
            finally:
                cancelled.set()

        self.namespace["read_stream"] = read
        with self.assertRaisesRegex(ValueError, "synthetic reader failure"):
            await self.terminal._read_process_output(
                SimpleNamespace(stdout="stdout", stderr="stderr"), self.editor()
            )
        self.assertTrue(cancelled.is_set())

    async def test_custom_editors_without_offset_arguments_still_work(self):
        stderr = []

        async def update_stderr(output):
            stderr.append(output)

        process = SimpleNamespace(stdout=asyncio.StreamReader(), stderr=asyncio.StreamReader())
        process.stdout.feed_eof()
        process.stderr.feed_data(b"custom error output")
        process.stderr.feed_eof()
        editor = SimpleNamespace(update_stdout=AsyncMock(), update_stderr=update_stderr)
        await self.terminal._read_process_output(process, editor)
        self.assertEqual(stderr, ["custom error output"])

    async def test_cancelled_command_releases_active_process_and_editor(self):
        process = SimpleNamespace(pid=123, returncode=None)
        editor = self.editor()
        entered = asyncio.Event()

        async def read(*args):
            entered.set()
            await asyncio.Event().wait()

        self.terminal._read_process_output = read
        self.terminal._stop_process = AsyncMock()
        with patch.object(asyncio, "create_subprocess_exec", AsyncMock(return_value=process)):
            task = asyncio.create_task(
                self.terminal.run_command(SimpleNamespace(chat_id=1, id=2), "example", editor)
            )
            await entered.wait()
            self.assertEqual(self.terminal.activecmds, {"1/2": process})
            task.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await task
        self.assertEqual(self.terminal.activecmds, {})
        self.assertIsNone(editor.process)
        self.terminal._stop_process.assert_awaited_once_with(process, stop_group=True)

    async def test_cancelled_inline_command_releases_process(self):
        process = SimpleNamespace(pid=123, returncode=-15)
        editor = self.editor()
        self.terminal._read_process_output = AsyncMock(side_effect=asyncio.CancelledError())
        self.terminal._stop_process = AsyncMock()
        with patch.object(asyncio, "create_subprocess_exec", AsyncMock(return_value=process)):
            with self.assertRaises(asyncio.CancelledError):
                await self.terminal._run_inline("example", editor)
        self.assertIsNone(editor.process)
        self.assertEqual(editor.rc, -15)
        self.terminal._stop_process.assert_awaited_once_with(process, stop_group=True)

    async def test_cleanup_error_still_releases_editor_process_reference(self):
        process = SimpleNamespace(pid=123, returncode=None)
        editor = self.editor()
        self.terminal._read_process_output = AsyncMock(side_effect=asyncio.CancelledError())
        self.terminal._stop_process = AsyncMock(side_effect=ValueError("synthetic stop failure"))
        with patch.object(asyncio, "create_subprocess_exec", AsyncMock(return_value=process)):
            with self.assertRaisesRegex(ValueError, "synthetic stop failure"):
                await self.terminal._run_inline("example", editor)
        self.assertIsNone(editor.process)
        self.assertEqual(editor.rc, 1)

    async def test_module_unload_stops_commands_and_releases_all_session_state(self):
        editor = self.editor()
        editor.process = Mock(returncode=None)
        self.terminal._register_inline_session("unit", "inline-id")
        self.terminal._track_inline_session("unit", editor)
        self.terminal._remember_inline_command("pending", "example")
        self.terminal.activecmds["command"] = editor.process
        self.terminal._stop_process = AsyncMock()
        await self.terminal.on_unload()
        self.terminal._stop_process.assert_awaited_once()
        self.assertEqual(self.terminal.activecmds, {})
        self.assertEqual(self.terminal._inline_pending, {})
        self.assertEqual(self.terminal._inline_pending_deadlines, {})
        self.assertEqual(self.terminal._inline_sessions, {})
        self.assertEqual(self.terminal.inline._units, {})

    async def test_real_subprocess_is_reaped_when_stopped(self):
        process = await asyncio.create_subprocess_exec(
            sys.executable, "-c", "import time; time.sleep(30)", start_new_session=True,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE,
        )
        try:
            await self.terminal._stop_process(process)
            self.assertIsNotNone(process.returncode)
        finally:
            if process.returncode is None:
                process.kill()
                await process.wait()


if __name__ == "__main__":
    unittest.main()
