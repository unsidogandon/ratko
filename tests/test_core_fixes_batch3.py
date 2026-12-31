"""Regression tests for Batch 3 fixes (#2, #3, #5, #6, #7, #8, #9, #13, #22, #23, #24)."""

import asyncio
import collections
from collections.abc import Mapping
from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, MagicMock, patch

from ruamel.yaml import YAML

# inline.core participates in a pre-existing import cycle that is only
# resolved when heroku.main is imported first (as the entry point does)
import heroku.main  # noqa: F401
from heroku import utils, version
from heroku.dispatcher import CommandDispatcher
from heroku.modules.api_protection import APIRatelimiterMod, CONSTRUCTORS
from heroku.modules.heroku_backup import HerokuBackupMod
from heroku.modules.heroku_config import HerokuConfigMod
from heroku.modules.loader import LoaderMod
from heroku.modules.updater import UpdaterMod
from heroku.tl_cache import CustomTelegramClient
from heroku.types import Module
from heroku.utils.other import format_file_size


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

    def save(self):
        self.save_calls += 1
        return True


class LoaderUnloadFixesTest(unittest.IsolatedAsyncioTestCase):
    """Tests for #2 (force-unload DB safety), #9 (multi-module -f), #23 (comma-only)."""

    def _make_loader_mod(self, db, remaining_modules=None, remaining_libraries=None):
        mod = object.__new__(LoaderMod)
        mod._db = db
        mod.strings = {
            "no_class": "NO_CLASS",
            "unloaded": "{} Unloaded {}",
            "not_unloaded": "❌ Not unloaded",
            "unload_core": "🚫 Core {}",
            "cannot_unload_lib": "🚫 Lib",
            "modules_unloaded": "OK {unloaded_num}: {unloaded}",
            "modules_not_unloaded": "ERR {not_unloaded}: {errors}",
        }
        mod.get = lambda key, default=None: db.get("LoaderMod", key, default)
        mod.set = lambda key, value: db.set("LoaderMod", key, value)
        mod.lookup = lambda name: None
        mod.allmodules = SimpleNamespace(
            secure_boot=False,
            modules=list(remaining_modules or ()),
            libraries=list(remaining_libraries or ()),
            unload_module=AsyncMock(return_value=["InfoMod"]),
        )
        return mod

    async def test_force_unload_preserves_core_and_other_modules_db(self):
        class HerokuInfoMod:
            __module__ = "heroku.modules.heroku_info"
            name = "RatkoInfo"

        class OtherLoadedMod:
            __module__ = "ext.other"
            name = "KeepMe"

        db = _FakeDB(
            {
                "InfoMod": {"secret": 1},
                "Info": {"cached": True},
                "InfoMod.sub": {"x": 2},
                "Info_extra": {"y": 3},
                "HerokuInfoMod": {"banner": "keep"},
                "heroku.main": {"command_prefix": "."},
                "heroku.info": {"core": True},
                "ratko.info": {"core": True},
                "KeepMe": {"alive": True},
                "MyInfoHelper": {"unrelated": True},
            }
        )
        mod = self._make_loader_mod(
            db, remaining_modules=[HerokuInfoMod(), OtherLoadedMod()]
        )

        with patch("heroku.modules.loader.utils.unregister_placeholders"):
            result = await mod.unload_module("InfoMod", force=True)

        self.assertIn("Unloaded Info", result)
        self.assertNotIn("InfoMod", db)
        self.assertNotIn("Info", db)
        self.assertNotIn("InfoMod.sub", db)
        self.assertNotIn("Info_extra", db)
        # Protected keys MUST survive force-unload
        self.assertIn("HerokuInfoMod", db)
        self.assertIn("heroku.main", db)
        self.assertIn("heroku.info", db)
        self.assertIn("ratko.info", db)
        self.assertIn("KeepMe", db)
        self.assertIn("MyInfoHelper", db)

    async def test_force_unload_protects_remaining_module_same_base_name(self):
        class CoreSettingsMod:
            __module__ = "heroku.modules.settings"
            name = "Settings"

        db = _FakeDB(
            {
                "SettingsMod": {"external": 1},
                "Settings": {"core_setting": True},
                "Settings.sub": {"core_sub": True},
                "heroku.main": {"prefix": "."},
            }
        )
        mod = self._make_loader_mod(db, remaining_modules=[CoreSettingsMod()])
        mod.allmodules.unload_module = AsyncMock(return_value=["SettingsMod"])

        with patch("heroku.modules.loader.utils.unregister_placeholders"):
            await mod.unload_module("SettingsMod", force=True)

        self.assertNotIn("SettingsMod", db)
        self.assertIn("Settings", db)
        self.assertIn("Settings.sub", db)
        self.assertIn("heroku.main", db)

    async def test_force_unload_protects_loaded_libraries_and_core_exact_or_underscore_keys(self):
        class SharedLib:
            __module__ = "ext.shared_lib"
            name = "Shared"

        db = _FakeDB(
            {
                "SharedMod": {"external": 1},
                "Shared": {"lib_state": True},
                "Shared_data": {"lib_sub": True},
                "HerokuMod": {"external": 2},
                "heroku": {"core_root": True},
                "ratko": {"core_root": True},
                "heroku_internal": {"core_flag": True},
                "ratko_internal": {"core_flag": True},
            }
        )
        mod = self._make_loader_mod(db, remaining_libraries=[SharedLib()])
        mod.allmodules.unload_module = AsyncMock(
            return_value=["SharedMod", "HerokuMod", "RatkoMod"]
        )

        with patch("heroku.modules.loader.utils.unregister_placeholders"):
            await mod.unload_module("SharedMod", force=True)

        self.assertNotIn("SharedMod", db)
        self.assertNotIn("HerokuMod", db)
        self.assertIn("Shared", db)
        self.assertIn("Shared_data", db)
        self.assertIn("heroku", db)
        self.assertIn("ratko", db)
        self.assertIn("heroku_internal", db)
        self.assertIn("ratko_internal", db)

    async def test_multi_module_unloadmod_forwards_force_flag(self):
        db = _FakeDB()
        mod = self._make_loader_mod(db)
        calls = []

        async def fake_unload(name, force=False):
            calls.append((name, force))
            return f"✅ Unloaded {name}"

        mod.unload_module = fake_unload
        answered = []

        async def fake_answer(message, text):
            answered.append(text)

        msg = SimpleNamespace(raw_text=".unloadmod -f ModA, ModB")
        with (
            patch("heroku.modules.loader.utils.get_args_raw", return_value="-f ModA, ModB"),
            patch("heroku.modules.loader.utils.answer", side_effect=fake_answer),
        ):
            await mod.unloadmod(msg)

        self.assertEqual(calls, [("ModA", True), ("ModB", True)])
        self.assertEqual(len(answered), 1)
        self.assertIn("OK 2:", answered[0])

    async def test_comma_only_unloadmod_replies_no_class(self):
        db = _FakeDB()
        mod = self._make_loader_mod(db)
        mod.unload_module = AsyncMock()
        answered = []

        async def fake_answer(message, text):
            answered.append(text)

        msg = SimpleNamespace(raw_text=".unloadmod ,,,")
        with (
            patch("heroku.modules.loader.utils.get_args_raw", return_value=" , , , \n , "),
            patch("heroku.modules.loader.utils.answer", side_effect=fake_answer),
        ):
            await mod.unloadmod(msg)

        mod.unload_module.assert_not_awaited()
        self.assertEqual(answered, ["NO_CLASS"])


class UpdaterRollbackAndIntegerHardeningTest(unittest.IsolatedAsyncioTestCase):
    """Tests for #5, #22, #24, and #3 (no .ubstop)."""

    def _make_updater(self):
        mod = object.__new__(UpdaterMod)
        mod.strings = {
            "invalid_args": "INVALID_ARGS",
            "rollback_too_far": "TOO_FAR",
            "rollback_confirm": "CONFIRM {num}",
            "rollback_process": "ROLLING {num}",
        }
        mod.inline = SimpleNamespace(form=AsyncMock())
        mod.restart_common = AsyncMock()
        return mod

    def test_ubstop_completely_removed_from_updater_and_langpacks(self):
        self.assertFalse(hasattr(UpdaterMod, "ubstop"))
        self.assertFalse(hasattr(UpdaterMod, "ubstop_func"))

        yaml = YAML(typ="safe")
        langpacks = sorted(Path("heroku/langpacks").glob("*.yml"))
        self.assertEqual(len(langpacks), 11)

        for path in langpacks:
            data = yaml.load(path.read_text(encoding="utf-8"))
            self.assertIsInstance(data, dict, path.name)
            for section_name, section in data.items():
                if not isinstance(section, dict):
                    continue
                for key in ("ub_stop", "stop_ub_confirm", "_cmd_doc_ubstop"):
                    self.assertNotIn(
                        key,
                        section,
                        f"{path.name} section {section_name!r} still defines {key!r}",
                    )

    async def test_rollback_rejects_no_git_and_invalid_inputs(self):
        mod = self._make_updater()
        msg = SimpleNamespace()

        # NO_GIT check
        answered = []
        with (
            patch.object(version, "NO_GIT", True),
            patch("heroku.modules.updater.utils.answer", side_effect=lambda m, t: answered.append(t)),
        ):
            await mod.rollback(msg)
        self.assertEqual(len(answered), 1)
        self.assertIn("--no-git", answered[0])
        mod.inline.form.assert_not_awaited()

        # Invalid arguments: 0, 11, non-ASCII digit, huge digit string
        cases = [
            ("0", "INVALID_ARGS"),
            ("11", "TOO_FAR"),
            ("²", "INVALID_ARGS"),
            ("5" * 5000, "INVALID_ARGS"),
            ("-2", "INVALID_ARGS"),
            ("", "INVALID_ARGS"),
        ]
        for raw, expected in cases:
            answered.clear()
            with (
                patch.object(version, "NO_GIT", False),
                patch("heroku.modules.updater.utils.get_args_raw", return_value=raw),
                patch(
                    "heroku.modules.updater.utils.answer",
                    side_effect=lambda m, t: answered.append(t),
                ),
            ):
                await mod.rollback(msg)
            self.assertEqual(answered, [expected], f"unexpected response for {raw[:20]!r}")
            mod.inline.form.assert_not_awaited()

    async def test_rollback_confirm_rejects_no_git_and_out_of_range(self):
        mod = self._make_updater()
        call = SimpleNamespace()

        answered = []
        with (
            patch.object(version, "NO_GIT", True),
            patch("heroku.modules.updater.utils.answer", side_effect=lambda m, t: answered.append(t)),
            patch("heroku.modules.updater.asyncio.create_subprocess_exec") as mock_exec,
        ):
            await mod.rollback_confirm(call, 2)
        self.assertIn("--no-git", answered[0])
        mock_exec.assert_not_called()
        mod.restart_common.assert_not_awaited()

        for bad in (0, 11, "0", "11", "²", "9" * 5000):
            answered.clear()
            with (
                patch.object(version, "NO_GIT", False),
                patch(
                    "heroku.modules.updater.utils.answer",
                    side_effect=lambda m, t: answered.append(t),
                ),
                patch("heroku.modules.updater.asyncio.create_subprocess_exec") as mock_exec,
            ):
                await mod.rollback_confirm(call, bad)
            self.assertTrue(answered)
            mock_exec.assert_not_called()
            mod.restart_common.assert_not_awaited()

    async def test_rollback_confirm_awaits_process_and_only_restarts_on_zero_exit(self):
        mod = self._make_updater()
        call = SimpleNamespace()
        expected_root = Path(version.__file__).resolve().parent.parent

        # 1. Non-zero exit -> error response, NO restart
        failed_proc = MagicMock()
        failed_proc.returncode = 128
        failed_proc.communicate = AsyncMock(return_value=(b"", b"fatal: bad revision"))
        answered = []

        with (
            patch.object(version, "NO_GIT", False),
            patch("heroku.modules.updater.utils.ensure_child_watcher"),
            patch(
                "heroku.modules.updater.utils.answer",
                side_effect=lambda m, t: answered.append(t),
            ),
            patch(
                "heroku.modules.updater.asyncio.create_subprocess_exec",
                new=AsyncMock(return_value=failed_proc),
            ) as mock_exec,
        ):
            await mod.rollback_confirm(call, 2)

        mock_exec.assert_awaited_once_with(
            "git",
            "reset",
            "--hard",
            "HEAD~2",
            cwd=expected_root,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
        )
        failed_proc.communicate.assert_awaited_once()
        mod.restart_common.assert_not_awaited()
        self.assertTrue(any("Rollback failed" in text for text in answered))

        # 2. Timeout -> kills process, error response, NO restart
        slow_proc = MagicMock()
        slow_proc.kill = MagicMock()
        slow_proc.communicate = AsyncMock(side_effect=[asyncio.TimeoutError(), (b"", b"")])
        answered.clear()

        with (
            patch.object(version, "NO_GIT", False),
            patch("heroku.modules.updater.utils.ensure_child_watcher"),
            patch(
                "heroku.modules.updater.utils.answer",
                side_effect=lambda m, t: answered.append(t),
            ),
            patch(
                "heroku.modules.updater.asyncio.create_subprocess_exec",
                new=AsyncMock(return_value=slow_proc),
            ),
        ):
            await mod.rollback_confirm(call, 3)

        slow_proc.kill.assert_called_once()
        mod.restart_common.assert_not_awaited()
        self.assertTrue(any("timed out" in text for text in answered))

        # 2b. OSError (FileNotFoundError) when spawning git -> error response, NO restart
        answered.clear()
        with (
            patch.object(version, "NO_GIT", False),
            patch("heroku.modules.updater.utils.ensure_child_watcher"),
            patch(
                "heroku.modules.updater.utils.answer",
                side_effect=lambda m, t: answered.append(t),
            ),
            patch(
                "heroku.modules.updater.asyncio.create_subprocess_exec",
                new=AsyncMock(side_effect=FileNotFoundError("git not found")),
            ),
        ):
            await mod.rollback_confirm(call, 2)

        mod.restart_common.assert_not_awaited()
        self.assertTrue(
            any("Rollback failed" in text and "git not found" in text for text in answered)
        )

        # 3. Zero exit -> restarts
        ok_proc = MagicMock()
        ok_proc.returncode = 0
        ok_proc.communicate = AsyncMock(return_value=(b"HEAD is now at abc123", b""))
        answered.clear()

        with (
            patch.object(version, "NO_GIT", False),
            patch("heroku.modules.updater.utils.ensure_child_watcher"),
            patch(
                "heroku.modules.updater.utils.answer",
                side_effect=lambda m, t: answered.append(t),
            ),
            patch(
                "heroku.modules.updater.asyncio.create_subprocess_exec",
                new=AsyncMock(return_value=ok_proc),
            ),
        ):
            await mod.rollback_confirm(call, "1")

        ok_proc.communicate.assert_awaited_once()
        mod.restart_common.assert_awaited_once_with(call)

    async def test_backup_period_and_api_protection_reject_non_ascii_and_huge_digits(self):
        backup = HerokuBackupMod()
        backup.strings = {
            "invalid_args": "BACKUP_INVALID",
            "never": "NEVER {prefix}",
            "saved": "SAVED {prefix}",
        }
        backup.set = MagicMock()
        backup.get_prefix = lambda: "."

        api_mod = APIRatelimiterMod()
        api_mod.strings = {
            "args_invalid": "API_INVALID",
            "suspended_for": "SUSPENDED {}",
        }
        initial_suspend = api_mod._suspend_until

        for bad in ("²", "9" * 5000, "٣", "-5", "abc"):
            b_answered = []
            with (
                patch("heroku.modules.heroku_backup.utils.get_args_raw", return_value=bad),
                patch(
                    "heroku.modules.heroku_backup.utils.answer",
                    side_effect=lambda m, t: b_answered.append(t),
                ),
            ):
                await backup.set_backup_period(SimpleNamespace())
            self.assertEqual(b_answered, ["BACKUP_INVALID"])
            backup.set.assert_not_called()

            a_answered = []
            with (
                patch("heroku.modules.api_protection.utils.get_args_raw", return_value=bad),
                patch(
                    "heroku.modules.api_protection.utils.answer",
                    side_effect=lambda m, t: a_answered.append(t),
                ),
            ):
                await api_mod.suspend_api_protect(SimpleNamespace())
            self.assertEqual(a_answered, ["API_INVALID"])
            self.assertEqual(api_mod._suspend_until, initial_suspend)


class LangpackPlaceholdersTest(unittest.TestCase):
    """Tests for #7 (all 11 langpacks parse and format loader unload summaries)."""

    def test_all_langpacks_parse_and_format_unload_results(self):
        yaml = YAML(typ="safe")
        langpacks = sorted(Path("heroku/langpacks").glob("*.yml"))
        self.assertEqual(len(langpacks), 11)

        for path in langpacks:
            data = yaml.load(path.read_text(encoding="utf-8"))
            self.assertIsInstance(data, dict, path.name)
            loader_section = data.get("loader")
            self.assertIsInstance(loader_section, dict, f"{path.name} missing loader")

            unloaded_tpl = loader_section["modules_unloaded"]
            not_unloaded_tpl = loader_section["modules_not_unloaded"]

            formatted_ok = unloaded_tpl.format(
                unloaded_num=2,
                unloaded="<code>ModA</code>, <code>ModB</code>",
            )
            formatted_err = not_unloaded_tpl.format(
                not_unloaded=1,
                errors="<code>ModC</code> — error",
            )
            self.assertIsInstance(formatted_ok, str)
            self.assertIsInstance(formatted_err, str)
            self.assertNotIn("{}", formatted_ok)
            self.assertNotIn("{}", formatted_err)

        de_data = yaml.load(Path("heroku/langpacks/de.yml").read_text(encoding="utf-8"))
        self.assertIn("{unloaded_num}", de_data["loader"]["modules_unloaded"])
        self.assertIn("{unloaded}", de_data["loader"]["modules_unloaded"])
        self.assertIn("{not_unloaded}", de_data["loader"]["modules_not_unloaded"])
        self.assertIn("{errors}", de_data["loader"]["modules_not_unloaded"])


class ChannelEditVerificationTest(unittest.IsolatedAsyncioTestCase):
    """Tests for #6 (channel edit verification in CommandDispatcher)."""

    def _make_dispatcher(self, admin_log_entries, owner_id=42):
        dispatcher = object.__new__(CommandDispatcher)
        dispatcher._db = _FakeDB({"heroku.main": {"command_prefix": "."}})
        dispatcher._cached_usernames = set()
        dispatcher._message_states = collections.OrderedDict()

        async def iter_admin_log(chat_id, limit=10, edit=True):
            for entry in admin_log_entries:
                yield entry

        dispatcher._client = SimpleNamespace(
            tg_id=owner_id,
            iter_admin_log=iter_admin_log,
        )

        class DummyMod:
            __module__ = "dummy.mod"

            async def pingcmd(self, message):
                return "pong"

        handler = DummyMod().pingcmd
        dispatcher._modules = SimpleNamespace(
            dispatch_candidates=lambda cmd: (cmd, [handler]),
            lookup=lambda name: SimpleNamespace(config={"keep_message_state": True}),
        )
        dispatcher.security = SimpleNamespace(
            check=AsyncMock(return_value=True),
            check_tsec=lambda *a, **kw: False,
        )
        dispatcher._handle_tags = AsyncMock(return_value=False)
        dispatcher._handle_ratelimit = AsyncMock(return_value=True)
        dispatcher._patch_message_emoji_methods = lambda msg: msg
        return dispatcher, handler

    def _make_channel_edit_event(self, message_id=101, chat_id=-100999):
        class FakeMessage:
            def __init__(self):
                self.id = message_id
                self.chat_id = chat_id
                self.message = ".ping"
                self.out = True
                self.is_channel = True
                self.is_group = False
                self.edit_date = 1700000000
                self.entities = []
                self._text = None

        class FakeEvent:
            def __init__(self, msg):
                self.message = msg
                self.sender_id = 42
                self.out = True
                self.mentioned = False
                self.is_private = False
                self.sticker = None
                self.dice = None
                self.audio = None
                self.via_bot_id = None
                self.reactions = False

        return FakeEvent(FakeMessage())

    async def test_double_prefix_followed_by_spaces_is_not_a_command(self):
        dispatcher, _ = self._make_dispatcher([], owner_id=42)
        event = self._make_channel_edit_event(message_id=101)
        event.message.message = "..   "
        self.assertFalse(await dispatcher._handle_command(event))

    async def test_matching_owner_channel_edit_preserves_event_and_proceeds(self):
        log_entry = SimpleNamespace(
            user_id=42,
            action=SimpleNamespace(prev_message=SimpleNamespace(id=101)),
        )
        dispatcher, handler = self._make_dispatcher([log_entry], owner_id=42)
        event = self._make_channel_edit_event(message_id=101)

        result = await dispatcher._handle_command(event)

        self.assertIsInstance(result, tuple)
        returned_msg, prefix, txt, func = result
        self.assertEqual(returned_msg.id, 101)
        self.assertEqual(prefix, ".")
        self.assertEqual(txt, "ping")
        self.assertEqual(func, handler)

    async def test_other_admin_or_missing_channel_edit_returns_false(self):
        # Different admin edited the message
        other_admin_entry = SimpleNamespace(
            user_id=999,
            action=SimpleNamespace(prev_message=SimpleNamespace(id=101)),
        )
        dispatcher, _ = self._make_dispatcher([other_admin_entry], owner_id=42)
        event = self._make_channel_edit_event(message_id=101)
        self.assertFalse(await dispatcher._handle_command(event))

        # No matching message id in admin log
        unrelated_entry = SimpleNamespace(
            user_id=42,
            action=SimpleNamespace(prev_message=SimpleNamespace(id=555)),
        )
        dispatcher2, _ = self._make_dispatcher([unrelated_entry], owner_id=42)
        self.assertFalse(await dispatcher2._handle_command(event))


class ApiProtectionForbiddenMethodsTest(unittest.IsolatedAsyncioTestCase):
    """Tests for #8 (dynamic forbidden_methods un-forbidding & preserving static bans)."""

    def _make_client(self):
        client = object.__new__(CustomTelegramClient)
        client._static_forbidden_constructors = set()
        client._dynamic_forbidden_constructors = set()
        client._forbidden_constructors = []
        return client

    async def test_removing_forbidden_method_unforbids_without_dropping_builtin(self):
        client = self._make_client()
        builtin_ctor = 0xDEADBEEF
        client.forbid_constructor(builtin_ctor)

        mod = APIRatelimiterMod()
        mod._client = client
        mod.config_complete()

        join_ctor = CONSTRUCTORS["joinChannel"]
        import_ctor = CONSTRUCTORS["importChatInvite"]
        react_ctor = CONSTRUCTORS["sendReaction"]

        self.assertIn(builtin_ctor, client.forbidden_constructors)
        self.assertIn(join_ctor, client.forbidden_constructors)
        self.assertIn(import_ctor, client.forbidden_constructors)
        self.assertNotIn(react_ctor, client.forbidden_constructors)

        # Add sendReaction, remove importChatInvite -> immediately synced
        mod.config["forbidden_methods"] = ["joinChannel", "sendReaction"]
        self.assertIn(builtin_ctor, client.forbidden_constructors)
        self.assertIn(join_ctor, client.forbidden_constructors)
        self.assertIn(react_ctor, client.forbidden_constructors)
        self.assertNotIn(import_ctor, client.forbidden_constructors)

        # Clear all dynamic forbidden methods -> built-in remains protected
        mod.config["forbidden_methods"] = []
        self.assertIn(builtin_ctor, client.forbidden_constructors)
        self.assertNotIn(join_ctor, client.forbidden_constructors)
        self.assertNotIn(react_ctor, client.forbidden_constructors)

        # Verify CustomTelegramClient._call blocks forbidden and allows unforbidded
        class FakeExternalMod(Module):
            __origin__ = "<external>"

            async def send(self, req):
                return await client._call(None, req)

        ext = FakeExternalMod()
        join_req = SimpleNamespace(CONSTRUCTOR_ID=join_ctor)
        builtin_req = SimpleNamespace(CONSTRUCTOR_ID=builtin_ctor)

        with patch(
            "heroku.tl_cache.TelegramClient._call",
            new=AsyncMock(return_value="SENT"),
        ) as super_call:
            # Built-in is blocked
            res_builtin = await ext.send(builtin_req)
            self.assertIsNone(res_builtin)
            super_call.assert_not_awaited()

            # Un-forbidded joinChannel now passes through
            res_join = await ext.send(join_req)
            self.assertEqual(res_join, "SENT")
            super_call.assert_awaited_once()

    async def test_config_multichoice_remove_triggers_on_change(self):
        client = self._make_client()
        mod = APIRatelimiterMod()
        mod._client = client
        mod.config_complete()

        cfg_mod = object.__new__(HerokuConfigMod)
        cfg_mod.lookup = lambda name: mod
        cfg_mod.strings = {"validation_error": "{}"}
        cfg_mod.inline__configure_option = AsyncMock()

        call = SimpleNamespace(answer=AsyncMock(), edit=AsyncMock())
        await cfg_mod._multi_choice_set_value(
            call, "APILimiter", "forbidden_methods", "joinChannel"
        )

        self.assertNotIn("joinChannel", mod.config["forbidden_methods"])
        self.assertNotIn(CONSTRUCTORS["joinChannel"], client.forbidden_constructors)
        self.assertIn(CONSTRUCTORS["importChatInvite"], client.forbidden_constructors)

    async def test_forbidden_method_blocked_with_non_dict_frame_locals_mapping(self):
        # Simulates Python 3.13+ PEP 667 FrameLocalsProxy, which is a Mapping but not a dict.
        class _FrameLocalsProxyStub(Mapping):
            def __init__(self, data):
                self._data = data

            def __getitem__(self, key):
                return self._data[key]

            def __iter__(self):
                return iter(self._data)

            def __len__(self):
                return len(self._data)

        class FakeExternalMod(Module):
            __origin__ = "<external>"

        class FakeCoreMod(Module):
            __origin__ = "<core>"

        client = self._make_client()
        forbidden_ctor = 0xDEADBEEF
        client.forbid_constructor(forbidden_ctor)
        req = SimpleNamespace(CONSTRUCTOR_ID=forbidden_ctor)

        ext_locals = _FrameLocalsProxyStub({"self": FakeExternalMod()})
        self.assertNotIsInstance(ext_locals, dict)
        self.assertIsInstance(ext_locals, Mapping)
        ext_frame_info = SimpleNamespace(frame=SimpleNamespace(f_locals=ext_locals))

        with (
            patch("heroku.tl_cache.inspect.stack", return_value=[ext_frame_info]),
            patch(
                "heroku.tl_cache.TelegramClient._call",
                new=AsyncMock(return_value="SENT"),
            ) as super_call,
        ):
            res = await client._call(None, req)
            self.assertIsNone(res)
            super_call.assert_not_awaited()

        core_locals = _FrameLocalsProxyStub({"self": FakeCoreMod()})
        core_frame_info = SimpleNamespace(frame=SimpleNamespace(f_locals=core_locals))

        with (
            patch("heroku.tl_cache.inspect.stack", return_value=[core_frame_info]),
            patch(
                "heroku.tl_cache.TelegramClient._call",
                new=AsyncMock(return_value="SENT"),
            ) as super_call,
        ):
            res = await client._call(None, req)
            self.assertEqual(res, "SENT")
            super_call.assert_awaited_once()


class FormatFileSizeTest(unittest.TestCase):
    """Tests for #13 (format_file_size)."""

    def test_format_file_size_values_and_edge_cases(self):
        self.assertEqual(format_file_size(0), "0 B")
        self.assertEqual(format_file_size(-512), "0 B")
        self.assertEqual(format_file_size(512), "512.0 B")
        self.assertEqual(format_file_size(1024), "1.0 KB")
        self.assertEqual(format_file_size(1536), "1.5 KB")
        self.assertEqual(format_file_size(1024 ** 2), "1.0 MB")
        # Huge value beyond TB must clamp cleanly without IndexError
        huge = format_file_size(1024 ** 6)
        self.assertTrue(huge.endswith(" TB"))
        self.assertEqual(huge, "1048576.0 TB")


class CorePolishRegressionTest(unittest.IsolatedAsyncioTestCase):
    """Tests for UpdaterMod.poller interval and lazy emoji patching in handle_incoming."""

    def test_updater_poller_interval_is_300(self):
        self.assertEqual(UpdaterMod.poller.interval, 300)
        self.assertEqual(UpdaterMod.poller.interval, UpdaterMod._GIT_FETCH_INTERVAL)

    def _make_dispatcher(self, db_data, watchers, tag_result=False):
        dispatcher = object.__new__(CommandDispatcher)
        dispatcher._db = _FakeDB({"heroku.main": db_data})
        dispatcher._patch_message_emoji_methods = MagicMock(side_effect=lambda msg: msg)
        dispatcher._handle_tags = AsyncMock(return_value=tag_result)
        dispatcher.watcher_exc = lambda *a, **kw: None
        dispatcher.future_dispatcher = AsyncMock()
        dispatcher._modules = SimpleNamespace(watchers=list(watchers))
        return dispatcher

    def _make_watcher(self, name="DummyWatch", mod_name="dummy.watch"):
        cls = type(
            name,
            (),
            {
                "__module__": mod_name,
                "strings": {"name": name},
                "watcher": AsyncMock(),
            },
        )
        return cls().watcher

    def _make_event(self, chat_id=-1001234567890):
        msg = SimpleNamespace(
            chat_id=chat_id,
            is_private=False,
            out=False,
            text="hi",
            raw_text="hi",
        )
        return SimpleNamespace(message=msg)

    async def test_handle_incoming_skips_emoji_patch_when_blocklisted_or_unmatched(self):
        w1 = self._make_watcher()

        # 1. Blocklisted chat -> zero emoji patching
        d_bl = self._make_dispatcher({"blacklist_chats": [1234567890]}, [w1])
        await d_bl.handle_incoming(self._make_event(-1001234567890))
        d_bl._patch_message_emoji_methods.assert_not_called()

        # 2. Zero watchers -> zero emoji patching
        d_empty = self._make_dispatcher({}, [])
        await d_empty.handle_incoming(self._make_event(-1001234567890))
        d_empty._patch_message_emoji_methods.assert_not_called()

        # 3. All watchers rejected by _handle_tags -> zero emoji patching
        d_nomatch = self._make_dispatcher({}, [w1], tag_result=True)
        await d_nomatch.handle_incoming(self._make_event(-1001234567890))
        d_nomatch._patch_message_emoji_methods.assert_not_called()

    async def test_handle_incoming_patches_emoji_methods_once_when_watchers_match(self):
        w1 = self._make_watcher("WatchOne", "dummy.one")
        w2 = self._make_watcher("WatchTwo", "dummy.two")
        dispatcher = self._make_dispatcher({}, [w1, w2], tag_result=False)

        tasks = []

        def fake_ensure_future(coro):
            task = asyncio.create_task(coro)
            tasks.append(task)
            return task

        event = self._make_event(-1001234567890)
        with patch(
            "heroku.dispatcher.asyncio.ensure_future", side_effect=fake_ensure_future
        ):
            await dispatcher.handle_incoming(event)
            if tasks:
                await asyncio.gather(*tasks)

        dispatcher._patch_message_emoji_methods.assert_called_once_with(event.message)
        self.assertEqual(dispatcher.future_dispatcher.await_count, 2)


if __name__ == "__main__":
    unittest.main()
