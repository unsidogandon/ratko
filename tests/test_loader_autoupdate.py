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
    mod._autosave_ticks = 0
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
    mod.allmodules = Mock(
        add_alias=Mock(return_value=True),
        register_external=AsyncMock(return_value=[]),
        init_external_modules=AsyncMock(),
        secure_boot=secure_boot,
    )
    mod._settings = FakeSettings()

    def lookup(name):
        if name == "settings":
            return mod._settings
        # _update_modules suppresses AttributeError for missing Updater
        raise AttributeError(name)

    mod.lookup = lookup
    return mod


class AutoUpdateModulesGateTest(unittest.IsolatedAsyncioTestCase):
    async def test_clear_modules_only_removes_current_account(self):
        updater = SimpleNamespace(restart_common=AsyncMock())
        mod = make_real_loader_mod(make_modules_registry(tg_id=123), updater=updater)
        mod.strings["all_modules_deleted"] = "done"
        with tempfile.TemporaryDirectory() as tmp, patch.object(
            core_loader, "LOADED_MODULES_DIR", tmp
        ), patch.object(loader_module.utils, "answer", new_callable=AsyncMock):
            root = Path(tmp)
            keep = {"Other_9123.py", "Other_456.py", "notes.txt", "_hidden_123.py"}
            for name in keep | {"Mine_123.py"}:
                (root / name).touch()
            (root / "bytecode-cache").mkdir()
            await mod._inline__clearmodules(None)
            self.assertEqual({p.name for p in root.iterdir()}, keep | {"bytecode-cache"})
            updater.restart_common.assert_awaited_once()

    async def test_clear_modules_continues_on_permission_error_and_clears_db(self):
        db = FakeDB(
            {
                (
                    "LoaderMod",
                    "loaded_modules",
                ): {
                    "Locked": "https://example.com/locked.py",
                    "Removable": "https://example.com/removable.py",
                }
            }
        )
        updater = SimpleNamespace(restart_common=AsyncMock())
        mod = make_real_loader_mod(make_modules_registry(db=db, tg_id=123), db=db, updater=updater)
        mod.strings["all_modules_deleted"] = "done"

        real_remove = loader_module.os.remove

        def flaky_remove(path):
            if Path(path).name == "Locked_123.py":
                raise PermissionError("locked file")
            return real_remove(path)

        with tempfile.TemporaryDirectory() as tmp, patch.object(
            core_loader, "LOADED_MODULES_DIR", tmp
        ), patch.object(
            loader_module.os, "remove", side_effect=flaky_remove
        ), patch.object(
            loader_module.logger, "warning"
        ) as warn_log, patch.object(
            loader_module.utils, "answer", new_callable=AsyncMock
        ) as answer_mock:
            root = Path(tmp)
            for name in ("Locked_123.py", "Removable_123.py", "Other_456.py"):
                (root / name).touch()
            await mod._inline__clearmodules(None)
            self.assertEqual({p.name for p in root.iterdir()}, {"Locked_123.py", "Other_456.py"})
            self.assertEqual(db.get("LoaderMod", "loaded_modules"), {})
            warn_log.assert_called_once()
            answer_mock.assert_awaited_once_with(None, "done")
            updater.restart_common.assert_awaited_once_with(None)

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
        loader_mod2.install_requirements.assert_awaited_once_with(
            ["pkg>=2.0"], force=True
        )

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
        allmodules.modules = [loader_mod]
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
        with patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir):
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
        allmodules.modules = [loader_mod]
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
        with patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir):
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
        allmodules.modules = [loader_mod]
        attempted = []

        async def flaky_download(url, name=None, boot_update=False):
            attempted.append(name)
            if name == "BrokenMod":
                raise RuntimeError("boom")
            return loader_module.MODULE_LOADING_SUCCESS

        loader_mod.download_and_install = flaky_download

        with (
            patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir),
            patch.object(loader_module.logger, "exception"),
        ):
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
            patch.object(loader_module.logger, "exception") as log_exc,
        ):
            count = await old_loader.reload_core()
            await asyncio.gather(*scheduled)

        self.assertEqual(count, 1)
        log_exc.assert_called_once()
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


class TwoStageBootAndRaceTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.tmpdir = tempfile.mkdtemp(prefix="ratko-stage2-races-")
        self.addCleanup(shutil.rmtree, self.tmpdir, True)

    def _cleanup_modules(self, allmodules):
        for mod in list(getattr(allmodules, "modules", ())):
            py_mod = getattr(mod, "__python_module__", None)
            if py_mod is not None:
                sys.modules.pop(py_mod.__name__, None)

    async def test_secure_boot_skips_register_external_and_remote_updates_and_notifies_updater(self):
        for via in ("db_flag", "allmodules_flag"):
            with self.subTest(via=via):
                db = FakeDB(
                    {
                        ("heroku.loader", "secure_boot"): via == "db_flag",
                        ("LoaderMod", "loaded_modules"): {
                            "RemoteMod": "https://example.com/remote.py"
                        },
                    }
                )
                allmodules = make_modules_registry(db, tg_id=77)
                allmodules.secure_boot = via == "allmodules_flag"
                updater = SimpleNamespace(full_restart_complete=AsyncMock())
                loader_mod = make_real_loader_mod(
                    allmodules, db, auto_update=True, updater=updater
                )
                allmodules.modules = [loader_mod]
                loader_mod.download_and_install = AsyncMock(
                    return_value=loader_module.MODULE_LOADING_SUCCESS
                )
                loader_mod.update_modules_in_db = Mock()

                ext_path = Path(self.tmpdir) / "LocalExtMod_77.py"
                ext_path.write_text(
                    "from heroku import loader\n"
                    "class LocalExtMod(loader.Module):\n"
                    "    strings = {'name': 'LocalExt'}\n",
                    encoding="utf-8",
                )

                reg_spy = AsyncMock(wraps=allmodules.register_external)
                allmodules.register_external = reg_spy

                with patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir):
                    await loader_mod._update_modules()

                self.addCleanup(self._cleanup_modules, allmodules)
                reg_spy.assert_not_awaited()
                loader_mod.download_and_install.assert_not_awaited()
                loader_mod.update_modules_in_db.assert_not_called()
                self.assertTrue(loader_mod._secure_boot)
                self.assertTrue(loader_mod.fully_loaded)
                self.assertIs(db.get("heroku.loader", "secure_boot"), False)
                self.assertEqual([m.__class__.__name__ for m in allmodules.modules], ["LoaderMod"])
                updater.full_restart_complete.assert_awaited_once_with(True)

    async def test_reload_core_skips_register_external_prunes_aliases_and_preserves_externals(self):
        db = FakeDB(
            {
                ("LoaderMod", "loaded_modules"): {
                    "ExtMod": "https://example.com/ext.py"
                }
            }
        )
        allmodules = make_modules_registry(db, tg_id=88)

        class ExistingExternalMod(core_loader.Module):
            strings = {"name": "ExistingExternal"}
            __origin__ = "<file>"

            @core_loader.command()
            async def extcmd(self, message):
                return "ext"

        ext_mod = ExistingExternalMod()
        ext_mod.allmodules = allmodules
        ext_mod.internal_init()
        allmodules.register_commands(ext_mod)

        settings = FakeSettings(
            aliases={"e": "ext", "dead": "gonecmd arg"}
        )
        updater = SimpleNamespace(full_restart_complete=AsyncMock())
        old_loader = make_real_loader_mod(
            allmodules, db, auto_update=True, settings=settings, updater=updater
        )
        new_loader = make_real_loader_mod(
            allmodules, db, auto_update=True, settings=settings, updater=updater
        )
        allmodules.modules = [old_loader, ext_mod]

        # Disk has another module that MUST NOT be loaded by .reload_core
        (Path(self.tmpdir) / "DiskOnlyMod_88.py").write_text(
            "from heroku import loader\n"
            "class DiskOnlyMod(loader.Module):\n"
            "    strings = {'name': 'DiskOnly'}\n",
            encoding="utf-8",
        )

        reg_ext_spy = AsyncMock(wraps=allmodules.register_external)
        allmodules.register_external = reg_ext_spy

        async def fake_register_all(no_external=False):
            self.assertTrue(no_external)
            allmodules.modules = [new_loader, ext_mod]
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
            patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir),
            patch.object(
                loader_module,
                "RemoteStorage",
                lambda client: SimpleNamespace(client=client),
            ),
            patch.object(loader_module.asyncio, "ensure_future", side_effect=track),
        ):
            count = await old_loader.reload_core()
            await asyncio.gather(*scheduled)

        self.assertEqual(count, 1)
        reg_ext_spy.assert_not_awaited()
        updater.full_restart_complete.assert_not_awaited()
        self.assertIn(ext_mod, allmodules.modules)
        self.assertNotIn(
            "DiskOnlyMod", [m.__class__.__name__ for m in allmodules.modules]
        )
        self.assertEqual(allmodules.aliases, {"e": "ext"})
        self.assertEqual(
            settings.get("aliases"), {"e": "ext", "dead": "gonecmd arg"}
        )

    async def test_unloadmod_mid_stage2_before_config_and_during_ready_leaves_zero_zombies(self):
        db = FakeDB()
        allmodules = make_modules_registry(db, tg_id=51)

        class _HashableClient:
            tg_id = 51
            dispatcher = SimpleNamespace(raw_handlers=[])
            heroku_entity_cache = {}
            get_entity = AsyncMock()
            force_get_entity = AsyncMock()

            @staticmethod
            def list_event_handlers():
                return []

        allmodules.client = _HashableClient()
        # Restore real handler registration/unregistration methods to detect any zombies
        for attr in (
            "register_watchers",
            "register_raw_handlers",
            "register_bot_update_handlers",
            "unregister_watchers",
            "unregister_raw_handlers",
            "unregister_bot_update_handlers",
            "unregister_inline_stuff",
            "unregister_event_handlers",
        ):
            delattr(allmodules, attr)

        ready_entered = asyncio.Event()
        release_ready = asyncio.Event()
        before_config_ready_called = False
        loop_ticks = []

        class BeforeConfigMod(core_loader.Module):
            strings = {"name": "BeforeConfig"}
            __origin__ = "<file>"

            @core_loader.command()
            async def beforecmd(self, message):
                return "before"

            @core_loader.watcher()
            async def before_watcher(self, message):
                pass

            @core_loader.loop(interval=1, autostart=True)
            async def before_loop(self):
                loop_ticks.append("before")

            async def client_ready(self):
                nonlocal before_config_ready_called
                before_config_ready_called = True

        class DuringReadyMod(core_loader.Module):
            strings = {"name": "DuringReady"}
            __origin__ = "<file>"

            @core_loader.command()
            async def duringcmd(self, message):
                return "during"

            @core_loader.watcher()
            async def during_watcher(self, message):
                pass

            @core_loader.raw_handler()
            async def during_raw(self, update):
                pass

            @core_loader.need_update("message")
            async def during_bot(self, update):
                pass

            @core_loader.loop(interval=1, autostart=True)
            async def during_loop(self):
                loop_ticks.append("during")

            async def client_ready(self):
                ready_entered.set()
                await release_ready.wait()

        class SurvivorMod(core_loader.Module):
            strings = {"name": "Survivor"}
            __origin__ = "<file>"

            @core_loader.command()
            async def survcmd(self, message):
                return "alive"

        m_before = BeforeConfigMod()
        m_during = DuringReadyMod()
        m_surv = SurvivorMod()
        for m in (m_before, m_during, m_surv):
            m.name = m.strings["name"]
            m.allmodules = allmodules
            m.internal_init()
        allmodules.modules = [m_before, m_during, m_surv]

        # Simulate .unloadmod BeforeConfigMod BEFORE init_external_modules reaches send_config_one
        await allmodules.unload_module("BeforeConfigMod")

        init_task = asyncio.create_task(
            allmodules.init_external_modules([m_before, m_during, m_surv])
        )
        await asyncio.wait_for(ready_entered.wait(), timeout=2.0)

        # Simulate .unloadmod DuringReadyMod WHILE DuringReadyMod.client_ready() is suspended
        await allmodules.unload_module("DuringReadyMod")
        release_ready.set()
        await init_task

        self.assertFalse(before_config_ready_called)
        self.assertEqual([m.__class__.__name__ for m in allmodules.modules], ["SurvivorMod"])
        self.assertIn("surv", allmodules.commands)
        self.assertNotIn("before", allmodules.commands)
        self.assertNotIn("during", allmodules.commands)
        self.assertEqual(allmodules.watchers, [])
        self.assertEqual(allmodules.client.dispatcher.raw_handlers, [])
        allmodules.inline.register_bot_update_handler.assert_not_called()
        self.assertIsNone(m_before.before_loop._task)
        self.assertIsNone(m_during.during_loop._task)
        self.assertEqual(loop_ticks, [])

    async def test_register_external_skips_already_installed_and_deleted_files_mid_stage2(self):
        db = FakeDB()
        allmodules = make_modules_registry(db, tg_id=61)

        first_src = (
            "from heroku import loader\n"
            "class FirstStage2Mod(loader.Module):\n"
            "    strings = {'name': 'FirstStage2'}\n"
            "    marker = 'disk-first'\n"
        )
        foo_disk_src = (
            "from heroku import loader\n"
            "class FooMod(loader.Module):\n"
            "    strings = {'name': 'Foo'}\n"
            "    marker = 'stale-disk-foo'\n"
        )
        deleted_src = (
            "from heroku import loader\n"
            "class DeletedMidStage2Mod(loader.Module):\n"
            "    strings = {'name': 'DeletedMidStage2'}\n"
        )

        p_first = Path(self.tmpdir) / "FirstStage2Mod_61.py"
        p_foo = Path(self.tmpdir) / "FooMod_61.py"
        p_deleted = Path(self.tmpdir) / "DeletedMidStage2Mod_61.py"
        p_first.write_text(first_src, encoding="utf-8")
        p_foo.write_text(foo_disk_src, encoding="utf-8")
        p_deleted.write_text(deleted_src, encoding="utf-8")

        # User installs a fresh FooMod via .dlmod/.loadmod BEFORE Stage 2 reaches FooMod_61.py
        class FooMod(core_loader.Module):
            strings = {"name": "Foo"}
            __origin__ = "https://example.com/fresh_foo.py"
            marker = "fresh-user-dlmod"

        user_foo = FooMod()
        user_foo.allmodules = allmodules
        user_foo.internal_init()

        real_register_module = allmodules.register_module
        interleaved = False

        async def interleave_register_module(spec, module_name, origin="<core>", **kwargs):
            nonlocal interleaved
            res = await real_register_module(spec, module_name, origin, **kwargs)
            if not interleaved:
                interleaved = True
                # Simulate mid-Stage-2 .dlmod installing fresh FooMod AND .unloadmod deleting DeletedMidStage2Mod
                allmodules.modules.append(user_foo)
                p_deleted.unlink(missing_ok=True)
            return res

        allmodules.register_module = interleave_register_module

        # Force deterministic file order: FirstStage2Mod first so interleave triggers before FooMod & DeletedMidStage2Mod
        ordered_files = [str(p_first), str(p_foo), str(p_deleted)]
        with (
            patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir),
            patch.object(core_loader, "_iter_module_files", return_value=ordered_files),
        ):
            loaded = await allmodules.register_external()

        self.addCleanup(self._cleanup_modules, allmodules)
        self.assertEqual([m.__class__.__name__ for m in loaded], ["FirstStage2Mod"])
        self.assertEqual(
            [m.__class__.__name__ for m in allmodules.modules],
            ["FirstStage2Mod", "FooMod"],
        )
        # User's freshly installed FooMod was NOT overwritten by FooMod_61.py!
        foo_inst = next(m for m in allmodules.modules if m.__class__.__name__ == "FooMod")
        self.assertIs(foo_inst, user_foo)
        self.assertEqual(foo_inst.marker, "fresh-user-dlmod")

    async def test_init_external_modules_isolates_config_failure_and_readies_others(self):
        db = FakeDB()
        allmodules = make_modules_registry(db, tg_id=62)

        unloaded_broken = False
        healthy_ready = False

        class BrokenCfgMod(core_loader.Module):
            strings = {"name": "BrokenCfg"}
            __origin__ = "<file>"

            def config_complete(self):
                raise RuntimeError("bad config")

            async def on_unload(self):
                nonlocal unloaded_broken
                unloaded_broken = True

            @core_loader.command()
            async def brokencmd(self, message):
                return "broken"

        class HealthyExtMod(core_loader.Module):
            strings = {"name": "HealthyExt"}
            __origin__ = "<file>"

            async def client_ready(self):
                nonlocal healthy_ready
                healthy_ready = True

            @core_loader.command()
            async def healthycmd(self, message):
                return "healthy"

        m_broken = BrokenCfgMod()
        m_healthy = HealthyExtMod()
        for m in (m_broken, m_healthy):
            m.allmodules = allmodules
            m.internal_init()
        allmodules.modules = [m_broken, m_healthy]

        with patch.object(core_loader.logger, "exception"):
            await allmodules.init_external_modules([m_broken, m_healthy])

        self.assertTrue(unloaded_broken)
        self.assertTrue(getattr(m_broken, "_unloading", False))
        self.assertNotIn(m_broken, allmodules.modules)
        self.assertNotIn("broken", allmodules.commands)
        self.assertTrue(healthy_ready)
        self.assertIn(m_healthy, allmodules.modules)
        self.assertIn("healthy", allmodules.commands)

    async def test_dead_loader_unloaded_before_stage2_skips_all_while_mid_stage2_reload_core_finalizes_restart(self):
        # 1. Unloaded BEFORE Stage 2 starts (while waiting on ready_event):
        #    must return immediately without Stage 2a, Stage 2b, or full_restart_complete().
        db_pre = FakeDB(
            {
                ("LoaderMod", "loaded_modules"): {
                    "RemoteMod": "https://example.com/remote.py"
                }
            }
        )
        allmodules_pre = make_modules_registry(db_pre, tg_id=63)
        allmodules_pre._ready_event = asyncio.Event()
        updater_pre = SimpleNamespace(full_restart_complete=AsyncMock())
        old_pre = make_real_loader_mod(
            allmodules_pre, db_pre, auto_update=True, updater=updater_pre
        )
        new_pre = make_real_loader_mod(
            allmodules_pre, db_pre, auto_update=True, updater=updater_pre
        )
        allmodules_pre.modules = [old_pre]
        allmodules_pre.register_external = AsyncMock(return_value=[])
        old_pre.download_and_install = AsyncMock()
        old_pre.update_modules_in_db = Mock()

        pre_task = asyncio.create_task(old_pre._update_modules())
        await asyncio.sleep(0)
        # Unloaded before ready_event fires
        old_pre._unloading = True
        allmodules_pre.modules = [new_pre]
        allmodules_pre._ready_event.set()
        await pre_task

        allmodules_pre.register_external.assert_not_awaited()
        old_pre.download_and_install.assert_not_awaited()
        old_pre.update_modules_in_db.assert_not_called()
        updater_pre.full_restart_complete.assert_not_awaited()
        self.assertFalse(old_pre.fully_loaded)

        # 2. Replaced by .reload_core DURING Stage 2a or Stage 2b:
        #    skips remaining Stage 2b, syncs external aliases on active current_loader,
        #    marks current_loader.fully_loaded = True, and calls updater.full_restart_complete()
        #    so Message #1 never gets stuck permanently!
        for stage in ("stage2a", "stage2b"):
            with self.subTest(unloaded_during=stage):
                db = FakeDB(
                    {
                        ("LoaderMod", "loaded_modules"): {
                            "RemoteMod": "https://example.com/remote.py"
                        }
                    }
                )
                allmodules = make_modules_registry(db, tg_id=63)
                settings = FakeSettings(
                    aliases={"ea": "ext --ok", "dead": "missingcmd"}
                )
                updater = SimpleNamespace(full_restart_complete=AsyncMock())
                old_loader = make_real_loader_mod(
                    allmodules, db, auto_update=True, settings=settings, updater=updater
                )
                new_loader = make_real_loader_mod(
                    allmodules, db, auto_update=True, settings=settings, updater=updater
                )
                allmodules.modules = [old_loader]
                allmodules.aliases["dead"] = "missingcmd"

                class ExtLoadedMod(core_loader.Module):
                    strings = {"name": "ExtLoaded"}
                    __origin__ = "<file>"

                    @core_loader.command()
                    async def extcmd(self, message):
                        return "ok"

                ext_mod = ExtLoadedMod()
                ext_mod.name = "ExtLoaded"
                ext_mod.allmodules = allmodules
                ext_mod.internal_init()

                async def fake_register_external():
                    allmodules.modules.append(ext_mod)
                    allmodules.register_commands(ext_mod)
                    if stage == "stage2a":
                        # Simulate .reload_core replacing old_loader mid-Stage-2a
                        old_loader._unloading = True
                        allmodules.modules = [new_loader, ext_mod]
                    return [ext_mod]

                async def fake_init_external(loaded):
                    pass

                async def fake_download(url, name=None, boot_update=False):
                    if stage == "stage2b":
                        # Simulate .reload_core replacing old_loader mid-Stage-2b
                        old_loader._unloading = True
                        allmodules.modules = [new_loader, ext_mod]
                    return loader_module.MODULE_LOADING_SUCCESS

                allmodules.register_external = fake_register_external
                allmodules.init_external_modules = fake_init_external
                old_loader.download_and_install = AsyncMock(side_effect=fake_download)
                old_loader.update_modules_in_db = Mock()

                await old_loader._update_modules()

                self.assertFalse(old_loader.fully_loaded)
                self.assertTrue(new_loader.fully_loaded)
                self.assertEqual(allmodules.aliases, {"ea": "ext --ok"})
                updater.full_restart_complete.assert_awaited_once_with(False)
                old_loader.update_modules_in_db.assert_not_called()
                if stage == "stage2a":
                    old_loader.download_and_install.assert_not_awaited()

    async def test_junk_collector_and_bot_watcher_skip_unready_modules_until_ready(self):
        from heroku.inline.events import Events

        db = FakeDB()
        allmodules = make_modules_registry(db, tg_id=70)
        for attr in (
            "register_watchers",
            "register_raw_handlers",
            "register_bot_update_handlers",
        ):
            delattr(allmodules, attr)

        bot_watcher_calls = []

        class PendingExtMod(core_loader.Module):
            strings = {"name": "PendingExt"}
            __origin__ = "<file>"

            @core_loader.command()
            async def pendcmd(self, message):
                return "ok"

            @core_loader.watcher()
            async def pend_watcher(self, message):
                pass

            async def bot_watcher(self, message):
                bot_watcher_calls.append(message.text)

        mod = PendingExtMod()
        mod.name = "PendingExt"
        await allmodules.complete_registration(mod)
        # Newly registered module starts with _ratko_ready = False
        self.assertFalse(mod._ratko_ready)

        # Build a minimal Events host for _message_handler
        class FakeInlineHost(Events):
            def __init__(self, mods):
                self._allmodules = mods

            def _bot_message(self, raw):
                return raw

        inline_host = FakeInlineHost(allmodules)
        fake_pm = SimpleNamespace(
            is_private=True,
            chat=SimpleNamespace(type="private"),
            text="hello",
        )

        # Helper to run exactly ONE sweep of _junk_collector
        async def run_one_junk_sweep():
            allmodules._tables_dirty = True
            calls = 0

            async def one_tick_sleep(_delay):
                nonlocal calls
                calls += 1
                if calls >= 2:
                    raise asyncio.CancelledError

            with patch.object(core_loader.asyncio, "sleep", side_effect=one_tick_sleep):
                with self.assertRaises(asyncio.CancelledError):
                    await allmodules._junk_collector()

        # Before send_ready_one: _junk_collector skips unready mod AND bot_watcher is skipped!
        await run_one_junk_sweep()
        self.assertNotIn("pend", allmodules.commands)
        self.assertEqual(allmodules.watchers, [])

        await inline_host._message_handler(fake_pm)
        self.assertEqual(bot_watcher_calls, [])

        # Complete readiness via send_ready_one -> _ratko_ready becomes True
        await allmodules.send_ready_one(mod)
        self.assertTrue(mod._ratko_ready)
        self.assertIn("pend", allmodules.commands)
        self.assertEqual(len(allmodules.watchers), 1)

        # After ready: _junk_collector keeps mod's handlers AND bot_watcher runs!
        await run_one_junk_sweep()
        self.assertIn("pend", allmodules.commands)
        self.assertEqual(len(allmodules.watchers), 1)

        await inline_host._message_handler(fake_pm)
        self.assertEqual(bot_watcher_calls, ["hello"])

        # Unloading mod skips bot_watcher even if _ratko_ready was True
        mod._unloading = True
        await inline_host._message_handler(fake_pm)
        self.assertEqual(bot_watcher_calls, ["hello"])

    async def test_mlcmd_and_help_handle_dict_strings_and_unregistered_commands_safely(self):
        from heroku.modules import help as help_module

        db = FakeDB()
        allmodules = make_modules_registry(db, tg_id=71)

        class RawDictMod(core_loader.Module):
            strings = {"name": "RawDict"}
            __origin__ = "<file>"
            __source__ = "# meta developer: @test\nclass RawDictMod: pass\n"

            @core_loader.command()
            async def unregcmd(self, message):
                """Unregistered command doc"""
                return "ok"

        raw_mod = RawDictMod()
        raw_mod.name = "RawDict"
        raw_mod.allmodules = allmodules
        raw_mod.internal_init()
        loader_mod = make_real_loader_mod(allmodules, db)
        loader_mod.name = "Loader"
        loader_mod.fully_loaded = False
        # Deliberately keep raw_mod.strings as plain dict and do NOT register commands in allmodules.commands
        self.assertIs(type(raw_mod.strings), dict)
        allmodules.modules = [loader_mod, raw_mod]
        allmodules.check_security = AsyncMock(return_value=True)

        # 1. Help.find_aliases + Help.modhelp + Help.help
        help_mod = object.__new__(help_module.Help)
        help_mod.allmodules = allmodules
        help_mod.inline = allmodules.inline
        help_mod._client = allmodules.client
        help_mod.client = SimpleNamespace(heroku_me=SimpleNamespace(premium=True))
        help_mod.lookup = allmodules.lookup
        help_mod.get_prefix = lambda: "."
        help_mod.get = lambda key, default=None: [] if key == "hide" else default
        help_mod.config = {
            "core_emoji": "•",
            "plain_emoji": "•",
            "empty_emoji": "•",
            "desc_icon": "i",
            "command_emoji": "•",
            "banner_url": None,
            "media_quote": False,
            "invert_media": False,
            "show_preview_in_help": False,
            "rich_mode": False,
        }
        help_mod.strings = {
            "name": "Help",
            "undoc": "undoc",
            "developer": "dev {}",
            "not_exact": "not_exact",
            "core_notice": "core",
            "all_header": "mods {} hidden {}",
            "not_found": "not_found {}",
            "did_you_mean": "dym {}",
            "help_lib": "lib {}",
            "partial_load": "still loading",
        }

        self.assertEqual(help_mod.find_aliases("unreg"), [])
        with patch.object(help_module.utils, "answer_with_media_fallback", AsyncMock()) as ans_fb:
            await help_mod.modhelp(SimpleNamespace(), "RawDict")
        ans_fb.assert_awaited_once()
        self.assertIn("RawDict", ans_fb.await_args.args[1])

        with patch.object(help_module.utils, "answer_with_media_fallback", AsyncMock()) as ans_all:
            await help_mod.help(".help")
        ans_all.assert_awaited_once()
        self.assertIn("RawDict", ans_all.await_args.args[1])
        self.assertIn("still loading", ans_all.await_args.args[1])

        # 2. LoaderMod.mlcmd with raw dict strings does not raise TypeError
        loader_mod.lookup = allmodules.lookup
        loader_mod.strings.update(
            {
                "args": "args",
                "ml_load_module": "loading",
                "404": "404",
                "no_ml": "no_ml {}",
                "link": "link {class_name}",
                "file": "file {class_name}",
                "not_exact": "",
            }
        )
        fake_py_mod = SimpleNamespace(
            __loader__=SimpleNamespace(data=b"class RawDictMod: pass\n")
        )
        with (
            patch.object(loader_module.utils, "answer", AsyncMock()) as ml_answer,
            patch.object(loader_module.inspect, "getmodule", return_value=fake_py_mod),
        ):
            await loader_mod.mlcmd(".ml RawDict")
        self.assertEqual(ml_answer.await_count, 2)
        self.assertIn("RawDict", ml_answer.await_args_list[-1].args[1])

    async def test_register_external_configures_immediately_before_yielding_to_next_file(self):
        db = FakeDB()
        allmodules = make_modules_registry(db, tg_id=72)
        allmodules.translator = SimpleNamespace(
            load_module_translations=AsyncMock(return_value={}),
            getkey=lambda key: False,
            db=db,
        )

        p1 = Path(self.tmpdir) / "FirstImmMod_72.py"
        p2 = Path(self.tmpdir) / "BrokenImmMod_72.py"
        p3 = Path(self.tmpdir) / "ThirdImmMod_72.py"

        p1.write_text(
            "from heroku import loader\n"
            "class FirstImmMod(loader.Module):\n"
            "    strings = {'name': 'FirstImm'}\n"
            "    def __init__(self):\n"
            "        self.config_calls = 0\n"
            "    def config_complete(self):\n"
            "        self.config_calls += 1\n"
            "    @loader.command()\n"
            "    async def firstimm(self, message):\n"
            "        return '1'\n",
            encoding="utf-8",
        )
        p2.write_text(
            "from heroku import loader\n"
            "class BrokenImmMod(loader.Module):\n"
            "    strings = {'name': 'BrokenImm'}\n"
            "    def config_complete(self):\n"
            "        raise RuntimeError('broken cfg')\n",
            encoding="utf-8",
        )
        p3.write_text(
            "from heroku import loader\n"
            "class ThirdImmMod(loader.Module):\n"
            "    strings = {'name': 'ThirdImm'}\n"
            "    def __init__(self):\n"
            "        self.config_calls = 0\n"
            "    def config_complete(self):\n"
            "        self.config_calls += 1\n"
            "    @loader.command()\n"
            "    async def thirdimm(self, message):\n"
            "        return '3'\n",
            encoding="utf-8",
        )

        # Observe module state at every await asyncio.sleep(0) yield between files
        snapshots = []
        real_sleep = asyncio.sleep

        async def spy_sleep(delay):
            snapshots.append(
                [
                    (
                        m.__class__.__name__,
                        isinstance(m.strings, core_loader.Strings),
                        getattr(m, "_ratko_configured", False),
                    )
                    for m in allmodules.modules
                ]
            )
            await real_sleep(delay)

        ordered = [str(p1), str(p2), str(p3)]
        with (
            patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir),
            patch.object(core_loader, "_iter_module_files", return_value=ordered),
            patch.object(core_loader.asyncio, "sleep", side_effect=spy_sleep),
            patch.object(core_loader.logger, "exception"),
        ):
            loaded = await allmodules.register_external()
            self.addCleanup(self._cleanup_modules, allmodules)
            await allmodules.init_external_modules(loaded)

        # At yield #2 (right before BrokenImmMod), FirstImmMod is ALREADY configured!
        self.assertEqual(snapshots[1], [("FirstImmMod", True, True)])
        # At yield #3 (right before ThirdImmMod), BrokenImmMod was already removed!
        self.assertEqual(snapshots[2], [("FirstImmMod", True, True)])

        # BrokenImmMod removed; FirstImmMod & ThirdImmMod configured EXACTLY ONCE and ready
        self.assertEqual(
            [m.__class__.__name__ for m in loaded], ["FirstImmMod", "ThirdImmMod"]
        )
        self.assertEqual(
            [m.__class__.__name__ for m in allmodules.modules],
            ["FirstImmMod", "ThirdImmMod"],
        )
        for mod in loaded:
            self.assertEqual(mod.config_calls, 1)
            self.assertTrue(mod._ratko_ready)
        self.assertIn("firstimm", allmodules.commands)
        self.assertIn("thirdimm", allmodules.commands)

    async def test_skip_existing_handles_mismatched_stem_and_mid_install_requirements_races(self):
        db = FakeDB()
        allmodules = make_modules_registry(db, tg_id=73)
        allmodules.translator = SimpleNamespace(
            load_module_translations=AsyncMock(return_value={}),
            getkey=lambda key: False,
            db=db,
        )

        # 1. Mismatched filename stem: legacy_file_73.py defines RealFooMod, which is already active
        unloaded_active = False

        class RealFooMod(core_loader.Module):
            strings = {"name": "RealFoo"}
            __origin__ = "https://example.com/real_foo.py"
            marker = "active-user-version"

            async def on_unload(self):
                nonlocal unloaded_active
                unloaded_active = True

        active_foo = RealFooMod()
        active_foo.name = "RealFoo"
        active_foo.allmodules = allmodules
        active_foo.internal_init()
        allmodules.modules = [active_foo]

        legacy_path = Path(self.tmpdir) / "legacy_file_73.py"
        legacy_path.write_text(
            "from heroku import loader\n"
            "class RealFooMod(loader.Module):\n"
            "    strings = {'name': 'RealFoo'}\n"
            "    marker = 'stale-legacy-disk'\n",
            encoding="utf-8",
        )

        with (
            patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir),
            patch.object(core_loader, "_iter_module_files", return_value=[str(legacy_path)]),
        ):
            loaded1 = await allmodules.register_external()

        self.assertEqual(loaded1, [])
        self.assertEqual(allmodules.modules, [active_foo])
        self.assertFalse(unloaded_active)
        self.assertEqual(active_foo.marker, "active-user-version")
        self.assertNotIn("heroku.modules.legacy_file_73", sys.modules)

        # 2. Mid-install_requirements race: user installs NeedsPkgMod via .dlmod during pip install
        class NeedsPkgMod(core_loader.Module):
            strings = {"name": "NeedsPkg"}
            __origin__ = "https://example.com/fresh_pkg.py"
            marker = "fresh-during-pip"

        fresh_pkg_mod = NeedsPkgMod()
        fresh_pkg_mod.name = "NeedsPkg"
        fresh_pkg_mod.allmodules = allmodules
        fresh_pkg_mod.internal_init()

        pkg_flag = {"installed": False}
        pkg_path = Path(self.tmpdir) / "NeedsPkgMod_73.py"
        pkg_path.write_text(
            "# requires: demo-pkg\n"
            "from heroku import loader\n"
            "import builtins\n"
            "if not getattr(builtins, '_ratko_test_pkg_ready', False):\n"
            "    raise ModuleNotFoundError('missing', name='demo_pkg')\n"
            "class NeedsPkgMod(loader.Module):\n"
            "    strings = {'name': 'NeedsPkg'}\n"
            "    marker = 'stale-pip-disk'\n",
            encoding="utf-8",
        )

        async def fake_install_reqs_race_install(reqs):
            # User runs .dlmod NeedsPkgMod while pip install is running
            allmodules.modules.append(fresh_pkg_mod)
            pkg_flag["installed"] = True
            __import__("builtins")._ratko_test_pkg_ready = True
            return True

        fake_loader = SimpleNamespace(
            install_requirements=AsyncMock(side_effect=fake_install_reqs_race_install)
        )
        orig_lookup = allmodules.lookup
        allmodules.lookup = lambda name: fake_loader if name == "LoaderMod" else orig_lookup(name)
        try:
            with (
                patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir),
                patch.object(core_loader, "_iter_module_files", return_value=[str(pkg_path)]),
            ):
                loaded2 = await allmodules.register_external()
        finally:
            allmodules.lookup = orig_lookup
            if hasattr(__import__("builtins"), "_ratko_test_pkg_ready"):
                delattr(__import__("builtins"), "_ratko_test_pkg_ready")

        self.assertEqual(loaded2, [])
        self.assertIn(fresh_pkg_mod, allmodules.modules)
        self.assertEqual(
            [m for m in allmodules.modules if m.__class__.__name__ == "NeedsPkgMod"],
            [fresh_pkg_mod],
        )
        self.assertNotIn("heroku.modules.NeedsPkgMod_73", sys.modules)

        # 3. Mid-install_requirements race: file is deleted during pip install
        del_path = Path(self.tmpdir) / "DelDuringPipMod_73.py"
        del_path.write_text(
            "# requires: demo-pkg\n"
            "from heroku import loader\n"
            "import builtins\n"
            "if not getattr(builtins, '_ratko_test_del_ready', False):\n"
            "    raise ModuleNotFoundError('missing', name='demo_pkg')\n"
            "class DelDuringPipMod(loader.Module):\n"
            "    strings = {'name': 'DelDuringPip'}\n",
            encoding="utf-8",
        )

        async def fake_install_reqs_race_delete(reqs):
            del_path.unlink(missing_ok=True)
            __import__("builtins")._ratko_test_del_ready = True
            return True

        fake_loader_del = SimpleNamespace(
            install_requirements=AsyncMock(side_effect=fake_install_reqs_race_delete)
        )
        allmodules.lookup = lambda name: fake_loader_del if name == "LoaderMod" else orig_lookup(name)
        try:
            with (
                patch.object(core_loader, "LOADED_MODULES_DIR", self.tmpdir),
                patch.object(core_loader, "_iter_module_files", return_value=[str(del_path)]),
            ):
                loaded3 = await allmodules.register_external()
        finally:
            allmodules.lookup = orig_lookup
            if hasattr(__import__("builtins"), "_ratko_test_del_ready"):
                delattr(__import__("builtins"), "_ratko_test_del_ready")

        self.assertEqual(loaded3, [])
        self.assertFalse(
            any(m.__class__.__name__ == "DelDuringPipMod" for m in allmodules.modules)
        )
        self.assertNotIn("heroku.modules.DelDuringPipMod_73", sys.modules)

        # 4. Active namespace already in sys.modules -> skip before overwriting sys.modules
        from types import ModuleType

        existing_ns_mod = ModuleType("heroku.modules.DupNs_73")
        sys.modules["heroku.modules.DupNs_73"] = existing_ns_mod
        self.addCleanup(sys.modules.pop, "heroku.modules.DupNs_73", None)
        active_foo.__python_module__ = existing_ns_mod
        spec_dup = core_loader.importlib.machinery.ModuleSpec(
            "heroku.modules.DupNs_73",
            core_loader.StringLoader(
                "from heroku import loader\nclass AnotherMod(loader.Module):\n    strings = {'name': 'Another'}\n",
                "<file>",
            ),
            origin="<file>",
        )
        res_dup = await allmodules.register_module(
            spec_dup, "heroku.modules.DupNs_73", "<file>", skip_existing=True
        )
        self.assertIsNone(res_dup)
        self.assertIs(sys.modules["heroku.modules.DupNs_73"], existing_ns_mod)

    async def test_update_modules_syncs_aliases_in_finally_even_on_stage2_exception(self):
        for fail_where in ("stage2a", "stage2b"):
            with self.subTest(fail_where=fail_where):
                db = FakeDB(
                    {
                        ("LoaderMod", "loaded_modules"): {
                            "RemoteMod": "https://example.com/remote.py"
                        }
                    }
                )
                allmodules = make_modules_registry(db, tg_id=74)
                allmodules.commands = {"ping": Mock()}
                initial_aliases = {"p": "ping", "dead": "removedcmd arg"}
                settings = FakeSettings(aliases=initial_aliases)
                updater = SimpleNamespace(full_restart_complete=AsyncMock())
                loader_mod = make_real_loader_mod(
                    allmodules,
                    db,
                    auto_update=(fail_where == "stage2b"),
                    settings=settings,
                    updater=updater,
                )
                allmodules.modules = [loader_mod]
                # Pre-populate aliases including a dead alias as client_ready() does
                allmodules.add_aliases(initial_aliases)
                self.assertIn("dead", allmodules.aliases)

                if fail_where == "stage2a":
                    allmodules.register_external = AsyncMock(
                        side_effect=RuntimeError("stage2a unexpected crash")
                    )
                else:
                    allmodules.register_external = AsyncMock(return_value=[])
                    loader_mod._get_modules_to_load = AsyncMock(
                        side_effect=RuntimeError("stage2b unexpected crash")
                    )

                with patch.object(loader_module.logger, "exception"):
                    await loader_mod._update_modules()

                # Dead alias MUST be pruned from memory even on exception; DB preserved!
                self.assertEqual(allmodules.aliases, {"p": "ping"})
                self.assertEqual(settings.get("aliases"), initial_aliases)
                self.assertTrue(loader_mod.fully_loaded)
                updater.full_restart_complete.assert_awaited_once_with(False)

    async def test_update_modules_cancelled_mid_stage2_skips_finalization(self):
        for cancel_where in ("register_external", "init_external_modules"):
            with self.subTest(cancel_where=cancel_where):
                db = FakeDB()
                allmodules = make_modules_registry(db, tg_id=75)
                settings = FakeSettings(aliases={"p": "ping"})
                updater = SimpleNamespace(full_restart_complete=AsyncMock())
                loader_mod = make_real_loader_mod(
                    allmodules, db, auto_update=False, settings=settings, updater=updater
                )
                allmodules.modules = [loader_mod]
                sync_spy = Mock(wraps=loader_mod._sync_aliases_from_settings)
                loader_mod._sync_aliases_from_settings = sync_spy

                entered = asyncio.Event()

                async def blocking_register_external():
                    if cancel_where == "register_external":
                        entered.set()
                        await asyncio.Event().wait()
                    return [SimpleNamespace()]

                async def blocking_init_external(loaded):
                    if cancel_where == "init_external_modules":
                        entered.set()
                        await asyncio.Event().wait()

                allmodules.register_external = blocking_register_external
                allmodules.init_external_modules = blocking_init_external

                task = asyncio.create_task(loader_mod._update_modules())
                await asyncio.wait_for(entered.wait(), timeout=2.0)
                task.cancel()
                with self.assertRaises(asyncio.CancelledError):
                    await task

                self.assertFalse(loader_mod.fully_loaded)
                sync_spy.assert_not_called()
                updater.full_restart_complete.assert_not_awaited()


class PipRequirementsImprovementsTest(unittest.IsolatedAsyncioTestCase):
    def _cleanup_module(self, mod):
        py_mod = getattr(mod, "__python_module__", None)
        if py_mod is not None:
            sys.modules.pop(py_mod.__name__, None)

    def test_parse_pip_requirements_multiline_tolerant_commas_specs_and_search_mock(self):
        doc = (
            "# requires:   foo,   bar\t\tbaz\r\n"
            "# Requires: foo,qux  pkg>=1.0,<2.0  other[a,b]  combo[x,y]>=2.0,!=2.5,nextpkg\n"
            "#REQUIRES:git+https://github.com/user/repo.git@main#egg=demo -r _bad .bad\n"
            "# requires:   \n"
        )
        self.assertEqual(
            core_loader.parse_pip_requirements(doc),
            [
                "foo",
                "bar",
                "baz",
                "qux",
                "pkg>=1.0,<2.0",
                "other[a,b]",
                "combo[x,y]>=2.0,!=2.5",
                "nextpkg",
                "git+https://github.com/user/repo.git@main#egg=demo",
            ],
        )

        # Compatibility with monkeypatched search()-only objects (no finditer)
        real_pattern = core_loader.VALID_PIP_PACKAGES

        class SearchOnlyPattern:
            def search(self, text):
                return real_pattern.search(text)

        with patch.object(core_loader, "VALID_PIP_PACKAGES", SearchOnlyPattern()):
            self.assertEqual(
                core_loader.parse_pip_requirements("# Requires: alpha, beta\n# requires: gamma\n"),
                ["alpha", "beta"],
            )

    async def test_install_requirements_skips_installed_bare_packages_and_honors_specs_and_force(self):
        db = FakeDB()
        allmodules = make_modules_registry(db)
        loader_mod = make_real_loader_mod(allmodules, db)

        installed = {"aiohttp", "pyyaml"}

        def fake_distribution(name):
            if name.lower() in installed:
                return SimpleNamespace(name=name)
            raise loader_module.importlib.metadata.PackageNotFoundError(name)

        fake_proc = SimpleNamespace(
            returncode=0,
            communicate=AsyncMock(return_value=(b"", b"")),
        )
        spawn_mock = AsyncMock(return_value=fake_proc)

        with (
            patch.object(
                loader_module.importlib.metadata,
                "distribution",
                side_effect=fake_distribution,
            ),
            patch.object(
                loader_module.asyncio,
                "create_subprocess_exec",
                spawn_mock,
            ),
            patch.object(loader_module.utils, "ensure_child_watcher"),
        ):
            # 1. All bare packages already installed -> returns True without spawning pip
            self.assertTrue(await loader_mod.install_requirements(["aiohttp", "PyYAML"]))
            spawn_mock.assert_not_awaited()

            # 2. Mix of installed bare + missing bare -> installs ONLY missing
            self.assertTrue(
                await loader_mod.install_requirements(["aiohttp", "missing-pkg"])
            )
            spawn_mock.assert_awaited_once()
            cmd_args = spawn_mock.await_args.args
            self.assertIn("missing-pkg", cmd_args)
            self.assertNotIn("aiohttp", cmd_args)

            # 3. Versioned specs, extras, URLs, markers ALWAYS invoke pip even if base installed
            for spec in (
                "aiohttp>=3.9",
                "aiohttp[speedups]",
                "git+https://example.com/aiohttp.git",
                "aiohttp; sys_platform != 'win32'",
            ):
                spawn_mock.reset_mock()
                self.assertTrue(await loader_mod.install_requirements([spec]))
                spawn_mock.assert_awaited_once()
                self.assertIn(spec, spawn_mock.await_args.args)

            # 4. force=True bypasses metadata check even for installed bare package
            spawn_mock.reset_mock()
            self.assertTrue(
                await loader_mod.install_requirements(["aiohttp"], force=True)
            )
            spawn_mock.assert_awaited_once()
            self.assertIn("aiohttp", spawn_mock.await_args.args)

    async def test_multi_package_undeclared_import_retry_and_repeat_or_cap_stop(self):
        source = (
            "from heroku import loader\n"
            "class MultiDepMod(loader.Module):\n"
            "    strings = {'name': 'MultiDep'}\n"
        )

        # 1. Installs 2 distinct undeclared packages sequentially, then loads cleanly
        allmodules = make_modules_registry(FakeDB())
        loader_mod = make_real_loader_mod(allmodules)
        loader_mod.install_requirements = AsyncMock(return_value=True)
        real_register = allmodules.register_module
        attempts = 0

        async def two_missing_register(spec, module_name, origin="<core>", **kwargs):
            nonlocal attempts
            attempts += 1
            if attempts == 1:
                raise ModuleNotFoundError("No module named 'first_pkg'", name="first_pkg")
            if attempts == 2:
                raise ModuleNotFoundError("No module named 'second_pkg'", name="second_pkg")
            return await real_register(spec, module_name, origin, **kwargs)

        allmodules.register_module = two_missing_register
        ok = await loader_mod.load_module(source, None, save_fs=False)
        self.assertTrue(ok)
        for mod in allmodules.modules:
            self.addCleanup(self._cleanup_module, mod)
        self.assertEqual(
            [
                (call.args[0], call.kwargs)
                for call in loader_mod.install_requirements.await_args_list
            ],
            [
                (["first_pkg"], {"force": True}),
                (["second_pkg"], {"force": True}),
            ],
        )

        # 2. Repeated same package stops cleanly after 1 attempt and prompts restart
        allmodules2 = make_modules_registry(FakeDB())
        loader_mod2 = make_real_loader_mod(allmodules2)
        loader_mod2.install_requirements = AsyncMock(return_value=True)
        loader_mod2.inline = SimpleNamespace(init_complete=True, form=AsyncMock())
        allmodules2.register_module = AsyncMock(
            side_effect=ModuleNotFoundError("No module named 'stuck_pkg'", name="stuck_pkg")
        )
        msg = SimpleNamespace()
        with patch.object(loader_module.utils, "answer", AsyncMock()):
            ok2 = await loader_mod2.load_module(source, msg, save_fs=False)
        self.assertFalse(ok2)
        loader_mod2.install_requirements.assert_awaited_once_with(
            ["stuck_pkg"], force=True
        )
        loader_mod2.inline.form.assert_awaited_once()

        # 3. More than 5 distinct undeclared packages stops cleanly at the cap of 5
        allmodules3 = make_modules_registry(FakeDB())
        loader_mod3 = make_real_loader_mod(allmodules3)
        loader_mod3.install_requirements = AsyncMock(return_value=True)
        loader_mod3.inline = SimpleNamespace(init_complete=True, form=AsyncMock())
        cap_idx = 0

        async def six_missing_register(*args, **kwargs):
            nonlocal cap_idx
            cap_idx += 1
            pkg = f"undeclared_{cap_idx}"
            raise ModuleNotFoundError(f"No module named '{pkg}'", name=pkg)

        allmodules3.register_module = six_missing_register
        ok3 = await loader_mod3.load_module(source, None, save_fs=False)
        self.assertFalse(ok3)
        self.assertEqual(loader_mod3.install_requirements.await_count, 5)
        self.assertEqual(
            [call.args[0] for call in loader_mod3.install_requirements.await_args_list],
            [[f"undeclared_{i}"] for i in range(1, 6)],
        )

        # 4. Backwards compat: did_requirements=True stops immediately with 0 installs
        allmodules4 = make_modules_registry(FakeDB())
        loader_mod4 = make_real_loader_mod(allmodules4)
        loader_mod4.install_requirements = AsyncMock(return_value=True)
        allmodules4.register_module = AsyncMock(
            side_effect=ModuleNotFoundError("No module named 'any_pkg'", name="any_pkg")
        )
        ok4 = await loader_mod4.load_module(
            source, None, did_requirements=True, save_fs=False
        )
        self.assertFalse(ok4)
        loader_mod4.install_requirements.assert_not_awaited()

    def test_parse_pip_requirements_ignores_docstrings_indented_comments_and_normalizes_pep508(self):
        doc = (
            '\ufeff# requires: pkg[a, b]  pkg2 >= 1.0, < 2.0  # inline "comment" кириллица\n'
            "# Requires: pkg3 >= 1.0, != 1.5, pkg4, pkg5  # another comment\n"
            "# requires: git+https://github.com/user/repo.git@main#egg=demo # dev branch\n"
            '"""\n'
            "# requires: fake_in_docstring\n"
            '"""\n'
            "TEMPLATE = '''\n"
            "# requires: fake_in_template\n"
            "'''\n"
            "class Demo:\n"
            "    # Requires: admin rights\n"
            "    # requires: fake_indented\n"
            "    pass\n"
        )
        self.assertEqual(
            core_loader.parse_pip_requirements(doc),
            [
                "pkg[a,b]",
                "pkg2>=1.0,<2.0",
                "pkg3>=1.0,!=1.5",
                "pkg4",
                "pkg5",
                "git+https://github.com/user/repo.git@main#egg=demo",
            ],
        )

        # Malformed Python after header still extracts column-0 header requirements
        malformed = "# requires: goodpkg # keep me\ndef broken(\n"
        self.assertEqual(core_loader.parse_pip_requirements(malformed), ["goodpkg"])

        # Unclosed docstring does NOT falsely parse `# requires:` inside the string
        unclosed_doc = 'x = """\n# requires: trapped_in_unclosed_string\n'
        self.assertEqual(core_loader.parse_pip_requirements(unclosed_doc), [])

    async def test_bare_installed_requires_retries_once_with_force_true_on_import_error(self):
        # 1. Bare `# requires: orjson` already installed: Pass 1 skips pip,
        #    ImportError('cannot import name new_api from orjson') retries ONCE with force=True,
        #    and succeeds when the forced upgrade fixes the import.
        source_orjson = (
            "# requires: orjson\n"
            "from heroku import loader\n"
            "class OrjsonUpgradeMod(loader.Module):\n"
            "    strings = {'name': 'OrjsonUpgrade'}\n"
        )
        allmodules = make_modules_registry(FakeDB())
        loader_mod = make_real_loader_mod(allmodules)
        pip_calls = []

        async def fake_spawn(*cmd, **kwargs):
            pip_calls.append(cmd)
            return SimpleNamespace(returncode=0, communicate=AsyncMock(return_value=(b"", b"")))

        real_register = allmodules.register_module
        reg_attempts = 0

        async def upgrade_needed_register(spec, module_name, origin="<core>", **kwargs):
            nonlocal reg_attempts
            reg_attempts += 1
            if reg_attempts == 1:
                raise ImportError(
                    "cannot import name 'new_api' from 'orjson'", name="orjson"
                )
            return await real_register(spec, module_name, origin, **kwargs)

        allmodules.register_module = upgrade_needed_register
        with (
            patch.object(loader_module.asyncio, "create_subprocess_exec", side_effect=fake_spawn),
            patch.object(loader_module.utils, "ensure_child_watcher"),
        ):
            ok = await loader_mod.load_module(source_orjson, None, save_fs=False)

        self.assertTrue(ok)
        for mod in allmodules.modules:
            self.addCleanup(self._cleanup_module, mod)
        # Exactly 1 pip invocation (the forced retry on ImportError; Pass 1 skipped pip!)
        self.assertEqual(len(pip_calls), 1)
        self.assertIn("orjson", pip_calls[0])

        # 2. If forced retry STILL fails with ImportError -> stops cleanly (no infinite loop!)
        allmodules2 = make_modules_registry(FakeDB())
        loader_mod2 = make_real_loader_mod(allmodules2)
        pip_calls2 = []

        async def fake_spawn2(*cmd, **kwargs):
            pip_calls2.append(cmd)
            return SimpleNamespace(returncode=0, communicate=AsyncMock(return_value=(b"", b"")))

        allmodules2.register_module = AsyncMock(
            side_effect=ImportError(
                "cannot import name 'never_exists' from 'orjson'", name="orjson"
            )
        )
        with (
            patch.object(loader_module.asyncio, "create_subprocess_exec", side_effect=fake_spawn2),
            patch.object(loader_module.utils, "ensure_child_watcher"),
        ):
            ok2 = await loader_mod2.load_module(source_orjson, None, save_fs=False)

        self.assertFalse(ok2)
        self.assertEqual(len(pip_calls2), 1)

        # 3. Aliased broken `# requires: opencv-python` (metadata present, `import cv2` fails):
        #    retries ONCE with `["opencv-python"]` (force=True) instead of `pip install cv2`!
        source_cv2 = (
            "# requires: opencv-python\n"
            "from heroku import loader\n"
            "class Cv2Mod(loader.Module):\n"
            "    strings = {'name': 'Cv2'}\n"
        )
        allmodules3 = make_modules_registry(FakeDB())
        loader_mod3 = make_real_loader_mod(allmodules3)
        pip_calls3 = []

        async def fake_spawn3(*cmd, **kwargs):
            pip_calls3.append(cmd)
            return SimpleNamespace(returncode=0, communicate=AsyncMock(return_value=(b"", b"")))

        real_register3 = allmodules3.register_module
        cv2_attempts = 0

        async def broken_cv2_register(spec, module_name, origin="<core>", **kwargs):
            nonlocal cv2_attempts
            cv2_attempts += 1
            if cv2_attempts == 1:
                raise ModuleNotFoundError("No module named 'cv2'", name="cv2")
            return await real_register3(spec, module_name, origin, **kwargs)

        allmodules3.register_module = broken_cv2_register
        with (
            patch.object(
                loader_module.importlib.metadata,
                "distribution",
                return_value=SimpleNamespace(name="opencv-python"),
            ),
            patch.object(loader_module.asyncio, "create_subprocess_exec", side_effect=fake_spawn3),
            patch.object(loader_module.utils, "ensure_child_watcher"),
        ):
            ok3 = await loader_mod3.load_module(source_cv2, None, save_fs=False)

        self.assertTrue(ok3)
        for mod in allmodules3.modules:
            self.addCleanup(self._cleanup_module, mod)
        self.assertEqual(len(pip_calls3), 1)
        self.assertIn("opencv-python", pip_calls3[0])
        self.assertNotIn("cv2", pip_calls3[0])

    async def test_install_requirements_force_kwarg_compatibility_for_legacy_kwargs_and_mocks(self):
        source = (
            "from heroku import loader\n"
            "class CompatDepMod(loader.Module):\n"
            "    strings = {'name': 'CompatDep'}\n"
        )

        # 1. Legacy 1-arg override `async def custom_install(reqs):` must NOT crash with TypeError
        seen_legacy = []

        async def custom_install(reqs):
            seen_legacy.append(reqs)
            return True

        allmodules1 = make_modules_registry(FakeDB())
        loader_mod1 = make_real_loader_mod(allmodules1)
        loader_mod1.install_requirements = custom_install
        real_reg1 = allmodules1.register_module
        n1 = 0

        async def fail_once1(spec, module_name, origin="<core>", **kwargs):
            nonlocal n1
            n1 += 1
            if n1 == 1:
                raise ModuleNotFoundError("No module named 'legacy_pkg'", name="legacy_pkg")
            return await real_reg1(spec, module_name, origin, **kwargs)

        allmodules1.register_module = fail_once1
        ok1 = await loader_mod1.load_module(source, None, save_fs=False)
        self.assertTrue(ok1)
        for mod in allmodules1.modules:
            self.addCleanup(self._cleanup_module, mod)
        self.assertEqual(seen_legacy, [["legacy_pkg"]])

        # 2. **kwargs wrapper receives force=True
        seen_kw = []

        async def kw_install(reqs, **kwargs):
            seen_kw.append((reqs, kwargs))
            return True

        allmodules2 = make_modules_registry(FakeDB())
        loader_mod2 = make_real_loader_mod(allmodules2)
        loader_mod2.install_requirements = kw_install
        real_reg2 = allmodules2.register_module
        n2 = 0

        async def fail_once2(spec, module_name, origin="<core>", **kwargs):
            nonlocal n2
            n2 += 1
            if n2 == 1:
                raise ModuleNotFoundError("No module named 'kw_pkg'", name="kw_pkg")
            return await real_reg2(spec, module_name, origin, **kwargs)

        allmodules2.register_module = fail_once2
        ok2 = await loader_mod2.load_module(source, None, save_fs=False)
        self.assertTrue(ok2)
        for mod in allmodules2.modules:
            self.addCleanup(self._cleanup_module, mod)
        self.assertEqual(seen_kw, [(["kw_pkg"], {"force": True})])

        # 3. Bare AsyncMock() receives force=True
        allmodules3 = make_modules_registry(FakeDB())
        loader_mod3 = make_real_loader_mod(allmodules3)
        loader_mod3.install_requirements = AsyncMock(return_value=True)
        real_reg3 = allmodules3.register_module
        n3 = 0

        async def fail_once3(spec, module_name, origin="<core>", **kwargs):
            nonlocal n3
            n3 += 1
            if n3 == 1:
                raise ModuleNotFoundError("No module named 'mock_pkg'", name="mock_pkg")
            return await real_reg3(spec, module_name, origin, **kwargs)

        allmodules3.register_module = fail_once3
        ok3 = await loader_mod3.load_module(source, None, save_fs=False)
        self.assertTrue(ok3)
        for mod in allmodules3.modules:
            self.addCleanup(self._cleanup_module, mod)
        loader_mod3.install_requirements.assert_awaited_once_with(
            ["mock_pkg"], force=True
        )

        # 4. Direct helper checks for legacy 1-arg, **kwargs, real method, and bare AsyncMock
        self.assertFalse(core_loader._callable_accepts_kwarg(custom_install, "force"))
        self.assertFalse(
            core_loader._callable_accepts_kwarg(
                AsyncMock(side_effect=custom_install), "force"
            )
        )
        self.assertTrue(core_loader._callable_accepts_kwarg(kw_install, "force"))
        self.assertTrue(
            core_loader._callable_accepts_kwarg(
                AsyncMock(side_effect=kw_install), "force"
            )
        )
        self.assertTrue(core_loader._callable_accepts_kwarg(AsyncMock(), "force"))
        self.assertTrue(
            core_loader._callable_accepts_kwarg(
                make_real_loader_mod(make_modules_registry(FakeDB())).install_requirements,
                "force",
            )
        )

    async def test_import_lib_uses_parse_pip_requirements_for_comma_separated_specs(self):
        lib_url = "https://example.com/demo_lib.py"
        lib_mod_name = f"heroku.libraries.{lib_url.replace('%', '%%').replace('.', '%d')}"
        self.addCleanup(sys.modules.pop, lib_mod_name, None)
        lib_code = (
            "# requires: foo, bar >= 1.0, < 2.0  # trailing comment\n"
            "import _ratko_nonexistent_lib_dep\n"
            "from heroku import loader\n"
            "class DemoLib(loader.Library):\n"
            "    developer = '@dev'\n"
        )
        mod = core_loader.Module()
        mod.allmodules = make_modules_registry(FakeDB())
        mod._client = mod.allmodules.client
        mod._db = mod.allmodules._db

        pip_cmds = []

        async def fake_spawn(*cmd, **kwargs):
            pip_cmds.append(cmd)
            return SimpleNamespace(wait=AsyncMock(return_value=1))

        with (
            patch("heroku.types.fetch_text", return_value=lib_code),
            patch("heroku.types.asyncio.create_subprocess_exec", side_effect=fake_spawn),
            patch("heroku.utils.ensure_child_watcher"),
        ):
            with self.assertRaises(ModuleNotFoundError):
                await mod.import_lib(lib_url)

        self.assertEqual(len(pip_cmds), 1)
        cmd = pip_cmds[0]
        self.assertIn("foo", cmd)
        self.assertNotIn("foo,", cmd)
        self.assertIn("bar>=1.0,<2.0", cmd)


if __name__ == "__main__":
    unittest.main()
