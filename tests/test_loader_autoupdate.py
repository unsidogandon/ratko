"""LoaderMod boot-time module auto-reinstall gate, .dlmod persistence, and FHeta compatibility tests."""

import asyncio
import shutil
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock, patch

import requests

# inline.core participates in a pre-existing import cycle that is only
# resolved when heroku.main is imported first (as the entry point does)
import heroku.main  # noqa: F401
from heroku import loader as core_loader
from heroku.modules import loader as loader_module


class FakeDB:
    def __init__(self, values=None):
        self.values = dict(values or {})
        self.set_calls = []

    def get(self, owner, key, default=None):
        return self.values.get((owner, key), default)

    def set(self, owner, key, value):
        self.set_calls.append((owner, key, value))
        self.values[(owner, key)] = value


class FakeSettings:
    def __init__(self, aliases=None):
        self.aliases = dict(aliases or {})

    def get(self, key, default=None):
        return self.aliases if key == "aliases" else default

    def set(self, key, value):
        if key == "aliases":
            self.aliases = value


class CallableStrings(dict):
    def __call__(self, key):
        return self[key]


def make_modules_registry(db=None, tg_id=1):
    allmodules = object.__new__(core_loader.Modules)
    allmodules.commands = {}
    allmodules._command_handlers = {}
    allmodules.inline_handlers = {}
    allmodules.callback_handlers = {}
    allmodules.aliases = {}
    allmodules.modules = []
    allmodules.libraries = []
    allmodules.watchers = []
    allmodules._core_commands = []
    allmodules._alias_index = {}
    allmodules._tables_dirty = False
    allmodules.allclients = []
    allmodules.client = SimpleNamespace(
        tg_id=tg_id,
        dispatcher=SimpleNamespace(raw_handlers=[]),
        list_event_handlers=lambda: [],
        heroku_entity_cache={},
        get_entity=AsyncMock(),
        force_get_entity=AsyncMock(),
    )
    allmodules._db = db if db is not None else FakeDB()
    allmodules.db = allmodules._db
    allmodules.translator = SimpleNamespace(
        load_module_translations=AsyncMock(return_value={})
    )
    allmodules.secure_boot = False
    allmodules._ready_event = None
    allmodules.inline = SimpleNamespace(
        init_complete=True,
        bot_username="test_bot",
        _reset_reverse_lookup_cache=Mock(),
        register_bot_update_handler=Mock(),
        unregister_bot_update_handler=Mock(),
        form=AsyncMock(),
    )
    allmodules.register_inline_stuff = Mock()
    allmodules.register_watchers = Mock()
    allmodules.register_raw_handlers = Mock()
    allmodules.register_bot_update_handlers = Mock()
    allmodules.unregister_watchers = Mock()
    allmodules.unregister_raw_handlers = Mock()
    allmodules.unregister_bot_update_handlers = Mock()
    allmodules.unregister_inline_stuff = Mock()
    allmodules.unregister_event_handlers = Mock()
    return allmodules


def make_real_loader_mod(allmodules, db=None, *, auto_update=False, settings=None, updater=None):
    db = db if db is not None else allmodules._db
    mod = object.__new__(loader_module.LoaderMod)
    mod.fully_loaded = False
    mod._secure_boot = False
    mod._links_cache = {}
    mod._storage = SimpleNamespace(fetch=AsyncMock())
    mod._autosave_idle_ticks = 0
    mod._config_autosaver = None
    mod._db = db
    mod.db = db
    mod._client = allmodules.client
    mod.client = allmodules.client
    mod.allmodules = allmodules
    mod.inline = allmodules.inline
    mod.__origin__ = "<core>"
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
    mod.strings = CallableStrings(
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
            "installing_all_from_repo": "installing_all",
            "installed_all_from_repo": "installed_all",
            "dlm_all_from_repo_error_nomods": "nomods",
            "dlm_all_from_repo_error_somemods": "somemods",
        }
    )
    mod._settings = settings if settings is not None else FakeSettings()
    mod._updater = updater

    def lookup(name):
        lowered = name.lower()
        if lowered == "settings":
            return mod._settings
        if lowered == "updater" and mod._updater is not None:
            return mod._updater
        if lowered in ("loader", "loadermod"):
            for m in allmodules.modules:
                if m.__class__.__name__.lower() == "loadermod":
                    return m
            return mod
        raise AttributeError(name)

    mod.lookup = lookup
    mod.get_prefix = lambda: "."
    return mod


def make_loader_mod(todo, auto_update, secure_boot=False):
    mod = object.__new__(loader_module.LoaderMod)
    mod._db = FakeDB({("heroku.loader", "secure_boot"): secure_boot})
    mod.config = {"auto_update_modules": auto_update}
    mod.download_and_install = AsyncMock(return_value=0)
    mod.update_modules_in_db = Mock()
    mod._get_modules_to_load = AsyncMock(return_value=todo)
    mod.fully_loaded = False
    mod.allmodules = Mock(add_alias=Mock(return_value=True))
    mod._settings = FakeSettings()

    def lookup(name):
        if name == "settings":
            return mod._settings
        # _update_modules suppresses AttributeError for missing Updater
        raise AttributeError(name)

    mod.lookup = lookup
    return mod


class AutoUpdateModulesGateTest(unittest.IsolatedAsyncioTestCase):
    async def test_disabled_skips_download_and_db_map_update(self):
        todo = {"WhoisMod": "https://example.com/whois.py"}
        mod = make_loader_mod(todo, auto_update=False)

        await mod._update_modules()

        mod.download_and_install.assert_not_called()
        mod.update_modules_in_db.assert_not_called()
        self.assertTrue(mod.fully_loaded)
        # Aliases are still re-applied (same as with an empty map before)
        self.assertEqual(mod._settings.aliases, {})

    async def test_enabled_reinstalls_from_links(self):
        todo = {"WhoisMod": "https://example.com/whois.py"}
        mod = make_loader_mod(todo, auto_update=True)

        await mod._update_modules()

        mod.download_and_install.assert_awaited_once_with(
            "https://example.com/whois.py", name="WhoisMod", boot_update=True
        )
        mod.update_modules_in_db.assert_called_once()
        self.assertTrue(mod.fully_loaded)

    async def test_secure_boot_wins_even_when_enabled(self):
        mod = make_loader_mod(
            {"WhoisMod": "https://example.com/whois.py"},
            auto_update=True,
            secure_boot=True,
        )

        await mod._update_modules()

        mod.download_and_install.assert_not_called()
        mod.update_modules_in_db.assert_not_called()
        self.assertIn(("heroku.loader", "secure_boot", False), mod._db.set_calls)
        self.assertTrue(mod._secure_boot)

    async def test_enabled_with_empty_map_downloads_nothing(self):
        mod = make_loader_mod({}, auto_update=True)

        await mod._update_modules()

        mod.download_and_install.assert_not_called()
        mod.update_modules_in_db.assert_called_once()


class AutoUpdateConfigDefaultTest(unittest.TestCase):
    def test_config_default_is_off(self):
        mod = object.__new__(loader_module.LoaderMod)
        mod.strings = {"name": "Loader"}
        loader_module.LoaderMod.__init__(mod)
        self.assertIs(mod.config["auto_update_modules"], False)


class DlmodPersistenceAndDbSyncTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.tmpdir = tempfile.mkdtemp(prefix="ratko-dlmod-persist-")
        self.addCleanup(shutil.rmtree, self.tmpdir, True)

    def _cleanup_module(self, mod):
        py_mod = getattr(mod, "__python_module__", None)
        if py_mod is not None:
            sys.modules.pop(py_mod.__name__, None)

    async def test_dlmod_persists_to_disk_and_restores_url_origin_under_autoupdate_false(self):
        source = (
            "from heroku import loader\n"
            "class DlmodDiskSampleMod(loader.Module):\n"
            "    strings = {'name': 'DlmodDiskSample'}\n"
            "    async def samplecmd(self, message):\n"
            "        return 'ok'\n"
        )
        url = "https://example.com/dlmod_disk_sample.py"
        db = FakeDB()
        allmodules = make_modules_registry(db, tg_id=77)
        loader_mod = make_real_loader_mod(allmodules, db, auto_update=False)
        loader_mod._storage = SimpleNamespace(fetch=AsyncMock(return_value=source))

        with patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir):
            res = await loader_mod.download_and_install(url)
            self.assertEqual(res, loader_module.MODULE_LOADING_SUCCESS)

            saved_path = Path(self.tmpdir) / "DlmodDiskSampleMod_77.py"
            self.assertTrue(saved_path.exists())
            self.assertEqual(saved_path.read_text(encoding="utf-8"), source)
            self.assertEqual(
                db.get("LoaderMod", "loaded_modules"),
                {"DlmodDiskSampleMod": url},
            )
            for mod in list(allmodules.modules):
                self._cleanup_module(mod)

            # Simulate restart under auto_update_modules=False
            fresh_allmodules = make_modules_registry(db, tg_id=77)
            loaded = await fresh_allmodules._register_modules([saved_path], "<file>")
            self.assertEqual(len(loaded), 1)
            restarted_mod = loaded[0]
            self.addCleanup(self._cleanup_module, restarted_mod)
            self.assertEqual(restarted_mod.__origin__, url)
            self.assertEqual(
                sys.modules[type(restarted_mod).__module__].__loader__.get_source(None),
                source,
            )

            # Subsequent update_modules_in_db preserves URL entries (including offline entries)
            db.set(
                "LoaderMod",
                "loaded_modules",
                {
                    "DlmodDiskSampleMod": url,
                    "OfflineMod": "https://example.com/offline.py",
                },
            )
            fresh_loader = make_real_loader_mod(fresh_allmodules, db, auto_update=False)
            fresh_loader.update_modules_in_db()
            self.assertEqual(
                db.get("LoaderMod", "loaded_modules"),
                {
                    "DlmodDiskSampleMod": url,
                    "OfflineMod": "https://example.com/offline.py",
                },
            )

    async def test_early_dlmod_and_dlmall_sync_db_even_before_fully_loaded(self):
        db = FakeDB()
        allmodules = make_modules_registry(db, tg_id=1)
        loader_mod = make_real_loader_mod(allmodules, db)
        loader_mod.fully_loaded = False
        loader_mod.update_modules_in_db = Mock()

        # Single .dlmod before fully_loaded
        loader_mod.download_and_install = AsyncMock(
            return_value=loader_module.MODULE_LOADING_SUCCESS
        )
        with patch.object(loader_module.utils, "answer", AsyncMock()):
            await loader_mod.dlmod(".dlmod https://example.com/a.py")
        loader_mod.update_modules_in_db.assert_called_once()

        # Batch .dlmod before fully_loaded
        loader_mod.update_modules_in_db.reset_mock()
        with patch.object(loader_module.utils, "answer", AsyncMock()):
            await loader_mod.dlmod(
                ".dlmod https://example.com/a.py https://example.com/b.py"
            )
        loader_mod.update_modules_in_db.assert_called_once()

        # _inline__install_all_from_repo before fully_loaded
        loader_mod.update_modules_in_db.reset_mock()
        loader_mod._get_repo = AsyncMock(return_value=["mod_one"])
        call = SimpleNamespace(edit=AsyncMock())
        await loader_mod._inline__install_all_from_repo(call, "https://example.com/repo")
        loader_mod.update_modules_in_db.assert_called_once()


class FhetaCompatibilityTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.tmpdir = tempfile.mkdtemp(prefix="ratko-fheta-compat-")
        self.addCleanup(shutil.rmtree, self.tmpdir, True)

    def _cleanup_module(self, mod):
        py_mod = getattr(mod, "__python_module__", None)
        if py_mod is not None:
            sys.modules.pop(py_mod.__name__, None)

    async def test_fheta_persist_install_detaches_from_db_and_stays_detached(self):
        fheta_source = (
            "from heroku import loader\n"
            "class FHetaPersistSimMod(loader.Module):\n"
            "    strings = {'name': 'FHetaPersistSim'}\n"
            "    async def client_ready(self):\n"
            "        self.__origin__ = '<file>'\n"
            "        loaded = dict(self._db.get('LoaderMod', 'loaded_modules', {}))\n"
            "        loaded.pop(self.__class__.__name__, None)\n"
            "        self._db.set('LoaderMod', 'loaded_modules', loaded)\n"
        )
        url = "https://example.com/fheta.py"
        db = FakeDB(
            {
                (
                    "LoaderMod",
                    "loaded_modules",
                ): {
                    "FHetaPersistSimMod": url,
                    "KeepOtherMod": "https://example.com/other.py",
                }
            }
        )
        allmodules = make_modules_registry(db, tg_id=42)
        loader_mod = make_real_loader_mod(allmodules, db)
        loader_mod._storage = SimpleNamespace(fetch=AsyncMock(return_value=fheta_source))

        with patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir):
            res = await loader_mod.download_and_install(url)
            self.assertEqual(res, loader_module.MODULE_LOADING_SUCCESS)
            for mod in allmodules.modules:
                self.addCleanup(self._cleanup_module, mod)

            # save_module_fs must skip because __origin__ became '<file>'
            self.assertFalse(
                (Path(self.tmpdir) / "FHetaPersistSimMod_42.py").exists()
            )
            # update_modules_in_db must keep FHeta detached while preserving KeepOtherMod
            loader_mod.update_modules_in_db()
            self.assertEqual(
                db.get("LoaderMod", "loaded_modules"),
                {"KeepOtherMod": "https://example.com/other.py"},
            )

    async def test_fheta_load_source_detaches_old_url_skips_get_entity_and_runs_requires(self):
        source_with_requires = (
            "# meta developer: @fhetadev\n"
            "# requires: demo-pkg\n"
            "from heroku import loader\n"
            "class ReplacedByFhetaMod(loader.Module):\n"
            "    strings = {'name': 'ReplacedByFheta'}\n"
        )
        db = FakeDB(
            {
                (
                    "LoaderMod",
                    "loaded_modules",
                ): {
                    "ReplacedByFhetaMod": "https://example.com/old_dlmod.py",
                    "UntouchedMod": "https://example.com/untouched.py",
                }
            }
        )
        allmodules = make_modules_registry(db, tg_id=99)
        loader_mod = make_real_loader_mod(allmodules, db)
        loader_mod.install_requirements = AsyncMock(return_value=True)

        with patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir):
            ok = await loader_mod.load_module(
                source_with_requires,
                None,
                origin="<string>",
                save_fs=True,
            )
            self.assertTrue(ok)
            for mod in allmodules.modules:
                self.addCleanup(self._cleanup_module, mod)

            # # requires: ran because boot_update=False
            loader_mod.install_requirements.assert_awaited_once_with(["demo-pkg"])
            # Disk copy written
            self.assertTrue((Path(self.tmpdir) / "ReplacedByFhetaMod_99.py").exists())
            # Old URL detached from DB, other URLs preserved
            self.assertEqual(
                db.get("LoaderMod", "loaded_modules"),
                {"UntouchedMod": "https://example.com/untouched.py"},
            )
            # Zero Telegram RPCs when message=None
            allmodules.client.get_entity.assert_not_awaited()
            allmodules.client.force_get_entity.assert_not_awaited()


class AutoUpdateHardeningTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.tmpdir = tempfile.mkdtemp(prefix="ratko-autoupdate-hardening-")
        self.addCleanup(shutil.rmtree, self.tmpdir, True)

    def _cleanup_module(self, mod):
        py_mod = getattr(mod, "__python_module__", None)
        if py_mod is not None:
            sys.modules.pop(py_mod.__name__, None)

    async def test_boot_update_skips_unchanged_source_including_crlf_and_bom_and_reloads_when_changed(self):
        v1_lf = (
            "# meta developer: @bootdev\n"
            "# requires: already-installed-pkg\n"
            "# packages: already-installed-syspkg\n"
            "class SameMod:\n"
            "    pass\n"
        )
        v1_bom_crlf = "\ufeff" + v1_lf.replace("\n", "\r\n")
        v1_cr = v1_lf.replace("\n", "\r")
        v2 = "class SameMod:\n    version = 2\n"
        url = "https://example.com/same.py"

        SameMod = type("SameMod", (), {})
        loaded_inst = SameMod()
        loaded_inst.__origin__ = url
        loaded_inst.__source__ = v1_lf

        db = FakeDB({("LoaderMod", "loaded_modules"): {"SameMod": url}})
        allmodules = make_modules_registry(db)
        allmodules.modules = [loaded_inst]
        loader_mod = make_real_loader_mod(allmodules, db, auto_update=True)
        loader_mod.load_module = AsyncMock(return_value=True)
        loader_mod.install_requirements = AsyncMock(return_value=True)
        loader_mod.install_packages = AsyncMock(return_value=True)

        # Unchanged remote source (exact LF, UTF-8 BOM + CRLF, CR) -> skips reload completely
        for label, remote_source in (
            ("lf", v1_lf),
            ("bom_crlf", v1_bom_crlf),
            ("cr", v1_cr),
        ):
            with self.subTest(variant=label):
                loader_mod._storage = SimpleNamespace(
                    fetch=AsyncMock(return_value=remote_source)
                )
                res_same = await loader_mod.download_and_install(
                    url, name="SameMod", boot_update=True
                )
                self.assertEqual(res_same, loader_module.MODULE_LOADING_SUCCESS)
                loader_mod.load_module.assert_not_awaited()
                loader_mod.install_requirements.assert_not_awaited()
                loader_mod.install_packages.assert_not_awaited()
                allmodules.client.get_entity.assert_not_awaited()

        # Changed remote source -> reloads with boot_update=True
        loader_mod._storage = SimpleNamespace(fetch=AsyncMock(return_value=v2))
        res_changed = await loader_mod.download_and_install(
            url, name="SameMod", boot_update=True
        )
        self.assertEqual(res_changed, loader_module.MODULE_LOADING_SUCCESS)
        loader_mod.load_module.assert_awaited_once()
        self.assertTrue(loader_mod.load_module.call_args.kwargs["boot_update"])

    async def test_transient_failure_preserves_db_entries_and_non_http_error_answers_message(self):
        db = FakeDB(
            {
                (
                    "LoaderMod",
                    "loaded_modules",
                ): {
                    "FlakyMod": "https://example.com/flaky.py",
                    "GoodMod": "https://example.com/good.py",
                }
            }
        )
        allmodules = make_modules_registry(db)
        loader_mod = make_real_loader_mod(allmodules, db, auto_update=True)
        loader_mod._storage = SimpleNamespace(
            fetch=AsyncMock(side_effect=requests.exceptions.ConnectionError("dns down"))
        )

        answers = []

        async def fake_answer(msg, text, **kwargs):
            answers.append(text)
            return msg

        with patch.object(loader_module.utils, "answer", side_effect=fake_answer):
            res = await loader_mod.download_and_install(
                "https://example.com/flaky.py",
                message=SimpleNamespace(),
            )

        self.assertEqual(res, loader_module.MODULE_LOADING_FAILED)
        self.assertGreaterEqual(len(answers), 2)
        self.assertIn("load_failed", answers[-1])
        self.assertIn("dns down", answers[-1])

        # update_modules_in_db must preserve FlakyMod even though it is not loaded in memory
        loader_mod.update_modules_in_db()
        self.assertEqual(
            db.get("LoaderMod", "loaded_modules"),
            {
                "FlakyMod": "https://example.com/flaky.py",
                "GoodMod": "https://example.com/good.py",
            },
        )

    async def test_changed_boot_update_installs_declared_requires_and_packages_without_get_entity(self):
        source = (
            "# meta developer: @bootdev\n"
            "# requires: upgraded-pkg>=2.0\n"
            "# packages: ffmpeg-tool\n"
            "from heroku import loader\n"
            "class BootChangedMod(loader.Module):\n"
            "    strings = {'name': 'BootChanged'}\n"
        )
        db = FakeDB()
        allmodules = make_modules_registry(db, tg_id=5)
        loader_mod = make_real_loader_mod(allmodules, db, auto_update=True)
        loader_mod.install_requirements = AsyncMock(return_value=True)
        loader_mod.install_packages = AsyncMock(return_value=True)

        with patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir):
            ok = await loader_mod.load_module(
                source,
                None,
                name="BootChangedMod",
                origin="https://example.com/bootchanged.py",
                save_fs=True,
                boot_update=True,
            )
            self.assertTrue(ok)
            for mod in allmodules.modules:
                self.addCleanup(self._cleanup_module, mod)

        loader_mod.install_requirements.assert_awaited_once_with(["upgraded-pkg>=2.0"])
        loader_mod.install_packages.assert_awaited_once_with(["ffmpeg-tool"])
        allmodules.client.get_entity.assert_not_awaited()
        allmodules.client.force_get_entity.assert_not_awaited()

    async def test_import_error_installs_declared_requires_without_appending_alias_and_handles_missing_symbol(self):
        # 1. # requires: PyYAML + ModuleNotFoundError('yaml') inside except ImportError:
        #    must install ONLY ["PyYAML"] (NOT ["PyYAML", "yaml"]) and retry with did_requires=True,
        #    leaving did_requirements=False so a subsequent undeclared missing package still installs.
        yaml_source = (
            "# requires: PyYAML\n"
            "from heroku import loader\n"
            "class YamlFallbackMod(loader.Module):\n"
            "    strings = {'name': 'YamlFallback'}\n"
        )
        db = FakeDB()
        allmodules = make_modules_registry(db)
        loader_mod = make_real_loader_mod(allmodules, db)
        loader_mod.install_requirements = AsyncMock(return_value=True)

        real_pattern = core_loader.VALID_PIP_PACKAGES
        search_calls = 0

        class SkipFirstMatchPattern:
            def search(self, text):
                nonlocal search_calls
                search_calls += 1
                # Skip the pre-import check on pass 1 so except ImportError handles did_requires=False
                if search_calls == 1:
                    return None
                return real_pattern.search(text)

        real_register = allmodules.register_module
        reg_attempts = 0

        async def flaky_register(spec, module_name, origin="<core>", **kwargs):
            nonlocal reg_attempts
            reg_attempts += 1
            if reg_attempts == 1:
                raise ModuleNotFoundError("No module named 'yaml'", name="yaml")
            if reg_attempts == 2:
                raise ModuleNotFoundError(
                    "No module named 'extra_undeclared_pkg'",
                    name="extra_undeclared_pkg",
                )
            return await real_register(spec, module_name, origin, **kwargs)

        allmodules.register_module = flaky_register

        with patch.object(core_loader, "VALID_PIP_PACKAGES", SkipFirstMatchPattern()):
            ok = await loader_mod.load_module(yaml_source, None, save_fs=False)

        self.assertTrue(ok)
        for mod in allmodules.modules:
            self.addCleanup(self._cleanup_module, mod)
        self.assertEqual(
            [call.args[0] for call in loader_mod.install_requirements.await_args_list],
            [["PyYAML"], ["extra_undeclared_pkg"]],
        )

        # 2. ImportError('cannot import name new_symbol from pkg') where resolve_missing_requirement
        #    returns None must STILL install declared # requires: when did_requires=False.
        sym_source = (
            "# requires: pkg>=2.0\n"
            "from heroku import loader\n"
            "class SymbolUpgradeMod(loader.Module):\n"
            "    strings = {'name': 'SymbolUpgrade'}\n"
        )
        allmodules2 = make_modules_registry(FakeDB())
        loader_mod2 = make_real_loader_mod(allmodules2)
        loader_mod2.install_requirements = AsyncMock(return_value=True)

        search_calls2 = 0

        class SkipFirstMatchPattern2:
            def search(self, text):
                nonlocal search_calls2
                search_calls2 += 1
                if search_calls2 == 1:
                    return None
                return real_pattern.search(text)

        real_register2 = allmodules2.register_module
        reg_attempts2 = 0

        async def symbol_err_register(spec, module_name, origin="<core>", **kwargs):
            nonlocal reg_attempts2
            reg_attempts2 += 1
            if reg_attempts2 == 1:
                raise ImportError(
                    "cannot import name 'new_symbol' from 'pkg'", name="pkg"
                )
            return await real_register2(spec, module_name, origin, **kwargs)

        allmodules2.register_module = symbol_err_register

        with patch.object(core_loader, "VALID_PIP_PACKAGES", SkipFirstMatchPattern2()):
            ok2 = await loader_mod2.load_module(sym_source, None, save_fs=False)

        self.assertTrue(ok2)
        for mod in allmodules2.modules:
            self.addCleanup(self._cleanup_module, mod)
        loader_mod2.install_requirements.assert_awaited_once_with(["pkg>=2.0"])

    async def test_class_rename_at_same_url_unloads_old_class_removes_disk_and_updates_db(self):
        url = "https://example.com/renamed_tool.py"
        old_source = (
            "from heroku import loader\n"
            "class CoolTool(loader.Module):\n"
            "    strings = {'name': 'CoolTool'}\n"
            "    async def toolcmd(self, message):\n"
            "        return 'old'\n"
        )
        # Renamed class keeping the SAME public name 'CoolTool' (worst-case name collision!)
        new_source = (
            "from heroku import loader\n"
            "class CoolToolMod(loader.Module):\n"
            "    strings = {'name': 'CoolTool'}\n"
            "    async def toolcmd(self, message):\n"
            "        return 'new'\n"
        )
        db = FakeDB(
            {
                (
                    "LoaderMod",
                    "loaded_modules",
                ): {"OtherMod": "https://example.com/other.py"}
            }
        )
        allmodules = make_modules_registry(db, tg_id=77)
        loader_mod = make_real_loader_mod(allmodules, db, auto_update=True)

        with patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir):
            # Step 1: Install OldMod ('CoolTool')
            loader_mod._storage = SimpleNamespace(fetch=AsyncMock(return_value=old_source))
            res_old = await loader_mod.download_and_install(url)
            self.assertEqual(res_old, loader_module.MODULE_LOADING_SUCCESS)
            old_path = Path(self.tmpdir) / "CoolTool_77.py"
            self.assertTrue(old_path.exists())
            self.assertEqual(
                db.get("LoaderMod", "loaded_modules"),
                {"OtherMod": "https://example.com/other.py", "CoolTool": url},
            )

            # Step 2: Upstream renames class CoolTool -> CoolToolMod at the same URL
            loader_mod._storage = SimpleNamespace(fetch=AsyncMock(return_value=new_source))
            res_new = await loader_mod.download_and_install(
                url, name="CoolTool", boot_update=True
            )
            self.assertEqual(res_new, loader_module.MODULE_LOADING_SUCCESS)
            loader_mod.update_modules_in_db()

            for mod in allmodules.modules:
                self.addCleanup(self._cleanup_module, mod)

            loaded_classes = [m.__class__.__name__ for m in allmodules.modules]
            self.assertEqual(loaded_classes, ["CoolToolMod"])
            self.assertFalse(old_path.exists())
            new_path = Path(self.tmpdir) / "CoolToolMod_77.py"
            self.assertTrue(new_path.exists())
            self.assertEqual(new_path.read_text(encoding="utf-8"), new_source)
            self.assertEqual(
                db.get("LoaderMod", "loaded_modules"),
                {"OtherMod": "https://example.com/other.py", "CoolToolMod": url},
            )

    async def test_case_only_class_rename_keeps_new_class_and_unrelated_name_colliding_module(self):
        url = "https://example.com/foo.py"
        foo_old_source = (
            "from heroku import loader\n"
            "class FooMod(loader.Module):\n"
            "    strings = {'name': 'Foo'}\n"
            "    unloaded = False\n"
            "    async def on_unload(self):\n"
            "        self.unloaded = True\n"
            "    async def foocmd(self, message):\n"
            "        return 'old-foo'\n"
        )
        foo_new_source = (
            "from heroku import loader\n"
            "class FOOMod(loader.Module):\n"
            "    strings = {'name': 'Foo'}\n"
            "    unloaded = False\n"
            "    async def on_unload(self):\n"
            "        self.unloaded = True\n"
            "    async def foocmd(self, message):\n"
            "        return 'new-FOO'\n"
        )
        # Unrelated third module whose public strings['name'] collides with old_name ('FooMod')
        unrelated_source = (
            "from heroku import loader\n"
            "class OtherMod(loader.Module):\n"
            "    strings = {'name': 'FooMod'}\n"
            "    unloaded = False\n"
            "    async def on_unload(self):\n"
            "        self.unloaded = True\n"
            "    async def othercmd(self, message):\n"
            "        return 'other'\n"
        )

        db = FakeDB()
        allmodules = make_modules_registry(db, tg_id=77)
        loader_mod = make_real_loader_mod(allmodules, db, auto_update=True)

        with patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir):
            # Install unrelated OtherMod (public name == 'FooMod') locally
            ok_other = await loader_mod.load_module(
                unrelated_source, None, origin="<string>", save_fs=True
            )
            self.assertTrue(ok_other)
            other_inst = next(
                m for m in allmodules.modules if m.__class__.__name__ == "OtherMod"
            )
            other_path = Path(self.tmpdir) / "OtherMod_77.py"
            self.assertTrue(other_path.exists())

            # Install FooMod from URL
            loader_mod._storage = SimpleNamespace(
                fetch=AsyncMock(return_value=foo_old_source)
            )
            self.assertEqual(
                await loader_mod.download_and_install(url),
                loader_module.MODULE_LOADING_SUCCESS,
            )
            old_foo_inst = next(
                m for m in allmodules.modules if m.__class__.__name__ == "FooMod"
            )
            old_foo_path = Path(self.tmpdir) / "FooMod_77.py"
            self.assertTrue(old_foo_path.exists())

            # Register placeholders for both FooMod and OtherMod to verify targeted cleanup
            loader_module.utils.register_placeholder(
                "foo_old_ph", old_foo_inst.foocmd, "old"
            )
            loader_module.utils.register_placeholder(
                "other_ph", other_inst.othercmd, "other"
            )
            self.addCleanup(loader_module.utils.unregister_placeholders, "FooMod")
            self.addCleanup(loader_module.utils.unregister_placeholders, "OtherMod")

            # Rename FooMod -> FOOMod at the same URL
            loader_mod._storage = SimpleNamespace(
                fetch=AsyncMock(return_value=foo_new_source)
            )
            self.assertEqual(
                await loader_mod.download_and_install(
                    url, name="FooMod", boot_update=True
                ),
                loader_module.MODULE_LOADING_SUCCESS,
            )
            loader_mod.update_modules_in_db()

            for mod in allmodules.modules:
                self.addCleanup(self._cleanup_module, mod)

            loaded_classes = [m.__class__.__name__ for m in allmodules.modules]
            self.assertEqual(loaded_classes, ["OtherMod", "FOOMod"])

            new_foo_inst = next(
                m for m in allmodules.modules if m.__class__.__name__ == "FOOMod"
            )
            self.assertTrue(old_foo_inst.unloaded)
            self.assertFalse(new_foo_inst.unloaded)
            self.assertFalse(other_inst.unloaded)

            # FooMod disk file removed; FOOMod and OtherMod disk files preserved
            self.assertFalse(old_foo_path.exists())
            new_foo_path = Path(self.tmpdir) / "FOOMod_77.py"
            self.assertTrue(new_foo_path.exists())
            self.assertEqual(new_foo_path.read_text(encoding="utf-8"), foo_new_source)
            self.assertTrue(other_path.exists())

            # Commands & placeholders belong to FOOMod and OtherMod only
            self.assertEqual(await allmodules.commands["foo"](None), "new-FOO")
            self.assertEqual(await allmodules.commands["other"](None), "other")
            self.assertNotIn("foo_old_ph", loader_module.utils.custom_placeholders)
            self.assertIn("other_ph", loader_module.utils.custom_placeholders)

            # DB contains ONLY FOOMod -> url
            self.assertEqual(db.get("LoaderMod", "loaded_modules"), {"FOOMod": url})

    async def test_class_rename_skips_deleting_stale_file_when_samefile_on_case_insensitive_fs(self):
        url = "https://example.com/case_fs.py"
        old_source = (
            "from heroku import loader\n"
            "class FooMod(loader.Module):\n"
            "    strings = {'name': 'Foo'}\n"
        )
        new_source = (
            "from heroku import loader\n"
            "class FOOMod(loader.Module):\n"
            "    strings = {'name': 'Foo'}\n"
        )
        db = FakeDB()
        allmodules = make_modules_registry(db, tg_id=88)
        loader_mod = make_real_loader_mod(allmodules, db, auto_update=True)

        with patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir):
            loader_mod._storage = SimpleNamespace(
                fetch=AsyncMock(return_value=old_source)
            )
            self.assertEqual(
                await loader_mod.download_and_install(url),
                loader_module.MODULE_LOADING_SUCCESS,
            )
            old_path = Path(self.tmpdir) / "FooMod_88.py"
            new_path = Path(self.tmpdir) / "FOOMod_88.py"
            self.assertTrue(old_path.exists())

            # Simulate a case-insensitive filesystem where FooMod_88.py and FOOMod_88.py refer to the same inode
            loader_mod._storage = SimpleNamespace(
                fetch=AsyncMock(return_value=new_source)
            )
            with (
                patch.object(loader_module.os.path, "samefile", return_value=True) as samefile_mock,
                patch.object(loader_module.os, "remove") as remove_mock,
            ):
                self.assertEqual(
                    await loader_mod.download_and_install(
                        url, name="FooMod", boot_update=True
                    ),
                    loader_module.MODULE_LOADING_SUCCESS,
                )
            loader_mod.update_modules_in_db()

            for mod in allmodules.modules:
                self.addCleanup(self._cleanup_module, mod)

            samefile_mock.assert_called_once_with(str(old_path), str(new_path))
            remove_mock.assert_not_called()
            self.assertTrue(new_path.exists())
            self.assertEqual(new_path.read_text(encoding="utf-8"), new_source)
            self.assertEqual(
                [m.__class__.__name__ for m in allmodules.modules], ["FOOMod"]
            )
            self.assertEqual(db.get("LoaderMod", "loaded_modules"), {"FOOMod": url})

    async def test_boot_update_class_rename_atomically_writes_new_name_in_db_inside_load_module(self):
        url = "https://example.com/atomic_rename.py"
        new_source = (
            "from heroku import loader\n"
            "class AtomicNewMod(loader.Module):\n"
            "    strings = {'name': 'AtomicNew'}\n"
        )
        db = FakeDB(
            {
                (
                    "LoaderMod",
                    "loaded_modules",
                ): {
                    "AtomicOldMod": url,
                    "KeepMod": "https://example.com/keep.py",
                }
            }
        )
        allmodules = make_modules_registry(db, tg_id=44)
        loader_mod = make_real_loader_mod(allmodules, db, auto_update=True)

        with patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir):
            old_path = Path(self.tmpdir) / "AtomicOldMod_44.py"
            old_path.write_text("# old\n", encoding="utf-8")

            ok = await loader_mod.load_module(
                new_source,
                None,
                name="AtomicOldMod",
                origin=url,
                save_fs=True,
                boot_update=True,
            )
            self.assertTrue(ok)
            for mod in allmodules.modules:
                self.addCleanup(self._cleanup_module, mod)

        # Immediately persisted in DB inside load_module() WITHOUT calling update_modules_in_db()
        expected = {
            "KeepMod": "https://example.com/keep.py",
            "AtomicNewMod": url,
        }
        self.assertEqual(db.get("LoaderMod", "loaded_modules"), expected)
        self.assertEqual(db.set_calls, [("LoaderMod", "loaded_modules", expected)])
        self.assertFalse(old_path.exists())
        self.assertTrue((Path(self.tmpdir) / "AtomicNewMod_44.py").exists())

    async def test_class_rename_rejects_path_traversal_and_symlink_stale_paths(self):
        url = "https://example.com/safe_rename.py"
        loaded_dir = Path(self.tmpdir) / "loaded_modules"
        loaded_dir.mkdir()
        outside_escape = Path(self.tmpdir) / "escape_55.py"
        outside_escape.write_text("# outside traversal target\n", encoding="utf-8")
        outside_abs = Path(self.tmpdir) / "abs_target_55.py"
        outside_abs.write_text("# outside absolute target\n", encoding="utf-8")
        symlink_target = Path(self.tmpdir) / "symlink_real.py"
        symlink_target.write_text("# symlink sentinel\n", encoding="utf-8")
        symlink_stale = loaded_dir / "SymStaleMod_55.py"
        symlink_stale.symlink_to(symlink_target)

        new_source = (
            "from heroku import loader\n"
            "class SafeRenamedMod(loader.Module):\n"
            "    strings = {'name': 'SafeRenamed'}\n"
        )
        db = FakeDB(
            {
                (
                    "LoaderMod",
                    "loaded_modules",
                ): {
                    "../escape": url,
                    str(Path(self.tmpdir) / "abs_target"): url,
                    "SymStaleMod": url,
                }
            }
        )
        allmodules = make_modules_registry(db, tg_id=55)
        loader_mod = make_real_loader_mod(allmodules, db, auto_update=True)

        with (
            patch.object(core_loader, "LOADED_MODULES_DIR", str(loaded_dir)),
            patch.object(loader_module.os, "remove") as remove_mock,
        ):
            ok = await loader_mod.load_module(
                new_source,
                None,
                origin=url,
                save_fs=True,
                boot_update=True,
            )
            self.assertTrue(ok)
            for mod in allmodules.modules:
                self.addCleanup(self._cleanup_module, mod)

        remove_mock.assert_not_called()
        self.assertTrue(outside_escape.exists())
        self.assertTrue(outside_abs.exists())
        self.assertTrue(symlink_target.exists())
        self.assertTrue(symlink_stale.is_symlink())
        self.assertEqual(
            db.get("LoaderMod", "loaded_modules"),
            {"SafeRenamedMod": url},
        )

    async def test_class_rename_with_save_fs_false_leaves_disk_and_db_untouched(self):
        url = "https://example.com/ephemeral_rename.py"
        new_source = (
            "from heroku import loader\n"
            "class EphemeralNewMod(loader.Module):\n"
            "    strings = {'name': 'EphemeralNew'}\n"
        )
        db = FakeDB({("LoaderMod", "loaded_modules"): {"PersistedOldMod": url}})
        allmodules = make_modules_registry(db, tg_id=66)
        loader_mod = make_real_loader_mod(allmodules, db)

        with patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir):
            old_path = Path(self.tmpdir) / "PersistedOldMod_66.py"
            old_path.write_text("# persisted old\n", encoding="utf-8")

            ok = await loader_mod.load_module(
                new_source,
                None,
                origin=url,
                save_fs=False,
            )
            self.assertTrue(ok)
            for mod in allmodules.modules:
                self.addCleanup(self._cleanup_module, mod)

        self.assertTrue(old_path.exists())
        self.assertFalse((Path(self.tmpdir) / "EphemeralNewMod_66.py").exists())
        self.assertEqual(db.get("LoaderMod", "loaded_modules"), {"PersistedOldMod": url})
        self.assertEqual(db.set_calls, [])

    async def test_update_modules_normalizes_whitespace_when_comparing_db_urls(self):
        db = FakeDB(
            {
                (
                    "LoaderMod",
                    "loaded_modules",
                ): {
                    "FirstMod": "https://example.com/first.py",
                    "PaddedMod": "  https://example.com/padded.py  ",
                }
            }
        )
        allmodules = make_modules_registry(db)
        loader_mod = make_real_loader_mod(allmodules, db, auto_update=True)
        downloaded = []

        async def fake_download(url, name=None, boot_update=False):
            downloaded.append((name, url, boot_update))
            if name == "FirstMod":
                # Simulate mid-boot DB normalization stripping whitespace around PaddedMod's URL
                db.set(
                    "LoaderMod",
                    "loaded_modules",
                    {
                        "FirstMod": "https://example.com/first.py",
                        "PaddedMod": "https://example.com/padded.py",
                    },
                )
            return loader_module.MODULE_LOADING_SUCCESS

        loader_mod.download_and_install = fake_download
        await loader_mod._update_modules()

        self.assertEqual(
            downloaded,
            [
                ("FirstMod", "https://example.com/first.py", True),
                ("PaddedMod", "  https://example.com/padded.py  ", True),
            ],
        )

    async def test_class_rename_preserves_placeholders_of_protected_core_module(self):
        url = "https://example.com/core_collision.py"
        ext_source = (
            "from heroku import loader\n"
            "class ExternalMod(loader.Module):\n"
            "    strings = {'name': 'External'}\n"
        )

        class ProtectedCoreMod(core_loader.Module):
            strings = {"name": "ProtectedCore"}
            __origin__ = "<core>"

            async def core_ph(self):
                return "core-value"

        db = FakeDB({("LoaderMod", "loaded_modules"): {"ProtectedCoreMod": url}})
        allmodules = make_modules_registry(db, tg_id=33)
        core_inst = ProtectedCoreMod()
        core_inst.allmodules = allmodules
        core_inst.internal_init()
        allmodules.modules = [core_inst]
        loader_mod = make_real_loader_mod(allmodules, db)

        loader_module.utils.register_placeholder(
            "protected_core_ph", core_inst.core_ph, "core"
        )
        self.addCleanup(
            loader_module.utils.unregister_placeholders, "ProtectedCoreMod"
        )

        with patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir):
            ok = await loader_mod.load_module(
                ext_source,
                None,
                origin=url,
                save_fs=True,
                boot_update=True,
            )
            self.assertTrue(ok)
            for mod in allmodules.modules:
                if mod is not core_inst:
                    self.addCleanup(self._cleanup_module, mod)

        self.assertIn(core_inst, allmodules.modules)
        self.assertIn("protected_core_ph", loader_module.utils.custom_placeholders)

    async def test_mid_boot_unload_and_url_replacement_and_post_fetch_race_prevent_stale_reinstall(self):
        # 1. Mid-boot unload AND mid-boot URL replacement in _update_modules()
        db = FakeDB(
            {
                (
                    "LoaderMod",
                    "loaded_modules",
                ): {
                    "FirstMod": "https://example.com/first.py",
                    "UnloadedMidBootMod": "https://example.com/second.py",
                    "ReplacedUrlMod": "https://example.com/old_third.py",
                }
            }
        )
        allmodules = make_modules_registry(db)
        loader_mod = make_real_loader_mod(allmodules, db, auto_update=True)
        downloaded = []

        async def fake_download(url, name=None, boot_update=False):
            downloaded.append((name, url, boot_update))
            if name == "FirstMod":
                # Simulate user unloading UnloadedMidBootMod and replacing ReplacedUrlMod with a new URL
                db.set(
                    "LoaderMod",
                    "loaded_modules",
                    {
                        "FirstMod": "https://example.com/first.py",
                        "ReplacedUrlMod": "https://example.com/new_third.py",
                    },
                )
            return loader_module.MODULE_LOADING_SUCCESS

        loader_mod.download_and_install = fake_download
        await loader_mod._update_modules()

        self.assertEqual(
            downloaded,
            [("FirstMod", "https://example.com/first.py", True)],
        )
        self.assertEqual(
            db.get("LoaderMod", "loaded_modules"),
            {
                "FirstMod": "https://example.com/first.py",
                "ReplacedUrlMod": "https://example.com/new_third.py",
            },
        )

        # 2. Post-fetch race inside download_and_install(..., boot_update=True):
        #    unloaded or replaced while self._storage.fetch() was in flight -> skip load_module()
        for scenario, mutated_db in (
            ("unloaded_in_flight", {}),
            ("replaced_in_flight", {"InFlightMod": "https://example.com/newer.py"}),
        ):
            with self.subTest(scenario=scenario):
                db2 = FakeDB(
                    {
                        (
                            "LoaderMod",
                            "loaded_modules",
                        ): {"InFlightMod": "https://example.com/stale.py"}
                    }
                )
                allmodules2 = make_modules_registry(db2)
                loader_mod2 = make_real_loader_mod(allmodules2, db2, auto_update=True)
                loader_mod2.load_module = AsyncMock(return_value=True)

                async def mutating_fetch(url, **kwargs):
                    db2.set("LoaderMod", "loaded_modules", dict(mutated_db))
                    return "class InFlightMod: pass\n"

                loader_mod2._storage = SimpleNamespace(fetch=mutating_fetch)
                res = await loader_mod2.download_and_install(
                    "https://example.com/stale.py",
                    name="InFlightMod",
                    boot_update=True,
                )
                self.assertEqual(res, loader_module.MODULE_LOADING_SUCCESS)
                loader_mod2.load_module.assert_not_awaited()

    async def test_corrupt_database_loader_section_does_not_abort_register_modules(self):
        source = (
            "from heroku import loader\n"
            "class DiskSurvivesCorruptDbMod(loader.Module):\n"
            "    strings = {'name': 'DiskSurvivesCorruptDb'}\n"
        )
        mod_path = Path(self.tmpdir) / "DiskSurvivesCorruptDbMod_7.py"
        mod_path.write_text(source, encoding="utf-8")

        class RealLikeDatabase(dict):
            def get(self, owner, key, default=None):
                try:
                    return self[owner][key]
                except KeyError:
                    return default

        corrupt_db = RealLikeDatabase({"LoaderMod": "corrupt-scalar"})
        allmodules = make_modules_registry(corrupt_db, tg_id=7)

        with patch.object(core_loader.logger, "warning") as warn_mock:
            loaded = await allmodules._register_modules([mod_path], "<file>")

        self.assertEqual(len(loaded), 1)
        self.addCleanup(self._cleanup_module, loaded[0])
        self.assertEqual(loaded[0].__origin__, "<file>")
        warn_mock.assert_called_once()

    async def test_error_in_one_module_does_not_abort_remaining_modules_or_aliases(self):
        db = FakeDB(
            {
                (
                    "LoaderMod",
                    "loaded_modules",
                ): {
                    "BrokenMod": "https://example.com/broken.py",
                    "HealthyMod": "https://example.com/healthy.py",
                }
            }
        )
        allmodules = make_modules_registry(db)
        allmodules.commands = {"ping": Mock()}
        settings = FakeSettings(aliases={"p": "ping"})
        loader_mod = make_real_loader_mod(
            allmodules, db, auto_update=True, settings=settings
        )
        attempted = []

        async def flaky_download(url, name=None, boot_update=False):
            attempted.append(name)
            if name == "BrokenMod":
                raise RuntimeError("boom")
            return loader_module.MODULE_LOADING_SUCCESS

        loader_mod.download_and_install = flaky_download

        with patch.object(loader_module.logger, "exception"):
            await loader_mod._update_modules()

        self.assertEqual(attempted, ["BrokenMod", "HealthyMod"])
        self.assertEqual(allmodules.aliases, {"p": "ping"})
        self.assertTrue(loader_mod.fully_loaded)
        # BrokenMod entry is still preserved in DB
        self.assertEqual(
            db.get("LoaderMod", "loaded_modules"),
            {
                "BrokenMod": "https://example.com/broken.py",
                "HealthyMod": "https://example.com/healthy.py",
            },
        )


class ReloadCoreBehaviorTest(unittest.IsolatedAsyncioTestCase):
    async def test_reload_core_skips_update_modules_prunes_inactive_aliases_and_sets_fully_loaded(self):
        db = FakeDB(
            {
                (
                    "LoaderMod",
                    "loaded_modules",
                ): {"ExtMod": "https://example.com/ext.py"}
            }
        )
        allmodules = make_modules_registry(db)
        allmodules.commands = {"ping": SimpleNamespace(aliases=[], alias=None)}
        settings = FakeSettings(aliases={"p": "ping", "dead": "removedcmd arg"})
        updater = SimpleNamespace(full_restart_complete=AsyncMock())
        old_loader = make_real_loader_mod(
            allmodules, db, auto_update=True, settings=settings, updater=updater
        )
        new_loader = make_real_loader_mod(
            allmodules, db, auto_update=True, settings=settings, updater=updater
        )
        download_calls = []
        update_db_calls = 0

        async def fake_download_and_install(url, name=None, boot_update=False):
            download_calls.append((url, name, boot_update))
            return loader_module.MODULE_LOADING_SUCCESS

        def fake_update_modules_in_db():
            nonlocal update_db_calls
            update_db_calls += 1

        # Plain functions (not Mock) so get_commands() doesn't see truthy .is_command
        new_loader.download_and_install = fake_download_and_install
        new_loader.update_modules_in_db = fake_update_modules_in_db

        allmodules.modules = [old_loader]

        async def fake_register_all(no_external=False):
            allmodules.modules = [new_loader]
            return [new_loader]

        allmodules.register_all = AsyncMock(side_effect=fake_register_all)
        allmodules.send_config_one = Mock()

        scheduled = []
        real_ensure_future = asyncio.ensure_future

        def track(coro):
            task = real_ensure_future(coro)
            scheduled.append(task)
            return task

        with (
            patch.object(
                loader_module,
                "RemoteStorage",
                lambda client: SimpleNamespace(client=client),
            ),
            patch.object(loader_module.asyncio, "ensure_future", side_effect=track),
        ):
            count = await old_loader.reload_core()
            self.assertEqual(count, 1)
            self.assertTrue(old_loader.fully_loaded)
            self.assertTrue(new_loader.fully_loaded)
            # Before scheduled _update_modules() runs, client_ready's add_aliases put 'dead' into aliases
            self.assertIn("dead", allmodules.aliases)
            await asyncio.gather(*scheduled)

        self.assertEqual(download_calls, [])
        self.assertEqual(update_db_calls, 0)
        updater.full_restart_complete.assert_not_awaited()
        # Inactive alias pruned from memory while preserved in DB settings
        self.assertEqual(allmodules.aliases, {"p": "ping"})
        self.assertEqual(settings.get("aliases"), {"p": "ping", "dead": "removedcmd arg"})

    async def test_reload_core_failure_after_new_loader_ready_still_skips_downloads(self):
        db = FakeDB(
            {
                (
                    "LoaderMod",
                    "loaded_modules",
                ): {"ExtMod": "https://example.com/ext.py"}
            }
        )
        allmodules = make_modules_registry(db)
        settings = FakeSettings(aliases={"p": "ping"})
        updater = SimpleNamespace(full_restart_complete=AsyncMock())
        old_loader = make_real_loader_mod(
            allmodules, db, auto_update=True, settings=settings, updater=updater
        )
        new_loader = make_real_loader_mod(
            allmodules, db, auto_update=True, settings=settings, updater=updater
        )
        download_calls = []

        async def fake_download_and_install(url, name=None, boot_update=False):
            download_calls.append((url, name, boot_update))
            return loader_module.MODULE_LOADING_SUCCESS

        new_loader.download_and_install = fake_download_and_install

        class FailingCoreMod(core_loader.Module):
            strings = {"name": "FailingCore"}
            __origin__ = "<core>"

            async def client_ready(self):
                raise RuntimeError("later core mod failed")

        failing_core = FailingCoreMod()
        failing_core.allmodules = allmodules
        failing_core.internal_init()

        async def fake_register_all(no_external=False):
            allmodules.modules = [new_loader, failing_core]
            return [new_loader, failing_core]

        allmodules.register_all = AsyncMock(side_effect=fake_register_all)
        allmodules.send_config_one = Mock()

        scheduled = []
        real_ensure_future = asyncio.ensure_future

        def track(coro):
            task = real_ensure_future(coro)
            scheduled.append(task)
            return task

        with (
            patch.object(
                loader_module,
                "RemoteStorage",
                lambda client: SimpleNamespace(client=client),
            ),
            patch.object(loader_module.asyncio, "ensure_future", side_effect=track),
        ):
            with self.assertRaisesRegex(RuntimeError, "later core mod failed"):
                await old_loader.reload_core()
            await asyncio.gather(*scheduled)

        self.assertTrue(new_loader._skip_update_modules)
        self.assertEqual(download_calls, [])
        updater.full_restart_complete.assert_not_awaited()
        self.assertTrue(new_loader.fully_loaded)

    async def test_reload_core_resets_secure_boot_on_failure_and_success(self):
        # 1. Failure path resets secure_boot
        db = FakeDB()
        allmodules = make_modules_registry(db)
        old_loader = make_real_loader_mod(allmodules, db)
        old_loader._secure_boot = True
        allmodules.register_all = AsyncMock(side_effect=RuntimeError("reload boom"))

        with self.assertRaisesRegex(RuntimeError, "reload boom"):
            await old_loader.reload_core()

        self.assertIs(db.get("heroku.loader", "secure_boot"), False)
        self.assertTrue(old_loader.fully_loaded)

        # 2. Success path resets DB secure_boot to False while keeping new_loader._secure_boot True
        db2 = FakeDB()
        allmodules2 = make_modules_registry(db2)
        settings2 = FakeSettings()
        old_loader2 = make_real_loader_mod(allmodules2, db2, settings=settings2)
        old_loader2._secure_boot = True
        new_loader2 = make_real_loader_mod(allmodules2, db2, settings=settings2)

        async def fake_register_all2(no_external=False):
            allmodules2.modules = [new_loader2]
            return [new_loader2]

        allmodules2.register_all = AsyncMock(side_effect=fake_register_all2)
        allmodules2.send_config_one = Mock()

        scheduled = []
        real_ensure_future = asyncio.ensure_future

        def track(coro):
            task = real_ensure_future(coro)
            scheduled.append(task)
            return task

        with (
            patch.object(
                loader_module,
                "RemoteStorage",
                lambda client: SimpleNamespace(client=client),
            ),
            patch.object(loader_module.asyncio, "ensure_future", side_effect=track),
        ):
            await old_loader2.reload_core()
            await asyncio.gather(*scheduled)

        self.assertIs(db2.get("heroku.loader", "secure_boot"), False)
        self.assertTrue(new_loader2._secure_boot)
        self.assertTrue(new_loader2.fully_loaded)


class LoadModulePointFixesTest(unittest.IsolatedAsyncioTestCase):
    async def test_heroku_min_handles_two_part_and_bare_directives(self):
        db = FakeDB()
        allmodules = make_modules_registry(db)
        loader_mod = make_real_loader_mod(allmodules, db)

        # 2-part compatible version (1.2) and bare directive must NOT crash with AttributeError
        for directive in ("# scope: heroku_min 1.2", "# scope: heroku_min"):
            with self.subTest(directive=directive):
                src = (
                    f"{directive}\n"
                    "from heroku import loader\n"
                    "class MinVerOkMod(loader.Module):\n"
                    "    strings = {'name': 'MinVerOk'}\n"
                )
                ok = await loader_mod.load_module(src, None, save_fs=False)
                self.assertTrue(ok)
                for mod in list(allmodules.modules):
                    py_mod = getattr(mod, "__python_module__", None)
                    if py_mod is not None:
                        sys.modules.pop(py_mod.__name__, None)
                allmodules.modules.clear()

        # 2-part incompatible version (99.9) returns False cleanly
        too_new = (
            "# scope: heroku_min 99.9\n"
            "from heroku import loader\n"
            "class MinVerNewMod(loader.Module):\n"
            "    strings = {'name': 'MinVerNew'}\n"
        )
        ok_new = await loader_mod.load_module(too_new, None, save_fs=False)
        self.assertFalse(ok_new)

    async def test_ffmpeg_scope_uses_shutil_which_without_os_system(self):
        db = FakeDB()
        allmodules = make_modules_registry(db)
        loader_mod = make_real_loader_mod(allmodules, db)
        src = (
            "# scope: ffmpeg\n"
            "from heroku import loader\n"
            "class FfmpegScopeMod(loader.Module):\n"
            "    strings = {'name': 'FfmpegScope'}\n"
        )

        with (
            patch.object(loader_module.shutil, "which", return_value=None) as which_mock,
            patch.object(
                loader_module.os, "system", side_effect=AssertionError("os.system called")
            ),
        ):
            self.assertFalse(await loader_mod.load_module(src, None, save_fs=False))
            which_mock.assert_called_once_with("ffmpeg")

        with (
            patch.object(
                loader_module.shutil, "which", return_value="/usr/bin/ffmpeg"
            ) as which_mock,
            patch.object(
                loader_module.os, "system", side_effect=AssertionError("os.system called")
            ),
        ):
            self.assertTrue(await loader_mod.load_module(src, None, save_fs=False))
            which_mock.assert_called_once_with("ffmpeg")
            for mod in list(allmodules.modules):
                py_mod = getattr(mod, "__python_module__", None)
                if py_mod is not None:
                    sys.modules.pop(py_mod.__name__, None)


if __name__ == "__main__":
    unittest.main()
